import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  AuthRequiredError,
  GatewayBackend,
  GatewayUnavailableError,
  type GatewayTimers,
} from './gatewayBackend';
import type { ConversationDetail, ConversationEvent, GlobalEvent } from './types';

class ManualTimers implements GatewayTimers {
  now = 0;
  private nextId = 1;
  private readonly timeouts = new Map<number, { at: number; handler: () => void }>();
  private readonly intervals = new Map<
    number,
    { every: number; next: number; handler: () => void }
  >();

  setTimeout = (handler: () => void, timeout: number): number => {
    const id = this.nextId++;
    this.timeouts.set(id, { at: this.now + timeout, handler });
    return id;
  };

  clearTimeout = (handle: number): void => {
    this.timeouts.delete(handle);
  };

  setInterval = (handler: () => void, timeout: number): number => {
    const id = this.nextId++;
    this.intervals.set(id, { every: timeout, next: this.now + timeout, handler });
    return id;
  };

  clearInterval = (handle: number): void => {
    this.intervals.delete(handle);
  };

  advance(ms: number): void {
    const target = this.now + ms;
    for (;;) {
      let earliestAt = Number.POSITIVE_INFINITY;
      let kind: 'timeout' | 'interval' | null = null;
      let earliestId = -1;
      for (const [id, entry] of this.timeouts) {
        if (entry.at <= target && entry.at < earliestAt) {
          earliestAt = entry.at;
          kind = 'timeout';
          earliestId = id;
        }
      }
      for (const [id, entry] of this.intervals) {
        if (entry.next <= target && entry.next < earliestAt) {
          earliestAt = entry.next;
          kind = 'interval';
          earliestId = id;
        }
      }
      if (!kind) break;
      this.now = earliestAt;
      if (kind === 'timeout') {
        const entry = this.timeouts.get(earliestId);
        this.timeouts.delete(earliestId);
        entry?.handler();
      } else {
        const entry = this.intervals.get(earliestId);
        if (!entry) continue;
        entry.next = earliestAt + entry.every;
        entry.handler();
      }
    }
    this.now = target;
  }

  pendingTimeouts(): number {
    return this.timeouts.size;
  }

  nextTimeoutIn(): number | null {
    let next = Number.POSITIVE_INFINITY;
    for (const entry of this.timeouts.values()) next = Math.min(next, entry.at);
    return Number.isFinite(next) ? next - this.now : null;
  }
}

interface SentFrame {
  type: string;
  id: string;
  method?: string;
  params?: unknown;
}

class FakeWebSocket {
  static instances: FakeWebSocket[] = [];
  readonly url: string;
  readyState = 0;
  binaryType = 'blob';
  onopen: (() => void) | null = null;
  onmessage: ((event: MessageEvent) => void) | null = null;
  onerror: (() => void) | null = null;
  onclose: ((event: CloseEvent) => void) | null = null;
  sent: SentFrame[] = [];
  closed: { code?: number; reason?: string } | null = null;

  constructor(url: string) {
    this.url = url;
    FakeWebSocket.instances.push(this);
  }

  send(data: string): void {
    this.sent.push(JSON.parse(data) as SentFrame);
  }

  close(code?: number, reason?: string): void {
    if (this.readyState === 3) return;
    this.closed = { code, reason };
    this.readyState = 3;
    this.onclose?.({ code: code ?? 1000, reason: reason ?? '' } as CloseEvent);
  }

  emitOpen(): void {
    this.readyState = 1;
    this.onopen?.();
  }

  emitClose(code = 1006, reason = ''): void {
    this.readyState = 3;
    this.closed = { code, reason };
    this.onclose?.({ code, reason } as CloseEvent);
  }

  emitMessage(value: unknown): void {
    this.onmessage?.({ data: JSON.stringify(value) } as MessageEvent);
  }

  emitRaw(value: string): void {
    this.onmessage?.({ data: value } as MessageEvent);
  }
}

