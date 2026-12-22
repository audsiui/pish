import type {
  AttachmentInfo,
  ConnectParams,
  ConversationClarifyAnswerParams,
  ConversationCompactResult,
  ConversationDiscardResult,
  ConversationEvent,
  ConversationEventPayload,
  ConversationHistoryParams,
  ConversationHistoryResult,
  ConversationIdParams,
  ConversationInterruptResult,
  ConversationModelSetParams,
  ConversationModelSetResult,
  ConversationReasoningSetParams,
  ConversationReasoningSetResult,
  ConversationRetryParams,
  ConversationRewindParams,
  ConversationRewindResult,
  ConversationSendParams,
  ConversationSendResult,
  ConversationSubscribeParams,
  ConversationSubscribeResult,
  ConversationsCreateResult,
  ConversationsListParams,
  ConversationsListResult,
  ConversationsRenameParams,
  ConversationsRenameResult,
  ConversationsSearchParams,
  ConversationsSearchResult,
  CronJobActionParams,
  CronJobInfo,
  CronListResult,
  CronRunDetailResult,
  CronRunGetParams,
  CronRunInfo,
  CronRunsListParams,
  CronRunsListResult,
  EventFrame,
  GatewayError,
  HelloOk,
  MemoryEntryDeleteParams,
  MemoryEntryDetail,
  MemoryEntryGetParams,
  MemoryEntrySaveParams,
  MemorySaveParams,
  MemorySnapshot,
  ModelsListResult,
  NotificationCreatedPayload,
  NotificationMarkReadParams,
  NotificationsListParams,
  NotificationsListResult,
  OkResult,
  PresetActivateParams,
  PresetDeleteParams,
  PresetDetail,
  PresetGetParams,
  PresetMessageInfo,
  PresetSaveParams,
  PresetsListResult,
  ProcessActionParams,
  ProcessEntryResult,
  ProcessLogParams,
  ProcessLogResult,
  ProcessWriteParams,
  ProcessesListParams,
  ProcessesListResult,
  QueueRemoveParams,
  RequestFrame,
  ResponseFrame,
  RuntimeActionParams,
  RuntimeLogsParams,
  RuntimeLogsResult,
  RuntimeRestartResult,
  RuntimeStatus,
  RuntimeUpdateCheckResult,
  RuntimeUpdateResult,
  SearchHit,
  SendDelivery,
  SettingsSnapshot,
  SteerRemoveParams,
  SettingsUpdateParams,
  SkillCatalogEntry,
  SkillCatalogResult,
  SkillCreateParams,
  SkillDeleteParams,
  SkillDetail,
  SkillFileContent,
  SkillFileParams,
  SkillGetParams,
  SkillInfo,
  SkillSaveParams,
  SkillsListResult,
  SubagentDetailResult,
  SubagentGetParams,
  SubagentsListParams,
  SubagentsListResult,
  UpdateStatusInfo,
} from './protocol.generated';
import type {
  ConversationDetail,
  ConversationMeta,
  ConversationSettings,
  GlobalEvent,
  ReasoningLevel,
} from './types';
import {
  subscribeParamsForCache,
  type CachedConversation,
} from './conversationCache';
import { applyConversationEvent } from './conversationState';
import { WS_GZIP_CAP, decodeBinaryFrame, supportsCompressedFrames } from './wsFrames';

const PROTOCOL_VERSION = 1;
const REQUEST_TIMEOUT_MS = 60_000;
const CONNECT_TIMEOUT_MS = 15_000;
const WS_DELTA_SUBSCRIBE_CAP = 'ws.delta-subscribe';
const CONVERSATION_CACHE_LIMIT = 5;
/** Server ticks every 15s; three missed ticks mean the socket is half-open. */
const LIVENESS_TIMEOUT_MS = 45_000;
const LIVENESS_CHECK_INTERVAL_MS = 5_000;

export type GatewayConnectionStatus =
  | 'idle'
  | 'connecting'
  | 'connected'
  | 'reconnecting'
  | 'disconnected';

export class AuthRequiredError extends Error {
  constructor(message = '需要登录') {
    super(message);
    this.name = 'AuthRequiredError';
  }
}

export class GatewayRequestError extends Error {
  readonly code: string;
  readonly retryable?: boolean;

  constructor(code: string, message: string, retryable?: boolean) {
    super(message);
    this.name = 'GatewayRequestError';
    this.code = code;
    this.retryable = retryable;
  }
}

interface PendingRequest {
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
  timer: number;
}

