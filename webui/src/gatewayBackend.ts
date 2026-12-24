import type {
  AttachmentInfo,
  ConnectParams,
  ConversationClarifyAnswerParams,
  ConversationCompactResult,
  ConversationDiscardResult,
  ConversationEvent,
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
import {
  appendCoalescedConversationEvent,
  applyConversationEvent,
} from './conversationState';
import {
  parseAttachmentInfo,
  parseConversationEventPayload,
  parseConversationRemovedPayload,
  parseConversationUpsertPayload,
  parseFrame,
  parseNotificationCreatedPayload,
  parseResyncRequiredPayload,
  parseTicketPayload,
} from './protocolEvents';
import { PAGE_SIZE } from './constants';
import { clientId } from './utils/async';
import { WS_GZIP_CAP, decodeBinaryFrame, supportsCompressedFrames } from './wsFrames';

const PROTOCOL_VERSION = 1;
const REQUEST_TIMEOUT_MS = 60_000;
const CONNECT_TIMEOUT_MS = 15_000;
const AUTH_TIMEOUT_MS = 15_000;
const UPLOAD_TIMEOUT_MS = 300_000;
const WS_DELTA_SUBSCRIBE_CAP = 'ws.delta-subscribe';
const CONVERSATION_CACHE_LIMIT = 5;
/** Server ticks every 15s; three missed ticks mean the socket is half-open. */
const LIVENESS_TIMEOUT_MS = 45_000;
const LIVENESS_CHECK_INTERVAL_MS = 5_000;
/** Exhausted resubscribes wait briefly before rebuilding from a full snapshot. */
const RESYNC_RETRY_DELAYS_MS = [400, 1_000, 2_000];
const RESYNC_SETTLE_RETRY_MS = 5_000;
const WS_OPEN = 1;

export interface GatewayTimers {
  setTimeout: (handler: () => void, timeout: number) => number;
  clearTimeout: (handle: number) => void;
  setInterval: (handler: () => void, timeout: number) => number;
  clearInterval: (handle: number) => void;
}

export interface GatewayLocation {
  origin: string;
  protocol: string;
}

export interface GatewayNavigatorInfo {
  platform: string;
  language: string;
}

/**
 * Injectable browser dependencies for GatewayBackend. Defaults preserve the
 * existing singleton behavior in the app while tests can supply fakes.
 */
export interface GatewayBackendDeps {
  fetch?: typeof fetch;
  WebSocket?: new (url: string) => WebSocket;
  timers?: GatewayTimers;
  now?: () => number;
  location?: () => GatewayLocation;
  navigator?: () => GatewayNavigatorInfo;
  addOnlineListener?: (listener: () => void) => (() => void) | void;
  createXhr?: () => XMLHttpRequest;
  createAbortController?: () => AbortController;
  decodeBinary?: (data: ArrayBuffer) => Promise<string>;
}

interface ResolvedGatewayDeps {
  fetch: typeof fetch;
  webSocket: new (url: string) => WebSocket;
  timers: GatewayTimers;
  now: () => number;
  location: () => GatewayLocation;
  navigator: () => GatewayNavigatorInfo;
  createXhr: () => XMLHttpRequest;
  createAbortController: () => AbortController;
  decodeBinary: (data: ArrayBuffer) => Promise<string>;
}

function defaultTimers(): GatewayTimers {
  return {
    setTimeout: (handler, timeout) =>
      typeof window !== 'undefined'
        ? window.setTimeout(handler, timeout)
        : (globalThis.setTimeout(handler, timeout) as unknown as number),
    clearTimeout: (handle) => {
      if (typeof window !== 'undefined') window.clearTimeout(handle);
      else globalThis.clearTimeout(handle);
    },
    setInterval: (handler, timeout) =>
      typeof window !== 'undefined'
        ? window.setInterval(handler, timeout)
        : (globalThis.setInterval(handler, timeout) as unknown as number),
    clearInterval: (handle) => {
      if (typeof window !== 'undefined') window.clearInterval(handle);
      else globalThis.clearInterval(handle);
    },
  };
}

function defaultWebSocket(): new (url: string) => WebSocket {
  if (typeof WebSocket !== 'undefined') return WebSocket;
  return class MissingWebSocket {
    constructor() {
      throw new GatewayUnavailableError('当前环境不支持 WebSocket');
    }
  } as unknown as new (url: string) => WebSocket;
}

function defaultOnlineListener(listener: () => void): (() => void) | void {
  if (typeof window === 'undefined') return;
  window.addEventListener('online', listener);
  return () => window.removeEventListener('online', listener);
}

function resolveDeps(deps: GatewayBackendDeps): ResolvedGatewayDeps {
  const injectedFetch = deps.fetch;
  return {
    fetch: injectedFetch
      ? (input, init) => injectedFetch(input, init)
      : (input, init) => globalThis.fetch(input, init),
    webSocket: deps.WebSocket ?? defaultWebSocket(),
    timers: deps.timers ?? defaultTimers(),
    now: deps.now ?? (() => Date.now()),
    location:
      deps.location ??
      (() => ({
        origin: typeof window !== 'undefined' ? window.location.origin : 'http://localhost',
        protocol: typeof window !== 'undefined' ? window.location.protocol : 'http:',
      })),
    navigator:
      deps.navigator ??
      (() => ({
        platform: typeof navigator !== 'undefined' ? navigator.platform || 'web' : 'web',
        language: typeof navigator !== 'undefined' ? navigator.language : 'zh-CN',
      })),
    createXhr: deps.createXhr ?? (() => new XMLHttpRequest()),
    createAbortController: deps.createAbortController ?? (() => new AbortController()),
    decodeBinary: deps.decodeBinary ?? decodeBinaryFrame,
  };
}

function delay(ms: number, timers: GatewayTimers): Promise<void> {
  return new Promise((resolve) => {
    timers.setTimeout(resolve, ms);
  });
}

function abortReason(signal: AbortSignal): Error {
  const reason: unknown = signal.reason;
  return reason instanceof Error ? reason : new Error('请求已取消');
}

async function fetchWithTimeout(
  deps: ResolvedGatewayDeps,
  url: string,
  init: RequestInit,
  timeoutMs: number,
): Promise<Response> {
  const external = init.signal ?? undefined;
  if (external?.aborted) throw abortReason(external);
  const controller = deps.createAbortController();
  const timer = deps.timers.setTimeout(() => controller.abort(), timeoutMs);
  const forwardAbort = () => controller.abort();
  external?.addEventListener('abort', forwardAbort, { once: true });
  try {
    return await deps.fetch(url, { ...init, signal: controller.signal });
  } catch (error) {
    if (external?.aborted) {
      throw error instanceof Error ? error : abortReason(external);
    }
    throw new GatewayUnavailableError(
      controller.signal.aborted
        ? '请求超时，请检查服务状态'
        : '无法连接服务器，请检查网络或服务状态',
    );
  } finally {
    deps.timers.clearTimeout(timer);
    external?.removeEventListener('abort', forwardAbort);
  }
}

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

export class GatewayUnavailableError extends Error {
  constructor(message = '无法连接服务器') {
    super(message);
    this.name = 'GatewayUnavailableError';
  }
}

interface PendingRequest {
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
  timer: number;
  cleanup: () => void;
}

function parseErrorCode(error: unknown): string {
  return error instanceof GatewayRequestError ? error.code : '';
}

/**
 * Browser client for the pish WebUI WebSocket gateway.
 * Exposes the gateway RPC methods consumed by the WebUI.
 */
export class GatewayBackend {
  private readonly deps: ResolvedGatewayDeps;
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
  private readonly conversationLocks = new Map<string, Promise<void>>();
  private readonly resyncRetryTimers = new Map<string, number>();
  private reconnectAttempts = 0;
  private reconnectTimer: number | null = null;
  private livenessTimer: number | null = null;
  private lastFrameAt = 0;
  private manualClose = false;
  private hasConnected = false;
  private authLostHandler: (() => void) | null = null;
  private connectionStatus: GatewayConnectionStatus = 'idle';
  private readonly connectionListeners = new Set<(status: GatewayConnectionStatus) => void>();
  private readonly removeOnlineListener: () => void;
  private disposed = false;

  constructor(deps: GatewayBackendDeps = {}) {
    this.deps = resolveDeps(deps);
    const removeOnline = (deps.addOnlineListener ?? defaultOnlineListener)(() => {
      if (this.manualClose || this.disposed) return;
      if (this.ws && this.ready && this.ws.readyState === WS_OPEN) return;
      this.reconnectAttempts = 0;
      this.clearReconnectTimer();
      void this.connect().catch(() => undefined);
    });
    this.removeOnlineListener =
      typeof removeOnline === 'function' ? removeOnline : () => undefined;
  }

  /**
   * Tear down listeners, timers, sockets and pending requests. Intended for
   * tests and short-lived factory instances; the app singleton lives for the
   * lifetime of the page and never needs to stop.
   */
  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    this.manualClose = true;
    this.removeOnlineListener();
    this.clearReconnectTimer();
    this.stopLivenessWatch();
    const ws = this.ws;
    this.ws = null;
    this.ready = false;
    if (ws) {
      try {
        ws.close(1000, 'dispose');
      } catch {
        // The socket may already be closed.
      }
    }
    this.rejectPending(new GatewayUnavailableError('连接已关闭'));
    this.clearSessionScopedState();
    this.setConnectionStatus('disconnected');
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

  private clearResyncRetryTimer(conversationId: string): void {
    const timer = this.resyncRetryTimers.get(conversationId);
    if (timer === undefined) return;
    this.deps.timers.clearTimeout(timer);
    this.resyncRetryTimers.delete(conversationId);
  }

  private clearSessionScopedState(): void {
    this.subscriptions.clear();
    this.bufferedEvents.clear();
    this.conversationListeners.clear();
    this.resyncing.clear();
    this.conversationLocks.clear();
    for (const timer of this.resyncRetryTimers.values()) {
      this.deps.timers.clearTimeout(timer);
    }
    this.resyncRetryTimers.clear();
    this.conversationCache.clear();
  }

  private notifyAuthLost(): void {
    this.hasConnected = false;
    this.ready = false;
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
    this.clearSessionScopedState();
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
      detail: { ...cached.detail, meta, running: meta.running },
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
    return this.withConversationLock(conversationId, () =>
      this.syncConversationSubscriptionNow(conversationId, options),
    );
  }

  private async syncConversationSubscriptionNow(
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
    // A recovery snapshot must never be synthesized by replaying events onto
    // stale cached metadata (for example an old running:true whose final
    // upsert was lost while disconnected). Only an actual server snapshot is
    // authoritative here; otherwise fall through to a full-snapshot request.
    let synced =
      options?.forceSnapshot === true && !result.snapshot
        ? null
        : this.applySubscribeResult(conversationId, result, base);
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

  private withConversationLock<T>(conversationId: string, task: () => Promise<T>): Promise<T> {
    const previous = this.conversationLocks.get(conversationId) ?? Promise.resolve();
    const next = previous.catch(() => undefined).then(task);
    const tail = next.then(
      () => undefined,
      () => undefined,
    );
    this.conversationLocks.set(conversationId, tail);
    void tail.finally(() => {
      if (this.conversationLocks.get(conversationId) === tail) {
        this.conversationLocks.delete(conversationId);
      }
    });
    return next;
  }

  private dropConversation(conversationId: string): void {
    this.clearResyncRetryTimer(conversationId);
    this.subscriptions.delete(conversationId);
    this.bufferedEvents.delete(conversationId);
    this.conversationCache.delete(conversationId);
    this.emitGlobal({ type: 'conversation_removed', id: conversationId });
  }

  private scheduleResyncRetry(conversationId: string): void {
    if (this.manualClose || this.resyncRetryTimers.has(conversationId)) return;
    if ((this.conversationListeners.get(conversationId)?.size ?? 0) === 0) return;
    const timer = this.deps.timers.setTimeout(() => {
      this.resyncRetryTimers.delete(conversationId);
      if (!this.ready) return;
      void this.resyncConversation(conversationId);
    }, RESYNC_SETTLE_RETRY_MS);
    this.resyncRetryTimers.set(conversationId, timer);
  }

  /** Must be called while holding the conversation lock. */
  private async recoverConversationSubscription(
    conversationId: string,
  ): Promise<CachedConversation | null> {
    for (let attempt = 0; attempt <= RESYNC_RETRY_DELAYS_MS.length; attempt += 1) {
      if (!this.ready || this.manualClose) return null;
      try {
        // Reconnect and resync_required paths must rebuild from the server's
        // authoritative snapshot so `running` is recomputed from live state
        // instead of promoted from a replay of the old local cache.
        const synced = await this.syncConversationSubscriptionNow(conversationId, {
          forceSnapshot: true,
        });
        this.clearResyncRetryTimer(conversationId);
        return synced;
      } catch (error) {
        if (parseErrorCode(error) === 'not_found') {
          this.dropConversation(conversationId);
          return null;
        }
        const retryDelay = RESYNC_RETRY_DELAYS_MS[attempt];
        if (retryDelay === undefined) break;
        await delay(retryDelay, this.deps.timers);
      }
    }
    // Retry budget exhausted: drop the cursor and rebuild from a full snapshot.
    this.subscriptions.delete(conversationId);
    this.conversationCache.delete(conversationId);
    if (!this.ready || this.manualClose) return null;
    try {
      const synced = await this.syncConversationSubscriptionNow(conversationId, {
        forceSnapshot: true,
      });
      this.clearResyncRetryTimer(conversationId);
      return synced;
    } catch (error) {
      if (parseErrorCode(error) === 'not_found') {
        this.dropConversation(conversationId);
        return null;
      }
      if (this.conversationListeners.get(conversationId)?.size) {
        this.scheduleResyncRetry(conversationId);
      }
      return null;
    }
  }

  async isAuthenticated(): Promise<boolean> {
    const response = await fetchWithTimeout(this.deps, 
      '/api/auth/me',
      { credentials: 'same-origin' },
      AUTH_TIMEOUT_MS,
    );
    if (response.status === 401) return false;
    if (!response.ok) {
      throw new GatewayUnavailableError(`认证检查失败 (${response.status})`);
    }
    return true;
  }

  async login(token: string): Promise<void> {
    const response = await fetchWithTimeout(this.deps, 
      '/api/auth/login',
      {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ token }),
      },
      AUTH_TIMEOUT_MS,
    );
    if (response.status === 401) {
      throw new AuthRequiredError('token 不正确');
    }
    if (!response.ok) {
      throw new Error(`登录失败 (${response.status})`);
    }
    this.conversationCache.clear();
  }

  async logout(): Promise<void> {
    await fetchWithTimeout(this.deps, 
      '/api/auth/logout',
      { method: 'POST', credentials: 'same-origin' },
      AUTH_TIMEOUT_MS,
    ).catch(() => undefined);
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
    this.rejectPending(new AuthRequiredError('已退出登录'));
    this.clearSessionScopedState();
  }

  async connect(): Promise<void> {
    if (this.ws && this.ready && this.ws.readyState === WS_OPEN) return;
    if (this.connecting) return this.connecting;
    this.connecting = this.connectInner()
      .catch((error: unknown) => {
        // Any failed attempt must keep the reconnect chain alive, no matter
        // whether it was started by the backoff timer or by an ordinary
        // request that raced with it.
        if (!(error instanceof AuthRequiredError) && !this.manualClose) {
          this.setConnectionStatus(this.hasConnected ? 'reconnecting' : 'disconnected');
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
      this.deps.timers.clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
  }

  private stopLivenessWatch(): void {
    if (this.livenessTimer !== null) {
      this.deps.timers.clearInterval(this.livenessTimer);
      this.livenessTimer = null;
    }
  }

  private startLivenessWatch(): void {
    this.stopLivenessWatch();
    this.lastFrameAt = this.deps.now();
    this.livenessTimer = this.deps.timers.setInterval(() => {
      const ws = this.ws;
      if (!ws || !this.ready || ws.readyState !== WS_OPEN) return;
      if (this.deps.now() - this.lastFrameAt <= LIVENESS_TIMEOUT_MS) return;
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
    const url = new URL('/api/ws', this.deps.location().origin);
    url.protocol = this.deps.location().protocol === 'https:' ? 'wss:' : 'ws:';
    url.searchParams.set('ticket', ticket);
    const ws = new this.deps.webSocket(url.toString());
    ws.binaryType = 'arraybuffer';
    this.ws = ws;
    this.ready = false;

    await new Promise<void>((resolve, reject) => {
      let opened = false;
      let settled = false;
      const finishReject = (error: Error) => {
        if (settled) return;
        settled = true;
        this.deps.timers.clearTimeout(timeout);
        reject(error);
      };
      const finishResolve = () => {
        if (settled) return;
        settled = true;
        this.deps.timers.clearTimeout(timeout);
        resolve();
      };
      const timeout = this.deps.timers.setTimeout(() => {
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
            platform: this.deps.navigator().platform || 'web',
            mode: 'operator',
          },
          locale: this.deps.navigator().language,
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
              this.updateCachedMeta(meta);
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
        this.lastFrameAt = this.deps.now();
        const data: unknown = event.data;
        if (typeof data === 'string') {
          enqueueMessage(() => {
            if (this.ws === ws) this.handleMessage(data);
          });
          return;
        }
        if (data instanceof ArrayBuffer) {
          enqueueMessage(async () => {
            const text = await this.deps.decodeBinary(data);
            if (this.ws === ws) this.handleMessage(text);
          });
        }
      };
      ws.onerror = () => {
        if (!opened) finishReject(new Error('WebSocket 连接失败'));
      };
      ws.onclose = (event: CloseEvent) => {
        this.deps.timers.clearTimeout(timeout);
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
    const response = await fetchWithTimeout(this.deps, 
      '/api/auth/ws-ticket',
      { method: 'POST', credentials: 'same-origin' },
      CONNECT_TIMEOUT_MS,
    );
    if (response.status === 401) {
      this.notifyAuthLost();
      throw new AuthRequiredError('登录已过期，请重新登录');
    }
    if (!response.ok) {
      throw new GatewayUnavailableError(`获取 WebSocket ticket 失败 (${response.status})`);
    }
    const ticket = parseTicketPayload((await response.json()) as unknown);
    if (!ticket) throw new Error('ticket 响应缺少 ticket');
    return ticket;
  }

  private scheduleReconnect(): void {
    if (this.manualClose || this.reconnectTimer !== null) return;
    const delay = Math.min(10_000, 800 * 2 ** Math.min(this.reconnectAttempts, 4));
    this.reconnectAttempts += 1;
    this.reconnectTimer = this.deps.timers.setTimeout(() => {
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
      this.deps.timers.clearTimeout(pending.timer);
      pending.cleanup();
      pending.reject(error);
      this.pending.delete(id);
    }
  }

  private sendFrame<T>(
    method: string,
    params?: unknown,
    timeoutMs = REQUEST_TIMEOUT_MS,
    signal?: AbortSignal,
  ): Promise<T> {
    if (signal?.aborted) return Promise.reject(abortReason(signal));
    const ws = this.ws;
    if (!ws || ws.readyState !== WS_OPEN) {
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
      let timer = 0;
      let onAbort: (() => void) | undefined;
      const cleanup = () => {
        this.deps.timers.clearTimeout(timer);
        if (onAbort) signal?.removeEventListener('abort', onAbort);
      };
      onAbort = () => {
        if (!this.pending.delete(id)) return;
        cleanup();
        reject(abortReason(signal as AbortSignal));
      };
      timer = this.deps.timers.setTimeout(() => {
        if (!this.pending.delete(id)) return;
        cleanup();
        reject(new GatewayRequestError('timeout', `请求超时: ${method}`, true));
      }, timeoutMs);
      signal?.addEventListener('abort', onAbort, { once: true });
      this.pending.set(id, {
        resolve: resolve as (value: unknown) => void,
        reject,
        timer,
        cleanup,
      });
      try {
        ws.send(JSON.stringify(frame));
      } catch (error) {
        this.pending.delete(id);
        cleanup();
        reject(error instanceof Error ? error : new Error(String(error)));
      }
    });
  }

  private async request<T>(
    method: string,
    params?: unknown,
    timeoutMs = REQUEST_TIMEOUT_MS,
    signal?: AbortSignal,
  ): Promise<T> {
    await this.connect();
    return this.sendFrame<T>(method, params, timeoutMs, signal);
  }

  private handleMessage(raw: string): void {
    let parsed: unknown;
    try {
      parsed = JSON.parse(raw) as unknown;
    } catch {
      return;
    }
    const frame = parseFrame(parsed);
    if (!frame) return;
    if (frame.type === 'res') {
      const pending = this.pending.get(frame.id);
      if (!pending) return;
      this.pending.delete(frame.id);
      this.deps.timers.clearTimeout(pending.timer);
      pending.cleanup();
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
    if (frame.event === 'resync_required') {
      const payload = parseResyncRequiredPayload(frame.payload);
      const conversationIds = new Set<string>([
        ...this.subscriptions.keys(),
        ...this.conversationListeners.keys(),
      ]);
      this.subscriptions.clear();
      for (const conversationId of conversationIds) {
        void this.resyncConversation(conversationId);
      }
      this.emitGlobal({ type: 'resync_required', missed: payload.missed });
      return;
    }
    if (frame.event === 'conversation.upsert') {
      const payload = parseConversationUpsertPayload(frame.payload);
      if (payload) {
        this.updateCachedMeta(payload.conversation);
        this.emitGlobal({ type: 'conversation_upsert', meta: payload.conversation });
      }
      return;
    }
    if (frame.event === 'conversation.removed') {
      const payload = parseConversationRemovedPayload(frame.payload);
      if (payload) {
        this.clearResyncRetryTimer(payload.id);
        this.subscriptions.delete(payload.id);
        this.bufferedEvents.delete(payload.id);
        this.conversationCache.delete(payload.id);
        this.emitGlobal({ type: 'conversation_removed', id: payload.id });
      }
      return;
    }
    if (frame.event === 'notification.created') {
      const payload = parseNotificationCreatedPayload(frame.payload);
      if (payload) {
        this.emitGlobal({
          type: 'notification_created',
          notification: payload.notification,
          unreadCount: payload.unreadCount,
        });
      }
      return;
    }
    if (frame.event === 'conversation.event') {
      const payload = parseConversationEventPayload(frame.payload);
      if (!payload) return;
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
    appendCoalescedConversationEvent(buffer, event);
    if (buffer.length > 512) buffer.shift();
  }

  private async resyncConversation(conversationId: string): Promise<void> {
    if (this.resyncing.has(conversationId) || !this.ready) return;
    this.resyncing.add(conversationId);
    try {
      await this.withConversationLock(conversationId, async () => {
        if (!this.ready) return;
        const synced = await this.recoverConversationSubscription(conversationId);
        if (!synced) return;
        this.deliverConversationEvent(conversationId, {
          type: 'snapshot',
          conversation: synced.detail,
        });
      });
    } finally {
      this.resyncing.delete(conversationId);
    }
  }

  private async resubscribeAll(): Promise<void> {
    const conversationIds = new Set<string>([
      ...this.subscriptions.keys(),
      ...this.conversationListeners.keys(),
    ]);
    for (const conversationId of conversationIds) {
      if (!this.ready || this.manualClose) return;
      await this.withConversationLock(conversationId, async () => {
        if (!this.ready) return;
        if (
          !this.subscriptions.has(conversationId) &&
          !this.conversationListeners.has(conversationId)
        ) {
          return;
        }
        const synced = await this.recoverConversationSubscription(conversationId);
        if (!synced) return;
        this.deliverConversationEvent(conversationId, {
          type: 'snapshot',
          conversation: synced.detail,
        });
      }).catch((error: unknown) => {
        console.error('重新订阅会话失败', conversationId, error);
      });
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
      this.clearResyncRetryTimer(conversationId);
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
    this.clearResyncRetryTimer(conversationId);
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
    submissionId?: string,
  ): Promise<{
    queued: boolean;
    steered: boolean;
    position?: number;
    paused: boolean;
  }> {
    const result = await this.request<ConversationSendResult>('conversation.send', {
      id,
      text,
      submissionId: submissionId ?? clientId(),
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

  async retryConversation(id: string, messageId?: string, submissionId?: string): Promise<{
    queued: boolean;
    steered: boolean;
    position?: number;
    paused: boolean;
  }> {
    const result = await this.request<ConversationSendResult>('conversation.retry', {
      id,
      submissionId: submissionId ?? clientId(),
      ...(messageId ? { messageId } : {}),
    } satisfies ConversationRetryParams);
    return {
      queued: result.queued,
      steered: Boolean(result.steered),
      position: result.position ?? undefined,
      paused: result.paused,
    };
  }

  async interrupt(id: string): Promise<{ ok: boolean; code?: string; message?: string }> {
    const result = await this.request<ConversationInterruptResult>(
      'conversation.interrupt',
      { id } satisfies ConversationIdParams,
    );
    return {
      ok: result.ok,
      code: result.code ?? undefined,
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
    limit = PAGE_SIZE.history,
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

  async search(query: string, limit = PAGE_SIZE.search): Promise<SearchHit[]> {
    const result = await this.request<ConversationsSearchResult>('conversations.search', {
      query,
      limit,
    } satisfies ConversationsSearchParams);
    return result.hits;
  }

  async listSubagents(
    conversationId: string,
    signal?: AbortSignal,
  ): Promise<SubagentsListResult> {
    return this.request<SubagentsListResult>(
      'subagents.list',
      { conversationId } satisfies SubagentsListParams,
      REQUEST_TIMEOUT_MS,
      signal,
    );
  }

  async getSubagent(
    conversationId: string,
    subagentId: string,
    beforeSeq?: number | null,
    limit = PAGE_SIZE.subagents,
    signal?: AbortSignal,
  ): Promise<SubagentDetailResult> {
    const params: SubagentGetParams = { conversationId, subagentId, limit };
    if (beforeSeq != null) params.beforeSeq = beforeSeq;
    return this.request<SubagentDetailResult>(
      'subagent.get',
      params,
      REQUEST_TIMEOUT_MS,
      signal,
    );
  }

  async listProcesses(
    conversationId: string,
    signal?: AbortSignal,
  ): Promise<ProcessesListResult> {
    return this.request<ProcessesListResult>(
      'processes.list',
      { conversationId } satisfies ProcessesListParams,
      REQUEST_TIMEOUT_MS,
      signal,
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

  async listCronRuns(jobId?: string, limit = PAGE_SIZE.cronRuns): Promise<CronRunInfo[]> {
    const params: CronRunsListParams = { limit };
    if (jobId) params.jobId = jobId;
    const result = await this.request<CronRunsListResult>('cron.runs.list', params);
    return result.runs;
  }

  async getCronRun(
    id: string,
    beforeSeq?: number | null,
    limit = PAGE_SIZE.cronRunHistory,
  ): Promise<CronRunDetailResult> {
    const params: CronRunGetParams = { id, limit };
    if (beforeSeq != null) params.beforeSeq = beforeSeq;
    return this.request<CronRunDetailResult>('cron.run.get', params);
  }

  async listNotifications(
    params?: {
      limit?: number;
      offset?: number;
      unreadOnly?: boolean;
    },
    signal?: AbortSignal,
  ): Promise<NotificationsListResult> {
    const payload: NotificationsListParams = {};
    if (params?.limit != null) payload.limit = params.limit;
    if (params?.offset != null) payload.offset = params.offset;
    if (params?.unreadOnly != null) payload.unreadOnly = params.unreadOnly;
    return this.request<NotificationsListResult>(
      'notifications.list',
      payload,
      REQUEST_TIMEOUT_MS,
      signal,
    );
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

  /** Uploads use XHR for progress events; the factory is injectable via deps. */
  uploadAttachment(
    conversationId: string,
    file: File,
    signal?: AbortSignal,
    onProgress?: (fraction: number) => void,
  ): Promise<AttachmentInfo> {
    const url = `/api/conversations/${encodeURIComponent(conversationId)}/attachments?name=${encodeURIComponent(file.name || 'attachment')}`;
    return new Promise<AttachmentInfo>((resolve, reject) => {
      if (signal?.aborted) {
        reject(abortReason(signal));
        return;
      }
      const xhr = this.deps.createXhr();
      xhr.open('POST', url);
      xhr.withCredentials = true;
      xhr.setRequestHeader('Content-Type', file.type || 'application/octet-stream');
      let settled = false;
      let timedOut = false;
      let timer = 0;
      let handleAbort: (() => void) | undefined;
      const cleanup = () => {
        this.deps.timers.clearTimeout(timer);
        if (handleAbort) signal?.removeEventListener('abort', handleAbort);
      };
      const fail = (error: Error) => {
        if (settled) return;
        settled = true;
        cleanup();
        reject(error);
      };
      const succeed = (attachment: AttachmentInfo) => {
        if (settled) return;
        settled = true;
        cleanup();
        resolve(attachment);
      };
      handleAbort = () => {
        xhr.abort();
        fail(abortReason(signal as AbortSignal));
      };
      signal?.addEventListener('abort', handleAbort, { once: true });
      timer = this.deps.timers.setTimeout(() => {
        timedOut = true;
        xhr.abort();
        fail(new GatewayUnavailableError('附件上传超时，请稍后重试'));
      }, UPLOAD_TIMEOUT_MS);
      xhr.upload.onprogress = (event) => {
        if (!event.lengthComputable || event.total <= 0) return;
        onProgress?.(Math.min(1, Math.max(0, event.loaded / event.total)));
      };
      xhr.onerror = () => fail(new GatewayUnavailableError('附件上传失败：网络错误'));
      xhr.onabort = () => {
        if (settled) return;
        fail(
          timedOut
            ? new GatewayUnavailableError('附件上传超时，请稍后重试')
            : signal?.aborted
              ? abortReason(signal)
              : new Error('附件上传已取消'),
        );
      };
      xhr.onload = () => {
        if (settled) return;
        if (xhr.status === 401) {
          this.notifyAuthLost();
          fail(new AuthRequiredError('登录已过期，请重新登录'));
          return;
        }
        let parsed: unknown = null;
        try {
          parsed = JSON.parse(xhr.responseText) as unknown;
        } catch {
          parsed = null;
        }
        const record =
          typeof parsed === 'object' && parsed !== null
            ? (parsed as Record<string, unknown>)
            : null;
        if (xhr.status >= 200 && xhr.status < 300) {
          const attachment = parseAttachmentInfo(parsed);
          if (!attachment) {
            fail(new Error('附件上传响应无效'));
            return;
          }
          onProgress?.(1);
          succeed(attachment);
          return;
        }
        const detail =
          typeof record?.message === 'string' && record.message.length > 0
            ? record.message
            : typeof record?.error === 'string' && record.error.length > 0
              ? record.error
              : null;
        fail(new Error(detail || `附件上传失败 (${xhr.status})`));
      };
      xhr.send(file);
    });
  }
}

/** Factory for creating isolated backend instances (tests/tools can inject deps). */
export function createGatewayBackend(deps?: GatewayBackendDeps): GatewayBackend {
  return new GatewayBackend(deps);
}