interface Harness {
  backend: GatewayBackend;
  timers: ManualTimers;
  fetchMock: ReturnType<typeof vi.fn>;
  online: Array<{ listener: () => void; removed: boolean }>;
  globals: GlobalEvent[];
  statuses: string[];
  authLost: ReturnType<typeof vi.fn>;
  ticket: { status: number; body: unknown };
  socket(): FakeWebSocket;
  lastSocket(): FakeWebSocket;
}

async function flush(): Promise<void> {
  for (let index = 0; index < 10; index += 1) {
    await Promise.resolve();
  }
}

async function waitUntil(predicate: () => boolean, label = 'condition'): Promise<void> {
  for (let index = 0; index < 500; index += 1) {
    if (predicate()) return;
    await Promise.resolve();
  }
  throw new Error(`timed out waiting for ${label}`);
}

async function waitForFrameCount(
  ws: FakeWebSocket,
  method: string,
  count: number,
): Promise<SentFrame> {
  await waitUntil(
    () => ws.sent.filter((frame) => frame.method === method).length >= count,
    `${method} frame #${count}`,
  );
  const frames = ws.sent.filter((frame) => frame.method === method);
  return frames[count - 1] as SentFrame;
}

function createHarness(): Harness {
  FakeWebSocket.instances = [];
  const timers = new ManualTimers();
  const online: Array<{ listener: () => void; removed: boolean }> = [];
  const ticket = { status: 200, body: { ticket: 'ticket-1' } as unknown };
  const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
    const url = String(input);
    if (url.endsWith('/api/auth/ws-ticket')) {
      return {
        ok: ticket.status >= 200 && ticket.status < 300,
        status: ticket.status,
        json: async () => ticket.body,
      } as Response;
    }
    if (url.endsWith('/api/auth/me')) {
      return { ok: true, status: 200 } as Response;
    }
    if (url.endsWith('/api/auth/login') || url.endsWith('/api/auth/logout')) {
      return { ok: true, status: 200 } as Response;
    }
    throw new Error(`unexpected fetch ${url}`);
  });
  class BoundWebSocket extends FakeWebSocket {
    constructor(url: string) {
      super(url);
    }
  }
  const backend = new GatewayBackend({
    fetch: fetchMock as unknown as typeof fetch,
    WebSocket: BoundWebSocket as unknown as new (url: string) => WebSocket,
    timers,
    now: () => timers.now,
    location: () => ({ origin: 'https://example.test', protocol: 'https:' }),
    navigator: () => ({ platform: 'test-os', language: 'zh-CN' }),
    addOnlineListener: (listener) => {
      const entry = { listener, removed: false };
      online.push(entry);
      return () => {
        entry.removed = true;
      };
    },
    createAbortController: () => new AbortController(),
  });
  const globals: GlobalEvent[] = [];
  backend.subscribeGlobal((event) => globals.push(event));
  const statuses: string[] = [];
  backend.onConnectionStatusChange((status) => statuses.push(status));
  const authLost = vi.fn();
  backend.setAuthLostHandler(authLost);
  return {
    backend,
    timers,
    fetchMock,
    online,
    globals,
    statuses,
    authLost,
    ticket,
    socket: () => {
      const ws = FakeWebSocket.instances.at(-1);
      if (!ws) throw new Error('no websocket created');
      return ws;
    },
    lastSocket: () => {
      const ws = FakeWebSocket.instances.at(-1);
      if (!ws) throw new Error('no websocket created');
      return ws;
    },
  };
}

function lastFrame(ws: FakeWebSocket, method?: string): SentFrame {
  const frames = method ? ws.sent.filter((frame) => frame.method === method) : ws.sent;
  const frame = frames.at(-1);
  if (!frame) throw new Error(`no frame ${method ?? ''}`);
  return frame;
}

function respondFrame(ws: FakeWebSocket, frame: SentFrame, payload: unknown, ok = true): void {
  ws.emitMessage({ type: 'res', id: frame.id, ok, payload });
}

async function connectBackend(harness: Harness): Promise<FakeWebSocket> {
  const promise = harness.backend.connect();
  await flush();
  const ws = harness.socket();
  ws.emitOpen();
  const connectFrame = lastFrame(ws, 'connect');
  respondFrame(ws, connectFrame, { snapshot: { conversations: [] } });
  await promise;
  await flush();
  return ws;
}