function randomId(): string {
  if (typeof crypto !== 'undefined' && 'randomUUID' in crypto) {
    return crypto.randomUUID();
  }
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

function parseErrorCode(error: unknown): string {
  return error instanceof GatewayRequestError ? error.code : '';
}

/** Merge adjacent stream deltas while no listener is attached yet; everything
 * else keeps arrival order so terminal and snapshot events cannot be reordered. */
function appendCoalescedEvent(list: ConversationEvent[], event: ConversationEvent): void {
  const last = list[list.length - 1];
  if (
    event.type === 'text_delta' &&
    last?.type === 'text_delta' &&
    last.messageId === event.messageId
  ) {
    list[list.length - 1] = { ...last, delta: last.delta + event.delta };
    return;
  }
  if (
    event.type === 'reasoning_delta' &&
    last?.type === 'reasoning_delta' &&
    last.messageId === event.messageId
  ) {
    list[list.length - 1] = { ...last, delta: last.delta + event.delta };
    return;
  }
  list.push(event);
}

/**
 * Browser client for the pish WebUI WebSocket gateway.
 * Keeps the same method surface the UI used with the mock backend.
 */
export class GatewayBackend {
  private ws: WebSocket | null = null;
  private ready = false;
  private connecting: Promise<void> | null = null;
  private nextRequestId = 1;
  private readonly pending = new Map<string, PendingRequest>();
  private readonly globalListeners = new Set<(event: GlobalEvent) => void>();
  private readonly conversationListeners = new Map<
    string,
    Set<(event: ConversationEvent) => void>
  >();
  private readonly bufferedEvents = new Map<string, ConversationEvent[]>();
  /** Active server-side conversation subscriptions, id -> last delivered seq. */
  private readonly subscriptions = new Map<string, number>();
  /** In-memory LRU of conversations the user opened; cleared on page reload. */
  private readonly conversationCache = new Map<string, CachedConversation>();
  private readonly resyncing = new Set<string>();
  private reconnectAttempts = 0;
  private reconnectTimer: number | null = null;
  private livenessTimer: number | null = null;
  private lastFrameAt = 0;
  private manualClose = false;
  private hasConnected = false;
  private authLostHandler: (() => void) | null = null;
  private connectionStatus: GatewayConnectionStatus = 'idle';
  private readonly connectionListeners = new Set<(status: GatewayConnectionStatus) => void>();

  constructor() {
    if (typeof window !== 'undefined') {
      window.addEventListener('online', () => {
        if (this.manualClose || !this.hasConnected) return;
        if (this.ws && this.ready && this.ws.readyState === WebSocket.OPEN) return;
        this.reconnectAttempts = 0;
        this.clearReconnectTimer();
        void this.connect().catch(() => undefined);
      });
    }
  }

  setAuthLostHandler(handler: (() => void) | null): void {
    this.authLostHandler = handler;
  }

  getConnectionStatus(): GatewayConnectionStatus {
    return this.connectionStatus;
  }

  onConnectionStatusChange(listener: (status: GatewayConnectionStatus) => void): () => void {
    this.connectionListeners.add(listener);
    return () => {
      this.connectionListeners.delete(listener);
    };
  }

  private setConnectionStatus(status: GatewayConnectionStatus): void {
    if (this.connectionStatus === status) return;
    this.connectionStatus = status;
    for (const listener of this.connectionListeners) {
      try {
        listener(status);
      } catch (error) {
        console.error('connection status listener failed', error);
      }
    }
  }

  private notifyAuthLost(): void {
    this.hasConnected = false;
    this.ready = false;
    this.conversationCache.clear();
    this.clearReconnectTimer();
    this.stopLivenessWatch();
    this.setConnectionStatus('disconnected');
    const ws = this.ws;
    this.ws = null;
    if (ws) {
      try {
        ws.close(1000, 'auth_lost');
      } catch {
        // The socket may already be closed.
      }
    }
    this.rejectPending(new AuthRequiredError('登录已过期，请重新登录'));
    this.authLostHandler?.();
  }

  private touchCachedConversation(id: string, entry: CachedConversation): void {
    this.conversationCache.delete(id);
    this.conversationCache.set(id, entry);
    while (this.conversationCache.size > CONVERSATION_CACHE_LIMIT) {
      const oldest = this.conversationCache.keys().next().value;
      if (oldest === undefined) break;
      this.conversationCache.delete(oldest);
    }
  }

  peekConversation(id: string): ConversationDetail | null {
    const cached = this.conversationCache.get(id);
    if (!cached) return null;
    this.touchCachedConversation(id, cached);
    return cached.detail;
  }

  private applyLiveEventToCache(
    conversationId: string,
    seq: number,
    event: ConversationEvent,
  ): void {
    const cached = this.conversationCache.get(conversationId);
    if (!cached || seq <= cached.latestSeq) return;
    this.touchCachedConversation(conversationId, {
      detail: applyConversationEvent(cached.detail, event),
      latestSeq: seq,
      epoch: cached.epoch,
    });
  }

  private updateCachedMeta(meta: ConversationMeta): void {
    const cached = this.conversationCache.get(meta.id);
    if (!cached) return;
    this.touchCachedConversation(meta.id, {
      detail: { ...cached.detail, meta },
      latestSeq: cached.latestSeq,
      epoch: cached.epoch,
    });
  }

  private applySubscribeResult(
    conversationId: string,
    result: ConversationSubscribeResult,
    base: CachedConversation | null,
  ): CachedConversation | null {
    if (result.snapshot) {
      const entry: CachedConversation = {
        detail: result.snapshot,
        latestSeq: result.latestSeq,
        epoch: result.epoch,
      };
      this.touchCachedConversation(conversationId, entry);
      return entry;
    }
    if (result.replayGap) return null;
    const current = this.conversationCache.get(conversationId) ?? base;
    if (!current || current.epoch !== result.epoch) return null;
    let detail = current.detail;
    let cursor = current.latestSeq;
    for (const entry of result.replay) {
      if (entry.seq <= cursor) continue;
      detail = applyConversationEvent(detail, entry.event);
      cursor = entry.seq;
    }
    const latestSeq = Math.max(cursor, result.latestSeq);
    const synced: CachedConversation = {
      detail,
      latestSeq,
      epoch: result.epoch,
    };
    this.touchCachedConversation(conversationId, synced);
    return synced;
  }

  private async syncConversationSubscription(
    conversationId: string,
    options?: { forceSnapshot?: boolean },
  ): Promise<CachedConversation> {
    const base = this.conversationCache.get(conversationId) ?? null;
    const params = subscribeParamsForCache(
      conversationId,
      base,
      options?.forceSnapshot === true,
    );
    const result = await this.sendFrame<ConversationSubscribeResult>(
      'conversation.subscribe',
      params,
    );
    let synced = this.applySubscribeResult(conversationId, result, base);
    if (!synced) {
      const fallback = await this.sendFrame<ConversationSubscribeResult>(
        'conversation.subscribe',
        { id: conversationId, sinceSeq: null } satisfies ConversationSubscribeParams,
      );
      synced = this.applySubscribeResult(conversationId, fallback, null);
    }
    if (!synced) {
      throw new GatewayRequestError('protocol_error', '会话订阅响应缺少快照');
    }
    this.subscriptions.set(conversationId, synced.latestSeq);
    return synced;
  }

  async isAuthenticated(): Promise<boolean> {
    try {
      const response = await fetch('/api/auth/me', { credentials: 'same-origin' });
      return response.ok;
    } catch {
      return false;
    }
  }

  async login(token: string): Promise<void> {
    const response = await fetch('/api/auth/login', {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ token }),
    });
    if (response.status === 401) {
      throw new AuthRequiredError('token 不正确');
    }
    if (!response.ok) {
      throw new Error(`登录失败 (${response.status})`);
    }
    this.conversationCache.clear();
  }

  async logout(): Promise<void> {
    await fetch('/api/auth/logout', { method: 'POST', credentials: 'same-origin' }).catch(
      () => undefined,
    );
    this.manualClose = true;
    this.ready = false;
    this.hasConnected = false;
    this.clearReconnectTimer();
    this.stopLivenessWatch();
    this.setConnectionStatus('disconnected');
    const ws = this.ws;
    this.ws = null;
    if (ws) {
      try {
        ws.close(1000, 'logout');
      } catch {
        // The socket may already be closed.
      }
    }
    this.conversationCache.clear();
    this.rejectPending(new AuthRequiredError('已退出登录'));
  }

  async connect(): Promise<void> {
    if (this.ws && this.ready && this.ws.readyState === WebSocket.OPEN) return;
    if (this.connecting) return this.connecting;
    this.connecting = this.connectInner()
      .catch((error: unknown) => {
        // Any failed attempt must keep the reconnect chain alive, no matter
        // whether it was started by the backoff timer or by an ordinary
        // request that raced with it.
        if (!(error instanceof AuthRequiredError) && this.hasConnected && !this.manualClose) {
          this.setConnectionStatus('reconnecting');
          this.scheduleReconnect();
        }
        throw error;
      })
      .finally(() => {
        this.connecting = null;
      });
    return this.connecting;
  }

  private clearReconnectTimer(): void {
    if (this.reconnectTimer !== null) {
      window.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
  }

  private stopLivenessWatch(): void {
    if (this.livenessTimer !== null) {
      window.clearInterval(this.livenessTimer);
      this.livenessTimer = null;
    }
  }

  private startLivenessWatch(): void {
    this.stopLivenessWatch();
    this.lastFrameAt = Date.now();
    this.livenessTimer = window.setInterval(() => {
      const ws = this.ws;
      if (!ws || !this.ready || ws.readyState !== WebSocket.OPEN) return;
      if (Date.now() - this.lastFrameAt <= LIVENESS_TIMEOUT_MS) return;
      this.handleStaleConnection(ws);
    }, LIVENESS_CHECK_INTERVAL_MS);
  }

  /** Tear down a half-open socket whose close event may never arrive. */
  private handleStaleConnection(ws: WebSocket): void {
    if (this.ws !== ws) return;
    this.ws = null;
    this.ready = false;
    this.stopLivenessWatch();
    try {
      ws.close();
    } catch {
      // The socket is already unusable.
    }
    this.rejectPending(new Error('连接心跳超时'));
    if (this.manualClose) return;
    this.setConnectionStatus(this.hasConnected ? 'reconnecting' : 'disconnected');
    this.scheduleReconnect();
  }

  private async connectInner(): Promise<void> {
    this.clearReconnectTimer();
    this.manualClose = false;
    this.setConnectionStatus(this.hasConnected ? 'reconnecting' : 'connecting');
    const ticket = await this.fetchTicket();
    const url = new URL('/api/ws', window.location.origin);
    url.protocol = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    url.searchParams.set('ticket', ticket);
    const ws = new WebSocket(url.toString());
    ws.binaryType = 'arraybuffer';
    this.ws = ws;
    this.ready = false;

    await new Promise<void>((resolve, reject) => {
      let opened = false;
      let settled = false;
      const finishReject = (error: Error) => {
        if (settled) return;
        settled = true;
        window.clearTimeout(timeout);
        reject(error);
      };
      const finishResolve = () => {
        if (settled) return;
        settled = true;
        window.clearTimeout(timeout);
        resolve();
      };
      const timeout = window.setTimeout(() => {
        finishReject(new Error('WebSocket 连接超时'));
        ws.close();
      }, CONNECT_TIMEOUT_MS);

      ws.onopen = () => {
        opened = true;
        const client: ConnectParams = {
          minProtocol: PROTOCOL_VERSION,
          maxProtocol: PROTOCOL_VERSION,
          client: {
            id: 'pish-webui',
            version: '0.1.0',
            platform: navigator.platform || 'web',
            mode: 'operator',
          },
          locale: navigator.language,
          caps: [
            ...(supportsCompressedFrames() ? [WS_GZIP_CAP] : []),
            WS_DELTA_SUBSCRIBE_CAP,
          ],
        };
        void this.sendFrame<HelloOk>('connect', client, CONNECT_TIMEOUT_MS).then(
          (hello) => {
            if (this.ws !== ws) {
              finishReject(new Error('WebSocket 连接已被替换'));
              ws.close();
              return;
            }
            this.ready = true;
            this.reconnectAttempts = 0;
            this.startLivenessWatch();
            this.setConnectionStatus('connected');
            for (const meta of hello.snapshot?.conversations ?? []) {
              this.emitGlobal({ type: 'conversation_upsert', meta });
            }
            finishResolve();
            if (this.hasConnected) {
              this.emitGlobal({ type: 'reconnected' });
            } else {
              this.hasConnected = true;
            }
            void this.resubscribeAll();
          },
          (error: unknown) => {
            finishReject(error instanceof Error ? error : new Error(String(error)));
            ws.close();
          },
        );
      };
      // Binary frames decompress asynchronously; chaining keeps responses and
      // sequenced conversation events in arrival order.
      let messageQueue: Promise<void> = Promise.resolve();
      const enqueueMessage = (task: () => Promise<void> | void) => {
        messageQueue = messageQueue.then(task).catch((error: unknown) => {
          console.error('处理 WebSocket 消息失败', error);
        });
      };
      ws.onmessage = (event: MessageEvent) => {
        if (this.ws !== ws) return;
        // Any inbound frame (including the 15s heartbeat tick) proves the
        // connection is alive.
        this.lastFrameAt = Date.now();
        const data: unknown = event.data;
        if (typeof data === 'string') {
          enqueueMessage(() => {
            if (this.ws === ws) this.handleMessage(data);
          });
          return;
        }
        if (data instanceof ArrayBuffer) {
          enqueueMessage(async () => {
            const text = await decodeBinaryFrame(data);
            if (this.ws === ws) this.handleMessage(text);
          });
        }
      };
      ws.onerror = () => {
        if (!opened) finishReject(new Error('WebSocket 连接失败'));
      };
      ws.onclose = (event: CloseEvent) => {
        window.clearTimeout(timeout);
        if (this.ws !== ws) {
          // A stale socket must not reject the active handshake or schedule
          // duplicate reconnects.
          finishReject(new Error(`WebSocket 连接失败 (${event.code})`));
          return;
        }
        this.ws = null;
        this.ready = false;
        this.stopLivenessWatch();
        this.rejectPending(new Error(`连接已断开 (${event.code})`));
        if (!opened) {
          finishReject(new Error(`WebSocket 连接失败 (${event.code})`));
        }
        if (this.manualClose) return;
        if (!this.hasConnected) {
          this.setConnectionStatus('disconnected');
          return;
        }
        this.setConnectionStatus('reconnecting');
        this.scheduleReconnect();
      };
    });
  }

  private async fetchTicket(): Promise<string> {
    const response = await fetch('/api/auth/ws-ticket', {
      method: 'POST',
      credentials: 'same-origin',
    });
    if (response.status === 401) {
      this.notifyAuthLost();
      throw new AuthRequiredError('登录已过期，请重新登录');
    }
    if (!response.ok) {
      throw new Error(`获取 WebSocket ticket 失败 (${response.status})`);
    }
    const payload = (await response.json()) as { ticket?: string };
    if (!payload.ticket) throw new Error('ticket 响应缺少 ticket');
    return payload.ticket;
  }

  private scheduleReconnect(): void {
    if (this.manualClose || this.reconnectTimer !== null) return;
    const delay = Math.min(10_000, 800 * 2 ** Math.min(this.reconnectAttempts, 4));
    this.reconnectAttempts += 1;
    this.reconnectTimer = window.setTimeout(() => {
      this.reconnectTimer = null;
      if (this.manualClose) return;
      void this.connect().catch(() => {
        // connect() reschedules non-auth failures itself; auth loss already
        // reached notifyAuthLost through fetchTicket.
      });
    }, delay);
  }

  private rejectPending(error: Error): void {
    for (const [id, pending] of this.pending) {
      window.clearTimeout(pending.timer);
      pending.reject(error);
      this.pending.delete(id);
    }
  }

  private sendFrame<T>(method: string, params?: unknown, timeoutMs = REQUEST_TIMEOUT_MS): Promise<T> {
    const ws = this.ws;
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return Promise.reject(new Error('WebSocket 未连接'));
    }
    const id = String(this.nextRequestId++);
    const frame: RequestFrame = {
      type: 'req',
      id,
      method,
      ...(params === undefined ? {} : { params }),
    };
    return new Promise<T>((resolve, reject) => {
      const timer = window.setTimeout(() => {
        this.pending.delete(id);
        reject(new GatewayRequestError('timeout', `请求超时: ${method}`, true));
      }, timeoutMs);
      this.pending.set(id, {
        resolve: resolve as (value: unknown) => void,
        reject,
        timer,
      });
      try {
        ws.send(JSON.stringify(frame));
      } catch (error) {
        window.clearTimeout(timer);
        this.pending.delete(id);
        reject(error instanceof Error ? error : new Error(String(error)));
      }
    });
  }

  private async request<T>(method: string, params?: unknown, timeoutMs = REQUEST_TIMEOUT_MS): Promise<T> {
    await this.connect();
    return this.sendFrame<T>(method, params, timeoutMs);
  }

  private handleMessage(raw: string): void {
    let frame: ResponseFrame | EventFrame;
    try {
      frame = JSON.parse(raw) as ResponseFrame | EventFrame;
    } catch {
      return;
    }
    if (frame.type === 'res') {
      const pending = this.pending.get(frame.id);
      if (!pending) return;
      this.pending.delete(frame.id);
      window.clearTimeout(pending.timer);
      if (frame.ok) {
        pending.resolve(frame.payload);
      } else {
        const error: GatewayError = frame.error ?? {
          code: 'error',
          message: '请求失败',
        };
        pending.reject(
          new GatewayRequestError(error.code, error.message, error.retryable ?? undefined),
        );
      }
      return;
    }
    if (frame.type === 'event') {
      this.handleEvent(frame);
    }
  }

  private handleEvent(frame: EventFrame): void {
    if (frame.event === 'conversation.upsert') {
      const payload = frame.payload as { conversation?: ConversationMeta } | undefined;
      if (payload?.conversation) {
        this.updateCachedMeta(payload.conversation);
        this.emitGlobal({ type: 'conversation_upsert', meta: payload.conversation });
      }
      return;
    }
    if (frame.event === 'conversation.removed') {
      const payload = frame.payload as { id?: string } | undefined;
      if (payload?.id) {
        this.subscriptions.delete(payload.id);
        this.bufferedEvents.delete(payload.id);
        this.conversationCache.delete(payload.id);
        this.emitGlobal({ type: 'conversation_removed', id: payload.id });
      }
      return;
    }
    if (frame.event === 'notification.created') {
      const payload = frame.payload as NotificationCreatedPayload | undefined;
      if (payload?.notification) {
        this.emitGlobal({
          type: 'notification_created',
          notification: payload.notification,
          unreadCount: payload.unreadCount,
        });
      }
      return;
    }
    if (frame.event === 'conversation.event') {
      const payload = frame.payload as ConversationEventPayload | undefined;
      if (!payload?.conversationId) return;
      const { conversationId, seq, event } = payload;
      const last = this.subscriptions.get(conversationId);
      if (last === undefined) return;
      if (seq <= last) return;
      if (seq > last + 1) {
        void this.resyncConversation(conversationId);
        return;
      }
      this.subscriptions.set(conversationId, seq);
      this.applyLiveEventToCache(conversationId, seq, event);
      this.deliverConversationEvent(conversationId, event);
    }
  }

  private emitGlobal(event: GlobalEvent): void {
    for (const listener of [...this.globalListeners]) {
      try {
        listener(event);
      } catch (error) {
        console.error('global listener failed', error);
      }
    }
  }

  private deliverConversationEvent(conversationId: string, event: ConversationEvent): void {
    // The stream reaches the UI as it arrives; smooth playback is the
    // renderer's job (Ant Design X Markdown typewriter), not a custom frame
    // coalescer here.
    const listeners = this.conversationListeners.get(conversationId);
    if (listeners && listeners.size > 0) {
      for (const listener of [...listeners]) {
        try {
          listener(event);
        } catch (error) {
          console.error('conversation listener failed', error);
        }
      }
      return;
    }
    let buffer = this.bufferedEvents.get(conversationId);
    if (!buffer) {
      buffer = [];
      this.bufferedEvents.set(conversationId, buffer);
    }
    appendCoalescedEvent(buffer, event);
    if (buffer.length > 512) buffer.shift();
  }

  private async resyncConversation(conversationId: string): Promise<void> {
    if (this.resyncing.has(conversationId) || !this.ready) return;
    this.resyncing.add(conversationId);
    try {
      const synced = await this.syncConversationSubscription(conversationId);
      this.deliverConversationEvent(conversationId, {
        type: 'snapshot',
        conversation: synced.detail,
      });
    } catch (error) {
      if (parseErrorCode(error) === 'not_found') {
        this.subscriptions.delete(conversationId);
        this.bufferedEvents.delete(conversationId);
        this.conversationCache.delete(conversationId);
        this.emitGlobal({ type: 'conversation_removed', id: conversationId });
      }
    } finally {
      this.resyncing.delete(conversationId);
    }
  }

  private async resubscribeAll(): Promise<void> {
    for (const conversationId of [...this.subscriptions.keys()]) {
      try {
        const synced = await this.syncConversationSubscription(conversationId);
        this.deliverConversationEvent(conversationId, {
          type: 'snapshot',
          conversation: synced.detail,
        });
      } catch (error) {
        if (parseErrorCode(error) === 'not_found') {
          this.subscriptions.delete(conversationId);
          this.bufferedEvents.delete(conversationId);
          this.conversationCache.delete(conversationId);
          this.emitGlobal({ type: 'conversation_removed', id: conversationId });
        }
      }
    }
  }

  subscribeGlobal(listener: (event: GlobalEvent) => void): () => void {
    this.globalListeners.add(listener);
    return () => {
      this.globalListeners.delete(listener);
    };
  }

  subscribe(conversationId: string, listener: (event: ConversationEvent) => void): () => void {
    let listeners = this.conversationListeners.get(conversationId);
    if (!listeners) {
      listeners = new Set();
      this.conversationListeners.set(conversationId, listeners);
    }
    listeners.add(listener);
    const buffered = this.bufferedEvents.get(conversationId);
    if (buffered && buffered.length > 0) {
      this.bufferedEvents.delete(conversationId);
      for (const event of buffered) {
        try {
          listener(event);
        } catch (error) {
          console.error('conversation listener failed', error);
        }
      }
    }
    return () => {
      const current = this.conversationListeners.get(conversationId);
      if (!current) return;
      current.delete(listener);
      if (current.size > 0) return;
      this.conversationListeners.delete(conversationId);
      this.subscriptions.delete(conversationId);
      this.bufferedEvents.delete(conversationId);
      if (this.ready) {
        void this.sendFrame<OkResult>('conversation.unsubscribe', {
          id: conversationId,
        } satisfies ConversationIdParams).catch(() => undefined);
      }
    };
  }

  /** Drop a subscription whose listener never got attached (e.g. a disposed
   * React effect racing an in-flight getConversation). */
  releaseConversation(conversationId: string): void {
    if ((this.conversationListeners.get(conversationId)?.size ?? 0) > 0) return;
    this.subscriptions.delete(conversationId);
    this.bufferedEvents.delete(conversationId);
    if (this.ready) {
      void this.sendFrame<OkResult>('conversation.unsubscribe', {
        id: conversationId,
      } satisfies ConversationIdParams).catch(() => undefined);
    }
  }

  async listConversations(params?: {
    limit?: number;
    offset?: number;
  }): Promise<ConversationsListResult> {
    const payload: ConversationsListParams = {};
    if (params?.limit != null) payload.limit = params.limit;
    if (params?.offset != null) payload.offset = params.offset;
    return this.request<ConversationsListResult>('conversations.list', payload);
  }

  async createConversation(): Promise<ConversationMeta> {
    const result = await this.request<ConversationsCreateResult>('conversations.create');
    return result.conversation;
  }

  async deleteConversation(id: string): Promise<void> {
    await this.request<OkResult>('conversations.delete', { id } satisfies ConversationIdParams);
    this.conversationCache.delete(id);
  }

  async renameConversation(id: string, title: string): Promise<ConversationMeta> {
    const result = await this.request<ConversationsRenameResult>('conversations.rename', {
      id,
      title,
    } satisfies ConversationsRenameParams);
    return result.conversation;
  }

  async getConversation(id: string): Promise<ConversationDetail> {
    await this.connect();
    this.bufferedEvents.delete(id);
    try {
      const synced = await this.syncConversationSubscription(id);
      return synced.detail;
    } catch (error) {
      if (parseErrorCode(error) === 'not_found') {
        this.conversationCache.delete(id);
      }
      throw error;
    }
  }

  /** Replace a cached conversation with a fresh snapshot carrying persisted ids. */
  async refreshConversationSnapshot(id: string): Promise<ConversationDetail> {
    await this.connect();
    try {
      const synced = await this.syncConversationSubscription(id, {
        forceSnapshot: true,
      });
      return synced.detail;
    } catch (error) {
      if (parseErrorCode(error) === 'not_found') {
        this.conversationCache.delete(id);
      }
      throw error;
    }
  }

  async listSkills(): Promise<SkillInfo[]> {
    const result = await this.request<SkillsListResult>('skills.list');
    return result.skills;
  }

  async listSkillCatalog(): Promise<SkillCatalogEntry[]> {
    const result = await this.request<SkillCatalogResult>('skills.catalog');
    return result.skills;
  }

  async getSkill(name: string): Promise<SkillDetail> {
    return this.request<SkillDetail>('skills.get', { name } satisfies SkillGetParams);
  }

  async getSkillFile(name: string, filePath: string): Promise<SkillFileContent> {
    return this.request<SkillFileContent>(
      'skills.file',
      { name, filePath } satisfies SkillFileParams,
    );
  }

  async saveSkill(params: SkillSaveParams): Promise<SkillDetail> {
    return this.request<SkillDetail>('skills.save', params);
  }

  async createSkill(params: SkillCreateParams): Promise<SkillDetail> {
    return this.request<SkillDetail>('skills.create', params);
  }

  async deleteSkill(name: string): Promise<void> {
    await this.request<OkResult>('skills.delete', { name } satisfies SkillDeleteParams);
  }

  async setModel(id: string, model: string): Promise<ConversationMeta> {
    const result = await this.request<ConversationModelSetResult>('conversation.model.set', {
      id,
      model,
    } satisfies ConversationModelSetParams);
    this.updateCachedMeta(result.conversation);
    return result.conversation;
  }

  async setReasoning(id: string, reasoning: ReasoningLevel): Promise<ConversationSettings> {
    const result = await this.request<ConversationReasoningSetResult>(
      'conversation.reasoning.set',
      { id, reasoning } satisfies ConversationReasoningSetParams,
    );
    const cached = this.conversationCache.get(id);
    if (cached) {
      this.touchCachedConversation(id, {
        detail: { ...cached.detail, settings: result.settings },
        latestSeq: cached.latestSeq,
        epoch: cached.epoch,
      });
    }
    return result.settings;
  }

  async compact(id: string): Promise<void> {
    await this.request<ConversationCompactResult>(
      'conversation.compact',
      { id } satisfies ConversationIdParams,
    );
  }

  async sendMessage(
    id: string,
    text: string,
    attachmentIds: string[] = [],
    delivery?: SendDelivery,
  ): Promise<{
    queued: boolean;
    steered: boolean;
    position?: number;
    paused: boolean;
  }> {
    const result = await this.request<ConversationSendResult>('conversation.send', {
      id,
      text,
      submissionId: randomId(),
      ...(attachmentIds.length > 0 ? { attachmentIds } : {}),
      ...(delivery ? { delivery } : {}),
    } satisfies ConversationSendParams);
    return {
      queued: result.queued,
      steered: Boolean(result.steered),
      position: result.position ?? undefined,
      paused: result.paused,
    };
  }

  async rewindConversation(
    id: string,
    options: { messageId?: string; userOffset?: number } = {},
  ): Promise<ConversationRewindResult> {
    return this.request<ConversationRewindResult>('conversation.rewind', {
      id,
      ...(options.messageId ? { messageId: options.messageId } : {}),
      ...(options.userOffset != null ? { userOffset: options.userOffset } : {}),
    } satisfies ConversationRewindParams);
  }

  async retryConversation(id: string, messageId?: string): Promise<{
    queued: boolean;
    steered: boolean;
    position?: number;
    paused: boolean;
  }> {
    const result = await this.request<ConversationSendResult>('conversation.retry', {
      id,
      submissionId: randomId(),
      ...(messageId ? { messageId } : {}),
    } satisfies ConversationRetryParams);
    return {
      queued: result.queued,
      steered: Boolean(result.steered),
      position: result.position ?? undefined,
      paused: result.paused,
    };
  }

  async interrupt(id: string): Promise<{ ok: boolean; message?: string }> {
    const result = await this.request<ConversationInterruptResult>(
      'conversation.interrupt',
      { id } satisfies ConversationIdParams,
    );
    return {
      ok: result.ok,
      message: result.message ?? undefined,
    };
  }

  async answerClarify(id: string, clarifyId: string, values: string[]): Promise<void> {
    await this.request<OkResult>('conversation.clarify.answer', {
      id,
      clarifyId,
      values,
    } satisfies ConversationClarifyAnswerParams);
  }

  async removeQueueItem(id: string, itemId: string): Promise<void> {
    await this.request<OkResult>('queue.remove', {
      id,
      itemId,
    } satisfies QueueRemoveParams);
  }

  async clearQueue(id: string): Promise<void> {
    await this.request<OkResult>('queue.clear', { id } satisfies ConversationIdParams);
  }

  async removeSteer(id: string, itemId: string): Promise<boolean> {
    const result = await this.request<OkResult>('steer.remove', {
      id,
      itemId,
    } satisfies SteerRemoveParams);
    return result.ok;
  }

  async discardConversation(id: string): Promise<ConversationDiscardResult> {
    return this.request<ConversationDiscardResult>('conversation.discard', {
      id,
    } satisfies ConversationIdParams);
  }

  async loadHistory(
    id: string,
    beforeSeq?: number | null,
    limit = 20,
  ): Promise<ConversationHistoryResult> {
    return this.request<ConversationHistoryResult>(
      'conversation.history',
      {
        id,
        limit,
        ...(beforeSeq != null ? { beforeSeq } : {}),
      } satisfies ConversationHistoryParams,
    );
  }

  async listModels(options?: {
    refresh?: boolean;
    apiBase?: string;
    apiKey?: string;
  }): Promise<ModelsListResult> {
    return this.request<ModelsListResult>('models.list', options);
  }

  async search(query: string, limit = 20): Promise<SearchHit[]> {
    const result = await this.request<ConversationsSearchResult>('conversations.search', {
      query,
      limit,
    } satisfies ConversationsSearchParams);
    return result.hits;
  }

  async listSubagents(conversationId: string): Promise<SubagentsListResult> {
    return this.request<SubagentsListResult>(
      'subagents.list',
      { conversationId } satisfies SubagentsListParams,
    );
  }

  async getSubagent(
    conversationId: string,
    subagentId: string,
    beforeSeq?: number | null,
    limit = 50,
  ): Promise<SubagentDetailResult> {
    const params: SubagentGetParams = { conversationId, subagentId, limit };
    if (beforeSeq != null) params.beforeSeq = beforeSeq;
    return this.request<SubagentDetailResult>('subagent.get', params);
  }

  async listProcesses(conversationId: string): Promise<ProcessesListResult> {
    return this.request<ProcessesListResult>(
      'processes.list',
      { conversationId } satisfies ProcessesListParams,
    );
  }

  async getProcessLog(
    conversationId: string,
    id: string,
    limit = 1000,
  ): Promise<ProcessLogResult> {
    return this.request<ProcessLogResult>('processes.log', {
      conversationId,
      id,
      limit,
    } satisfies ProcessLogParams);
  }

  async killProcess(conversationId: string, id: string): Promise<ProcessEntryResult> {
    return this.request<ProcessEntryResult>('processes.kill', {
      conversationId,
      id,
    } satisfies ProcessActionParams);
  }

  async writeProcess(
    conversationId: string,
    id: string,
    data: string,
    submit = true,
  ): Promise<void> {
    await this.request<OkResult>('processes.write', {
      conversationId,
      id,
      data,
      submit,
    } satisfies ProcessWriteParams);
  }

  async closeProcessStdin(conversationId: string, id: string): Promise<void> {
    await this.request<OkResult>('processes.close', {
      conversationId,
      id,
    } satisfies ProcessActionParams);
  }

  async listCron(): Promise<CronJobInfo[]> {
    const result = await this.request<CronListResult>('cron.list');
    return result.jobs;
  }

  async listCronRuns(jobId?: string, limit = 50): Promise<CronRunInfo[]> {
    const params: CronRunsListParams = { limit };
    if (jobId) params.jobId = jobId;
    const result = await this.request<CronRunsListResult>('cron.runs.list', params);
    return result.runs;
  }

  async getCronRun(
    id: string,
    beforeSeq?: number | null,
    limit = 50,
  ): Promise<CronRunDetailResult> {
    const params: CronRunGetParams = { id, limit };
    if (beforeSeq != null) params.beforeSeq = beforeSeq;
    return this.request<CronRunDetailResult>('cron.run.get', params);
  }

  async listNotifications(params?: {
    limit?: number;
    offset?: number;
    unreadOnly?: boolean;
  }): Promise<NotificationsListResult> {
    const payload: NotificationsListParams = {};
    if (params?.limit != null) payload.limit = params.limit;
    if (params?.offset != null) payload.offset = params.offset;
    if (params?.unreadOnly != null) payload.unreadOnly = params.unreadOnly;
    return this.request<NotificationsListResult>('notifications.list', payload);
  }

  async markNotificationRead(id: string): Promise<void> {
    await this.request<OkResult>(
      'notifications.mark_read',
      { id } satisfies NotificationMarkReadParams,
    );
  }

  async markAllNotificationsRead(): Promise<void> {
    await this.request<OkResult>('notifications.mark_all_read', {});
  }

  async cronPause(id: string): Promise<void> {
    await this.request<OkResult>(
      'cron.pause',
      { id } satisfies CronJobActionParams,
    );
  }

  async cronResume(id: string): Promise<void> {
    await this.request<OkResult>(
      'cron.resume',
      { id } satisfies CronJobActionParams,
    );
  }

  async cronRun(id: string): Promise<void> {
    await this.request<OkResult>(
      'cron.run',
      { id } satisfies CronJobActionParams,
    );
  }

  async cronCancel(id: string): Promise<void> {
    await this.request<OkResult>(
      'cron.cancel',
      { id } satisfies CronJobActionParams,
    );
  }

  async cronRemove(id: string): Promise<void> {
    await this.request<OkResult>(
      'cron.remove',
      { id } satisfies CronJobActionParams,
    );
  }

  async getSettings(): Promise<SettingsSnapshot> {
    return this.request<SettingsSnapshot>('settings.get');
  }

  async updateSettings(changes: Record<string, unknown>): Promise<SettingsSnapshot> {
    return this.request<SettingsSnapshot>('settings.update', {
      changes,
    } satisfies SettingsUpdateParams);
  }

  async pruneSettings(): Promise<SettingsSnapshot> {
    return this.request<SettingsSnapshot>('settings.prune');
  }

  async getMemory(): Promise<MemorySnapshot> {
    return this.request<MemorySnapshot>('memory.get');
  }

  async saveMemory(target: 'memory' | 'user', entries: string[]): Promise<MemorySnapshot> {
    return this.request<MemorySnapshot>('memory.save', {
      target,
      entries,
    } satisfies MemorySaveParams);
  }

  async getMemoryEntry(name: string): Promise<MemoryEntryDetail> {
    return this.request<MemoryEntryDetail>('memory.entry.get', {
      name,
    } satisfies MemoryEntryGetParams);
  }

  async saveMemoryEntry(params: MemoryEntrySaveParams): Promise<MemorySnapshot> {
    return this.request<MemorySnapshot>('memory.entry.save', params);
  }

  async deleteMemoryEntry(name: string): Promise<MemorySnapshot> {
    return this.request<MemorySnapshot>('memory.entry.delete', {
      name,
    } satisfies MemoryEntryDeleteParams);
  }

  async listPresets(): Promise<PresetsListResult> {
    return this.request<PresetsListResult>('presets.list');
  }

  async getPreset(name: string): Promise<PresetDetail> {
    return this.request<PresetDetail>('preset.get', { name } satisfies PresetGetParams);
  }

  async savePreset(name: string, messages: PresetMessageInfo[]): Promise<PresetsListResult> {
    return this.request<PresetsListResult>('preset.save', {
      name,
      messages,
    } satisfies PresetSaveParams);
  }

  async deletePreset(name: string): Promise<PresetsListResult> {
    return this.request<PresetsListResult>('preset.delete', {
      name,
    } satisfies PresetDeleteParams);
  }

  async activatePreset(name: string): Promise<PresetsListResult> {
    return this.request<PresetsListResult>('preset.activate', {
      name,
    } satisfies PresetActivateParams);
  }

  async getRuntimeStatus(): Promise<RuntimeStatus> {
    return this.request<RuntimeStatus>('runtime.status');
  }

  async getRuntimeLogs(limit = 200): Promise<RuntimeLogsResult> {
    return this.request<RuntimeLogsResult>('runtime.logs', {
      limit,
    } satisfies RuntimeLogsParams);
  }

  async checkUpdate(): Promise<UpdateStatusInfo> {
    const result = await this.request<RuntimeUpdateCheckResult>('runtime.update.check', {});
    return result.update;
  }

  async restartRuntime(force = false): Promise<RuntimeRestartResult> {
    return this.request<RuntimeRestartResult>('runtime.restart', {
      force,
    } satisfies RuntimeActionParams, 120_000);
  }

  async updateRuntime(force = false): Promise<RuntimeUpdateResult> {
    return this.request<RuntimeUpdateResult>('runtime.update', {
      force,
    } satisfies RuntimeActionParams, 300_000);
  }

  async uploadAttachment(conversationId: string, file: File): Promise<AttachmentInfo> {
    const url = `/api/conversations/${encodeURIComponent(conversationId)}/attachments?name=${encodeURIComponent(file.name || 'attachment')}`;
    const response = await fetch(url, {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': file.type || 'application/octet-stream' },
      body: file,
    });
    if (response.status === 401) {
      this.notifyAuthLost();
      throw new AuthRequiredError('登录已过期，请重新登录');
    }
    const payload = (await response.json().catch(() => null)) as
      | (AttachmentInfo & { message?: string; error?: string })
      | null;
    if (!response.ok) {
      throw new Error(payload?.message || payload?.error || `附件上传失败 (${response.status})`);
    }
    if (!payload?.id) throw new Error('附件上传响应无效');
    return payload;
  }
}