function meta(id: string) {
  return {
    id,
    title: `Conversation ${id}`,
    model: 'model',
    createdAt: '2026-01-01T00:00:00Z',
    updatedAt: '2026-01-01T00:00:00Z',
    preview: '',
    running: false,
  };
}

function detail(id: string, messages: ConversationDetail['messages'] = []): ConversationDetail {
  return {
    meta: meta(id),
    messages,
    queue: [],
    steers: [],
    pendingClarify: null,
    settings: { reasoning: 'auto' },
    contextUsage: {
      usedTokens: 0,
      contextWindow: 1000,
      reservedOutputTokens: 0,
      compressionThreshold: 800,
      systemPromptTokens: 0,
      toolTokens: 0,
      messageTokens: 0,
      messageCount: 0,
      source: 'estimated',
    },
    usage: { promptTokens: 0, completionTokens: 0, totalTokens: 0, cachedTokens: 0, costUsd: 0 },
    subagentUsage: {
      promptTokens: 0,
      completionTokens: 0,
      totalTokens: 0,
      cachedTokens: 0,
      costUsd: 0,
    },
    running: false,
    paused: false,
    todos: [],
    hasMore: false,
    nextBeforeSeq: null,
  };
}

function subscribeResult(
  conversation: ConversationDetail | null,
  options: {
    latestSeq?: number;
    epoch?: string;
    replay?: Array<{ seq: number; event: ConversationEvent }>;
    replayGap?: boolean;
  } = {},
) {
  return {
    epoch: options.epoch ?? 'epoch-1',
    latestSeq: options.latestSeq ?? 1,
    replay: options.replay ?? [],
    replayGap: options.replayGap ?? false,
    snapshot: conversation,
  };
}

async function openConversation(
  harness: Harness,
  ws: FakeWebSocket,
  id: string,
  options: { latestSeq?: number; epoch?: string; conversation?: ConversationDetail } = {},
): Promise<SentFrame> {
  const promise = harness.backend.getConversation(id);
  await flush();
  const frame = lastFrame(ws, 'conversation.subscribe');
  expect(frame.params).toMatchObject({ id });
  respondFrame(
    ws,
    frame,
    subscribeResult(options.conversation ?? detail(id), {
      latestSeq: options.latestSeq ?? 1,
      epoch: options.epoch ?? 'epoch-1',
    }),
  );
  await promise;
  await flush();
  return frame;
}

function eventFrame(
  event: string,
  payload: unknown,
): { type: 'event'; event: string; payload: unknown } {
  return { type: 'event', event, payload };
}

beforeEach(() => {
  FakeWebSocket.instances = [];
});

describe('GatewayBackend handshake, ticket and reconnect', () => {
  it('fetches a single-use ticket, connects with protocol caps and reports connected', async () => {
    const harness = createHarness();
    const ws = await connectBackend(harness);
    expect(ws.url).toBe('wss://example.test/api/ws?ticket=ticket-1');
    expect(harness.fetchMock).toHaveBeenCalledWith(
      '/api/auth/ws-ticket',
      expect.objectContaining({ method: 'POST', credentials: 'same-origin' }),
    );
    const connectFrame = lastFrame(ws, 'connect');
    expect(connectFrame.params).toMatchObject({
      minProtocol: 1,
      maxProtocol: 1,
      client: { id: 'pish-webui', platform: 'test-os', mode: 'operator' },
      locale: 'zh-CN',
    });
    expect((connectFrame.params as { caps: string[] }).caps).toContain('ws.delta-subscribe');
    expect(harness.backend.getConnectionStatus()).toBe('connected');
    expect(harness.statuses).toEqual(['connecting', 'connected']);
    expect(harness.authLost).not.toHaveBeenCalled();
  });

  it('rejects invalid ticket payloads and keeps the reconnect chain alive', async () => {
    const harness = createHarness();
    harness.ticket.body = {};
    await expect(harness.backend.connect()).rejects.toThrow('ticket');
    expect(harness.backend.getConnectionStatus()).toBe('disconnected');
    expect(harness.timers.nextTimeoutIn()).toBe(800);
    expect(harness.timers.pendingTimeouts()).toBe(1);
  });

  it('reconnects with exponential backoff and emits reconnected + snapshot upserts', async () => {
    const harness = createHarness();
    const ws = await connectBackend(harness);
    harness.timers.advance(100);
    ws.emitClose(1006, 'network');
    expect(harness.backend.getConnectionStatus()).toBe('reconnecting');
    expect(harness.timers.nextTimeoutIn()).toBe(800);

    // First reconnect attempt fails before the socket opens: backoff doubles.
    harness.timers.advance(800);
    await flush();
    const second = harness.socket();
    expect(second).not.toBe(ws);
    expect(harness.fetchMock).toHaveBeenCalledTimes(2);
    second.emitClose(1006, 'still down');
    await flush();
    expect(harness.backend.getConnectionStatus()).toBe('reconnecting');
    expect(harness.timers.nextTimeoutIn()).toBe(1600);

    harness.timers.advance(1600);
    await flush();
    const third = harness.socket();
    third.emitOpen();
    const connectFrame = lastFrame(third, 'connect');
    respondFrame(third, connectFrame, { snapshot: { conversations: [meta('c1')] } });
    await flush();
    expect(harness.backend.getConnectionStatus()).toBe('connected');
    expect(harness.timers.nextTimeoutIn()).toBeNull();
    expect(harness.globals).toContainEqual({ type: 'conversation_upsert', meta: meta('c1') });
    expect(harness.globals.at(-1)).toEqual({ type: 'reconnected' });
    expect(harness.statuses).toEqual(['connecting', 'connected', 'reconnecting', 'connected']);
  });

  it('triggers authLost when reconnect ticket fetch returns 401 and clears session state', async () => {
    const harness = createHarness();
    const ws = await connectBackend(harness);
    await openConversation(harness, ws, 'c1');
    expect(harness.backend.peekConversation('c1')).not.toBeNull();

    ws.emitClose(1006, 'restart');
    harness.ticket.status = 401;
    harness.ticket.body = { error: 'unauthorized' };
    harness.timers.advance(800);
    await flush();

    expect(harness.authLost).toHaveBeenCalledTimes(1);
    expect(harness.backend.getConnectionStatus()).toBe('disconnected');
    expect(harness.backend.peekConversation('c1')).toBeNull();
    expect(harness.timers.pendingTimeouts()).toBe(0);
    await expect(harness.backend.connect()).rejects.toBeInstanceOf(AuthRequiredError);
    expect(harness.authLost).toHaveBeenCalledTimes(2);
  });
});

describe('GatewayBackend liveness and pending requests', () => {
  it('tears down a half-open socket after 45s without inbound frames', async () => {
    const harness = createHarness();
    const ws = await connectBackend(harness);
    const pending = harness.backend.listConversations();
    await flush();
    const requestFrame = lastFrame(ws, 'conversations.list');
    void requestFrame;

    harness.timers.advance(50_000);
    await flush();
    await expect(pending).rejects.toThrow('连接心跳超时');
    expect(ws.closed).toEqual({ code: undefined, reason: undefined });
    expect(harness.backend.getConnectionStatus()).toBe('reconnecting');
    expect(harness.timers.nextTimeoutIn()).toBe(800);
  });

  it('keeps the connection alive when inbound frames arrive before the timeout', async () => {
    const harness = createHarness();
    const ws = await connectBackend(harness);

    const heartbeat = () => ws.emitMessage(eventFrame('heartbeat', {}));
    harness.timers.advance(20_000);
    heartbeat();
    harness.timers.advance(20_000);
    heartbeat();
    harness.timers.advance(40_000);
    expect(harness.backend.getConnectionStatus()).toBe('connected');
    expect(harness.timers.nextTimeoutIn()).toBeNull();

    // Once frames stop, the next check beyond 45s tears the socket down.
    harness.timers.advance(15_000);
    expect(ws.closed).not.toBeNull();
    expect(harness.backend.getConnectionStatus()).toBe('reconnecting');
  });

  it('rejects requests on disconnect and times requests out', async () => {
    const harness = createHarness();
    const ws = await connectBackend(harness);
    const pending = harness.backend.listConversations();
    await flush();
    ws.emitClose(1006, 'bye');
    await expect(pending).rejects.toThrow('连接已断开');
    expect(harness.timers.nextTimeoutIn()).toBe(800);

    // Reconnect and let a request time out without a response.
    harness.timers.advance(800);
    await flush();
    const second = harness.socket();
    second.emitOpen();
    respondFrame(second, lastFrame(second, 'connect'), { snapshot: { conversations: [] } });
    await flush();
    const timedOut = harness.backend.listConversations();
    await flush();
    for (let index = 0; index < 3; index += 1) {
      harness.timers.advance(20_000);
      second.emitMessage(eventFrame('heartbeat', {}));
    }
    await expect(timedOut).rejects.toMatchObject({ code: 'timeout', retryable: true });
  });
});

describe('GatewayBackend subscription sequencing and resync', () => {
  it('delivers ordered live events, coalesces buffered deltas, and ignores duplicates', async () => {
    const harness = createHarness();
    const ws = await connectBackend(harness);
    const received: ConversationEvent[] = [];
    const unsubscribe = harness.backend.subscribe('c1', (event) => received.push(event));
    // Buffer events before the listener attaches: seq gap triggers resync, so
    // first set up the subscription via getConversation, then detach the
    // listener to exercise buffering and reattach.
    const assistant = {
      id: 'a1',
      role: 'assistant' as const,
      state: 'streaming' as const,
      parts: [],
      at: '2026-01-01T00:00:00Z',
    };
    await openConversation(harness, ws, 'c1', {
      latestSeq: 5,
      conversation: detail('c1', [assistant]),
    });

    ws.emitMessage(
      eventFrame('conversation.event', {
        conversationId: 'c1',
        seq: 6,
        event: { type: 'text_delta', messageId: 'a1', delta: 'a' },
      }),
    );
    ws.emitMessage(
      eventFrame('conversation.event', {
        conversationId: 'c1',
        seq: 7,
        event: { type: 'text_delta', messageId: 'a1', delta: 'b' },
      }),
    );
    // Duplicate/older seq is ignored.
    ws.emitMessage(
      eventFrame('conversation.event', {
        conversationId: 'c1',
        seq: 7,
        event: { type: 'text_delta', messageId: 'a1', delta: 'duplicate' },
      }),
    );
    await flush();
    expect(received.map((event) => event.type)).toEqual(['text_delta', 'text_delta']);
    expect(received).toEqual([
      { type: 'text_delta', messageId: 'a1', delta: 'a' },
      { type: 'text_delta', messageId: 'a1', delta: 'b' },
    ]);
    const cached = harness.backend.peekConversation('c1');
    expect(cached?.messages[0]).toMatchObject({
      parts: [{ kind: 'text', text: 'ab' }],
    });

    // Seq gap triggers recovery from an authoritative full snapshot instead of
    // promoting a replay of stale cached metadata.
    ws.emitMessage(
      eventFrame('conversation.event', {
        conversationId: 'c1',
        seq: 9,
        event: { type: 'text_delta', messageId: 'a1', delta: 'gap' },
      }),
    );
    const resyncFrame = await waitForFrameCount(ws, 'conversation.subscribe', 2);
    expect(resyncFrame.params).toEqual({ id: 'c1', sinceSeq: null });
    respondFrame(
      ws,
      resyncFrame,
      subscribeResult(
        detail('c1', [{ ...assistant, parts: [{ kind: 'text', text: 'abcd' }] }]),
        { latestSeq: 9, epoch: 'epoch-1' },
      ),
    );
    await waitUntil(
      () => received.some((event) => event.type === 'snapshot'),
      'resync snapshot event',
    );
    const snapshot = received.at(-1);
    expect(snapshot?.type).toBe('snapshot');
    expect(snapshot?.type === 'snapshot' && snapshot.conversation.messages[0]).toMatchObject({
      parts: [{ kind: 'text', text: 'abcd' }],
    });
    unsubscribe();
  });

  it('buffers and coalesces live deltas while no listener is attached', async () => {
    const harness = createHarness();
    const ws = await connectBackend(harness);
    const assistant = {
      id: 'a1',
      role: 'assistant' as const,
      state: 'streaming' as const,
      parts: [],
      at: '2026-01-01T00:00:00Z',
    };
    // getConversation establishes the server subscription before React
    // attaches its listener (the disposed-effect race).
    await openConversation(harness, ws, 'c1', {
      latestSeq: 1,
      conversation: detail('c1', [assistant]),
    });
    ws.emitMessage(
      eventFrame('conversation.event', {
        conversationId: 'c1',
        seq: 2,
        event: { type: 'text_delta', messageId: 'a1', delta: 'x' },
      }),
    );
    ws.emitMessage(
      eventFrame('conversation.event', {
        conversationId: 'c1',
        seq: 3,
        event: { type: 'text_delta', messageId: 'a1', delta: 'y' },
      }),
    );
    await flush();
    const received: ConversationEvent[] = [];
    const unsubscribe = harness.backend.subscribe('c1', (event) => received.push(event));
    expect(received).toEqual([{ type: 'text_delta', messageId: 'a1', delta: 'xy' }]);
    unsubscribe();
  });

  it('resync_required rejects replay-only recovery and rebuilds an authoritative idle snapshot', async () => {
    const harness = createHarness();
    const ws = await connectBackend(harness);
    const received: ConversationEvent[] = [];
    const unsubscribe = harness.backend.subscribe('c1', (event) => received.push(event));
    const runningDetail: ConversationDetail = {
      ...detail('c1'),
      running: true,
      meta: { ...meta('c1'), running: true },
    };
    await openConversation(harness, ws, 'c1', {
      latestSeq: 5,
      epoch: 'epoch-1',
      conversation: runningDetail,
    });
    expect(harness.backend.peekConversation('c1')?.running).toBe(true);
    received.length = 0;

    ws.emitMessage(eventFrame('resync_required', { missed: 3 }));
    await waitUntil(
      () =>
        harness.globals.some(
          (event) => event.type === 'resync_required' && event.missed === 3,
        ),
      'resync_required global event',
    );
    const firstFrame = await waitForFrameCount(ws, 'conversation.subscribe', 2);
    expect(firstFrame.params).toEqual({ id: 'c1', sinceSeq: null });

    // A replay-only reply with snapshot:null must not be promoted to an
    // authoritative snapshot from the stale cached running:true.
    respondFrame(
      ws,
      firstFrame,
      subscribeResult(null, {
        latestSeq: 6,
        epoch: 'epoch-1',
        replay: [{ seq: 6, event: { type: 'completed', messageId: 'turn-t1' } }],
      }),
    );
    const fallbackFrame = await waitForFrameCount(ws, 'conversation.subscribe', 3);
    expect(fallbackFrame.params).toEqual({ id: 'c1', sinceSeq: null });

    const idleDetail: ConversationDetail = {
      ...detail('c1'),
      running: false,
      meta: { ...meta('c1'), running: false },
    };
    respondFrame(
      ws,
      fallbackFrame,
      subscribeResult(idleDetail, { latestSeq: 6, epoch: 'epoch-1' }),
    );
    await waitUntil(
      () => received.some((event) => event.type === 'snapshot'),
      'recovered snapshot event',
    );
    expect(harness.backend.peekConversation('c1')).toMatchObject({
      running: false,
      meta: { running: false },
    });
    expect(received.filter((event) => event.type === 'snapshot').at(-1)).toMatchObject({
      type: 'snapshot',
      conversation: { running: false, meta: { running: false } },
    });
    expect(
      received.some((event) => event.type === 'snapshot' && event.conversation.running),
    ).toBe(false);
    unsubscribe();
  });

  it('reconnect hello upsert clears cached running and replay-only recovery cannot restore stale true', async () => {
    const harness = createHarness();
    const ws = await connectBackend(harness);
    const received: ConversationEvent[] = [];
    const unsubscribe = harness.backend.subscribe('c1', (event) => received.push(event));
    const runningDetail: ConversationDetail = {
      ...detail('c1'),
      running: true,
      meta: { ...meta('c1'), running: true },
    };
    await openConversation(harness, ws, 'c1', {
      latestSeq: 5,
      epoch: 'epoch-1',
      conversation: runningDetail,
    });
    expect(harness.backend.peekConversation('c1')?.running).toBe(true);
    received.length = 0;

    ws.emitClose(1006, 'network');
    harness.timers.advance(800);
    await flush();
    const second = harness.socket();
    second.emitOpen();
    const helloFrame = lastFrame(second, 'connect');
    const idleMeta = { ...meta('c1'), title: 'Finished while offline', running: false };
    respondFrame(second, helloFrame, {
      snapshot: { conversations: [idleMeta] },
    });

    const subscribeFrame = await waitForFrameCount(
      second,
      'conversation.subscribe',
      1,
    );
    // Hello upsert immediately refreshed the cached detail before resubscribe.
    expect(harness.globals).toContainEqual({
      type: 'conversation_upsert',
      meta: idleMeta,
    });
    expect(harness.backend.peekConversation('c1')).toMatchObject({
      running: false,
      meta: { running: false, title: 'Finished while offline' },
    });
    expect(subscribeFrame.params).toEqual({ id: 'c1', sinceSeq: null });

    respondFrame(
      second,
      subscribeFrame,
      subscribeResult(null, {
        latestSeq: 6,
        epoch: 'epoch-1',
        replay: [{ seq: 6, event: { type: 'completed', messageId: 'turn-t1' } }],
      }),
    );
    const fallbackFrame = await waitForFrameCount(
      second,
      'conversation.subscribe',
      2,
    );
    expect(fallbackFrame.params).toEqual({ id: 'c1', sinceSeq: null });
    const idleDetail: ConversationDetail = {
      ...detail('c1'),
      running: false,
      meta: idleMeta,
    };
    respondFrame(
      second,
      fallbackFrame,
      subscribeResult(idleDetail, { latestSeq: 6, epoch: 'epoch-1' }),
    );
    await waitUntil(
      () => received.some((event) => event.type === 'snapshot'),
      'reconnected snapshot event',
    );
    expect(harness.backend.peekConversation('c1')).toMatchObject({
      running: false,
      meta: { running: false },
    });
    expect(received.filter((event) => event.type === 'snapshot').at(-1)).toMatchObject({
      type: 'snapshot',
      conversation: { running: false, meta: { running: false } },
    });
    expect(
      received.some((event) => event.type === 'snapshot' && event.conversation.running),
    ).toBe(false);
    unsubscribe();
  });

  it('reconnect keeps authoritative running true when the conversation is still running', async () => {
    const harness = createHarness();
    const ws = await connectBackend(harness);
    const received: ConversationEvent[] = [];
    const unsubscribe = harness.backend.subscribe('c1', (event) => received.push(event));
    const runningMeta = { ...meta('c1'), running: true };
    const runningDetail: ConversationDetail = {
      ...detail('c1'),
      running: true,
      meta: runningMeta,
    };
    await openConversation(harness, ws, 'c1', {
      latestSeq: 5,
      epoch: 'epoch-1',
      conversation: runningDetail,
    });
    received.length = 0;

    ws.emitClose(1006, 'network');
    harness.timers.advance(800);
    await flush();
    const second = harness.socket();
    second.emitOpen();
    const helloFrame = lastFrame(second, 'connect');
    const resumedMeta = { ...runningMeta, title: 'Still running' };
    respondFrame(second, helloFrame, {
      snapshot: { conversations: [resumedMeta] },
    });

    const subscribeFrame = await waitForFrameCount(
      second,
      'conversation.subscribe',
      1,
    );
    expect(subscribeFrame.params).toEqual({ id: 'c1', sinceSeq: null });
    const resumedDetail: ConversationDetail = {
      ...runningDetail,
      meta: resumedMeta,
    };
    respondFrame(
      second,
      subscribeFrame,
      subscribeResult(resumedDetail, { latestSeq: 6, epoch: 'epoch-1' }),
    );
    await waitUntil(
      () => received.some((event) => event.type === 'snapshot'),
      'running reconnect snapshot event',
    );
    expect(harness.backend.peekConversation('c1')).toMatchObject({
      running: true,
      meta: { running: true, title: 'Still running' },
    });
    expect(received.filter((event) => event.type === 'snapshot').at(-1)).toMatchObject({
      type: 'snapshot',
      conversation: { running: true, meta: { running: true, title: 'Still running' } },
    });
    unsubscribe();
  });

  it('syncs cached detail.running when conversation.upsert arrives', async () => {
    const harness = createHarness();
    const ws = await connectBackend(harness);
    await openConversation(harness, ws, 'c1', {
      conversation: {
        ...detail('c1'),
        running: true,
        meta: { ...meta('c1'), running: true },
      },
    });
    expect(harness.backend.peekConversation('c1')).toMatchObject({
      running: true,
      meta: { running: true },
    });

    ws.emitMessage(
      eventFrame('conversation.upsert', {
        conversation: { ...meta('c1'), title: 'Settled', running: false },
      }),
    );
    await flush();
    const cached = harness.backend.peekConversation('c1');
    expect(cached?.running).toBe(false);
    expect(cached?.meta).toMatchObject({ id: 'c1', title: 'Settled', running: false });
    expect(harness.globals).toContainEqual({
      type: 'conversation_upsert',
      meta: { ...meta('c1'), title: 'Settled', running: false },
    });
  });

  it('drops a removed conversation and keeps an LRU of five cached conversations', async () => {
    const harness = createHarness();
    const ws = await connectBackend(harness);
    const unsubscribe = harness.backend.subscribe('c1', () => undefined);
    for (const id of ['c1', 'c2', 'c3', 'c4', 'c5', 'c6']) {
      await openConversation(harness, ws, id);
    }
    expect(harness.backend.peekConversation('c1')).toBeNull();
    expect(harness.backend.peekConversation('c2')).not.toBeNull();
    await openConversation(harness, ws, 'c7');
    expect(harness.backend.peekConversation('c3')).toBeNull();
    expect(harness.backend.peekConversation('c2')).not.toBeNull();
    expect(harness.backend.peekConversation('c4')).not.toBeNull();

    ws.emitMessage(
      eventFrame('conversation.upsert', {
        conversation: { ...meta('c2'), title: 'Updated' },
      }),
    );
    ws.emitMessage(eventFrame('conversation.removed', { id: 'c2' }));
    await flush();
    expect(harness.globals).toContainEqual({
      type: 'conversation_upsert',
      meta: { ...meta('c2'), title: 'Updated' },
    });
    expect(harness.globals).toContainEqual({ type: 'conversation_removed', id: 'c2' });
    expect(harness.backend.peekConversation('c2')).toBeNull();
    unsubscribe();
  });

  it('removes the injected online listener and cleans up on dispose', async () => {
    const harness = createHarness();
    const ws = await connectBackend(harness);
    const pending = harness.backend.listConversations();
    await flush();
    const listener = harness.online[0];
    expect(listener?.removed).toBe(false);

    harness.backend.dispose();
    expect(listener?.removed).toBe(true);
    expect(ws.closed).toEqual({ code: 1000, reason: 'dispose' });
    await expect(pending).rejects.toBeInstanceOf(GatewayUnavailableError);
    expect(harness.backend.getConnectionStatus()).toBe('disconnected');
    expect(harness.timers.pendingTimeouts()).toBe(0);

    // A stale online event after dispose must be ignored.
    listener?.listener();
    await flush();
    expect(FakeWebSocket.instances).toHaveLength(1);
    harness.backend.dispose();
  });
});
