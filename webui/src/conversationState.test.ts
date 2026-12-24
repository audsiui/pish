import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  appendCoalescedConversationEvent,
  applyConversationEvent,
} from './conversationState';
import type {
  AssistantMessage,
  ChatMessage,
  ClarifyPart,
  ConversationDetail,
  ConversationEvent,
  SystemMessage,
  UserMessage,
} from './types';

afterEach(() => {
  vi.useRealTimers();
});

function assistantMessage(
  id: string,
  overrides: Partial<AssistantMessage> = {},
): AssistantMessage {
  return {
    id,
    role: 'assistant',
    parts: [],
    state: 'streaming',
    at: '2026-01-01T00:00:00Z',
    ...overrides,
  };
}

function systemMessage(id: string, text = id): SystemMessage {
  return { id, role: 'system', text, at: '2026-01-01T00:00:00Z' };
}

const pendingClarify = {
  clarifyId: 'clarify-1',
  question: 'Which option?',
  multiSelect: false,
  index: 0,
  total: 1,
  choices: [{ label: 'A' }, { label: 'B' }],
};

function userMessage(id: string, text = id): UserMessage {
  return { id, role: 'user', text, at: '2026-01-01T00:00:00Z' };
}

function detail(messages: ChatMessage[], hasMore = true, nextBeforeSeq: number | null = 4): ConversationDetail {
  return {
    meta: {
      id: 'conversation-1',
      title: 'Test',
      model: 'model',
      createdAt: '2026-01-01T00:00:00Z',
      updatedAt: '2026-01-01T00:00:00Z',
      preview: '',
      running: false,
    },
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
    usage: {
      promptTokens: 0,
      completionTokens: 0,
      totalTokens: 0,
      cachedTokens: 0,
      costUsd: 0,
    },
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
    hasMore,
    nextBeforeSeq,
  };
}

function snapshotEvent(messages: ChatMessage[]): ConversationEvent {
  return {
    type: 'snapshot',
    conversation: detail(messages, false, null),
  };
}

function messageIds(messages: ChatMessage[]): string[] {
  return messages.map((message) => message.id);
}

describe('applyConversationEvent snapshot merge', () => {
  it('keeps locally loaded older history and applies the fresh latest page', () => {
    const previous = detail(
      [userMessage('old-1'), userMessage('m-2'), userMessage('m-3', 'stale')],
      true,
      2,
    );
    const incoming = [userMessage('m-3', 'fresh'), userMessage('m-4')];
    const next = applyConversationEvent(previous, snapshotEvent(incoming));

    expect(messageIds(next.messages)).toEqual(['old-1', 'm-2', 'm-3', 'm-4']);
    expect(next.messages[2]).toMatchObject({ id: 'm-3', text: 'fresh' });
    expect(next.hasMore).toBe(true);
    expect(next.nextBeforeSeq).toBe(2);
  });

  it('drops archived tail messages missing from the snapshot', () => {
    const previous = detail(
      [userMessage('m-1'), userMessage('m-2'), userMessage('m-3'), userMessage('m-4')],
      true,
      1,
    );
    const next = applyConversationEvent(
      previous,
      snapshotEvent([userMessage('m-2'), userMessage('m-3')]),
    );

    expect(messageIds(next.messages)).toEqual(['m-1', 'm-2', 'm-3']);
    expect(next.nextBeforeSeq).toBe(1);
  });

  it('replaces everything when the snapshot shares no message ids', () => {
    const previous = detail([userMessage('old-1'), userMessage('old-2')], true, 5);
    const next = applyConversationEvent(
      previous,
      snapshotEvent([userMessage('new-1'), userMessage('new-2')]),
    );

    expect(messageIds(next.messages)).toEqual(['new-1', 'new-2']);
    expect(next.hasMore).toBe(false);
    expect(next.nextBeforeSeq).toBeNull();
  });

  it('replaces with an empty snapshot when history was cleared', () => {
    const previous = detail([userMessage('old-1')]);
    const next = applyConversationEvent(previous, snapshotEvent([]));
    expect(next.messages).toEqual([]);
  });
});

describe('applyConversationEvent live events', () => {
  it('coalesces adjacent deltas for the same message without reordering other events', () => {
    const events: ConversationEvent[] = [];
    appendCoalescedConversationEvent(events, {
      type: 'text_delta',
      messageId: 'a1',
      delta: 'he',
    });
    appendCoalescedConversationEvent(events, {
      type: 'text_delta',
      messageId: 'a1',
      delta: 'llo',
    });
    appendCoalescedConversationEvent(events, {
      type: 'text_delta',
      messageId: 'a2',
      delta: 'other',
    });
    appendCoalescedConversationEvent(events, {
      type: 'reasoning_delta',
      messageId: 'a2',
      delta: 'r1',
    });
    appendCoalescedConversationEvent(events, {
      type: 'reasoning_delta',
      messageId: 'a2',
      delta: 'r2',
    });
    appendCoalescedConversationEvent(events, {
      type: 'text_delta',
      messageId: 'a2',
      delta: 'after',
    });
    appendCoalescedConversationEvent(events, {
      type: 'completed',
      messageId: 'a2',
    });
    expect(events).toEqual([
      { type: 'text_delta', messageId: 'a1', delta: 'hello' },
      { type: 'text_delta', messageId: 'a2', delta: 'other' },
      { type: 'reasoning_delta', messageId: 'a2', delta: 'r1r2' },
      { type: 'text_delta', messageId: 'a2', delta: 'after' },
      { type: 'completed', messageId: 'a2' },
    ]);
  });

  it('appends user messages and handles assistant_started with steering settlement', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-01-01T00:00:10Z'));
    const streaming = assistantMessage('a-old', {
      parts: [{ kind: 'reasoning', text: 'think', streaming: true, startedAt: Date.now() - 500 }],
    });
    const previous = {
      ...detail([userMessage('u1'), streaming]),
      running: true,
      pendingClarify,
      meta: { ...detail([]).meta, running: true },
    };
    const withUser = applyConversationEvent(previous, {
      type: 'user_message',
      message: userMessage('u2'),
    });
    expect(messageIds(withUser.messages)).toEqual(['u1', 'a-old', 'u2']);

    const next = applyConversationEvent(withUser, {
      type: 'assistant_started',
      messageId: 'a-new',
      turnId: 't1',
    });
    expect(next.running).toBe(true);
    expect(next.meta.running).toBe(true);
    expect(next.pendingClarify).toBeNull();
    expect(messageIds(next.messages)).toEqual(['u1', 'a-old', 'u2', 'a-new']);
    const settled = next.messages[1] as AssistantMessage;
    expect(settled.state).toBe('completed');
    expect(settled.parts[0]).toMatchObject({ kind: 'reasoning', streaming: false });
    expect((settled.parts[0] as { durationMs?: number }).durationMs).toBe(500);
    expect(next.messages[3]).toMatchObject({
      id: 'a-new',
      role: 'assistant',
      state: 'streaming',
      parts: [],
    });

    // Duplicate assistant_started is ignored.
    const duplicate = applyConversationEvent(next, {
      type: 'assistant_started',
      messageId: 'a-new',
      turnId: 't1',
    });
    expect(duplicate).toBe(next);
  });

  it('streams reasoning and text deltas, finalizing reasoning when text or tools start', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-01-01T00:00:05Z'));
    const base = detail([assistantMessage('a1', { activity: { kind: 'waiting', startedAtMs: 1 } })]);
    const firstReasoning = applyConversationEvent(base, {
      type: 'reasoning_delta',
      messageId: 'a1',
      delta: 'first',
    });
    const message1 = firstReasoning.messages[0] as AssistantMessage;
    expect(message1.activity).toBeUndefined();
    expect(message1.parts).toEqual([
      { kind: 'reasoning', text: 'first', streaming: true, startedAt: Date.now() },
    ]);
    const secondReasoning = applyConversationEvent(firstReasoning, {
      type: 'reasoning_delta',
      messageId: 'a1',
      delta: ' second',
    });
    expect((secondReasoning.messages[0] as AssistantMessage).parts).toHaveLength(1);
    expect((secondReasoning.messages[0] as AssistantMessage).parts[0]).toMatchObject({
      text: 'first second',
      streaming: true,
    });

    const withText = applyConversationEvent(secondReasoning, {
      type: 'text_delta',
      messageId: 'a1',
      delta: 'hello',
    });
    const partsAfterText = (withText.messages[0] as AssistantMessage).parts;
    expect(partsAfterText).toHaveLength(2);
    expect(partsAfterText[0]).toMatchObject({ kind: 'reasoning', streaming: false });
    expect(partsAfterText[1]).toEqual({ kind: 'text', text: 'hello' });

    const extended = applyConversationEvent(withText, {
      type: 'text_delta',
      messageId: 'a1',
      delta: ' world',
    });
    expect((extended.messages[0] as AssistantMessage).parts[1]).toEqual({
      kind: 'text',
      text: 'hello world',
    });

    const newReasoning = applyConversationEvent(extended, {
      type: 'reasoning_delta',
      messageId: 'a1',
      delta: 'again',
    });
    expect((newReasoning.messages[0] as AssistantMessage).parts).toHaveLength(3);
    expect((newReasoning.messages[0] as AssistantMessage).parts[2]).toMatchObject({
      kind: 'reasoning',
      text: 'again',
      streaming: true,
    });

    // Events for unknown messages leave the snapshot untouched.
    expect(
      applyConversationEvent(newReasoning, {
        type: 'text_delta',
        messageId: 'missing',
        delta: 'x',
      }),
    ).toBe(newReasoning);
  });

  it('tracks tool_started and tool_completed updates with output/attachment fallbacks', () => {
    const base = detail([assistantMessage('a1')]);
    const started = applyConversationEvent(base, {
      type: 'tool_started',
      messageId: 'a1',
      callId: 'call-1',
      name: 'terminal',
      arguments: '{"cmd":"ls"}',
      index: 1,
      total: 2,
    });
    expect((started.messages[0] as AssistantMessage).parts[0]).toMatchObject({
      kind: 'tool',
      callId: 'call-1',
      name: 'terminal',
      status: 'running',
      index: 1,
      total: 2,
    });
    const attachment = {
      id: 'att-1',
      kind: 'file' as const,
      name: 'out.txt',
      mime: 'text/plain',
      size: 3,
      url: '/api/x',
    };
    const completed = applyConversationEvent(started, {
      type: 'tool_completed',
      messageId: 'a1',
      callId: 'call-1',
      name: 'terminal',
      status: 'ok',
      durationMs: 120,
      output: { text: 'done', totalChars: 4, truncated: false },
      attachments: [attachment],
    });
    expect((completed.messages[0] as AssistantMessage).parts[0]).toMatchObject({
      status: 'ok',
      name: 'terminal',
      durationMs: 120,
      output: { text: 'done', totalChars: 4, truncated: false },
      attachments: [attachment],
    });
    const completedWithoutExtras = applyConversationEvent(completed, {
      type: 'tool_completed',
      messageId: 'a1',
      callId: 'call-1',
      name: 'terminal',
      status: 'error',
      durationMs: 200,
      attachments: [],
      output: null,
    });
    expect((completedWithoutExtras.messages[0] as AssistantMessage).parts[0]).toMatchObject({
      status: 'error',
      durationMs: 200,
      attachments: [attachment],
      output: { text: 'done', totalChars: 4, truncated: false },
    });
  });

  it('adds clarifications once, settles them, and clears pendingClarify', () => {
    const base = detail([assistantMessage('a1')]);
    const requested = applyConversationEvent(base, {
      type: 'clarify_requested',
      messageId: 'a1',
      clarify: pendingClarify,
    });
    expect(requested.pendingClarify).toEqual(pendingClarify);
    const clarifyPart = (requested.messages[0] as AssistantMessage).parts[0] as ClarifyPart;
    expect(clarifyPart).toMatchObject({
      kind: 'clarify',
      clarifyId: 'clarify-1',
      state: 'pending',
      selected: [],
      question: 'Which option?',
    });
    const duplicate = applyConversationEvent(requested, {
      type: 'clarify_requested',
      messageId: 'a1',
      clarify: pendingClarify,
    });
    expect((duplicate.messages[0] as AssistantMessage).parts).toHaveLength(1);
    expect(duplicate.pendingClarify).toEqual(pendingClarify);

    const settled = applyConversationEvent(duplicate, {
      type: 'clarify_settled',
      clarifyId: 'clarify-1',
      reason: 'answered',
      detail: 'A',
    });
    expect(settled.pendingClarify).toBeNull();
    expect((settled.messages[0] as AssistantMessage).parts[0]).toMatchObject({
      kind: 'clarify',
      state: 'settled',
      reason: 'answered',
      detail: 'A',
      selected: [],
    });

    // Settling an unknown clarify with no matching pendingClarify is a no-op.
    const noop = applyConversationEvent(settled, {
      type: 'clarify_settled',
      clarifyId: 'missing',
      reason: 'skipped',
    });
    expect(noop).toBe(settled);

    // A pending clarify id without a matching message part still clears pending.
    const onlyPending: ConversationDetail = {
      ...base,
      pendingClarify: { ...pendingClarify, clarifyId: 'orphan' },
    };
    const cleared = applyConversationEvent(onlyPending, {
      type: 'clarify_settled',
      clarifyId: 'orphan',
      reason: 'cancelled',
    });
    expect(cleared.pendingClarify).toBeNull();
    expect(cleared.messages).toBe(base.messages);
  });

  it('deduplicates attachments and accumulates usage totals', () => {
    const attachment = {
      id: 'att-1',
      kind: 'image' as const,
      name: 'a.png',
      mime: 'image/png',
      size: 10,
      url: '/api/img',
    };
    const base = {
      ...detail([assistantMessage('a1')]),
      usage: {
        promptTokens: 10,
        completionTokens: 5,
        totalTokens: 15,
        cachedTokens: 2,
        costUsd: 0.1,
      },
    };
    const added = applyConversationEvent(base, {
      type: 'attachment_added',
      messageId: 'a1',
      attachment,
    });
    expect((added.messages[0] as AssistantMessage).attachments).toEqual([attachment]);
    const duplicate = applyConversationEvent(added, {
      type: 'attachment_added',
      messageId: 'a1',
      attachment,
    });
    expect((duplicate.messages[0] as AssistantMessage).attachments).toHaveLength(1);

    const usageEvent: ConversationEvent = {
      type: 'usage',
      messageId: 'a1',
      usage: {
        promptTokens: 20,
        completionTokens: 3,
        totalTokens: 23,
        cachedTokens: 4,
        costUsd: 0.2,
      },
    };
    const used = applyConversationEvent(added, usageEvent);
    expect((used.messages[0] as AssistantMessage).usage).toEqual(usageEvent.usage);
    expect(used.usage).toEqual({
      promptTokens: 30,
      completionTokens: 8,
      totalTokens: 38,
      cachedTokens: 6,
      costUsd: 0.3,
    });
    const withoutCached = applyConversationEvent(
      {
        ...base,
        usage: {
          promptTokens: 0,
          completionTokens: 0,
          totalTokens: 0,
          cachedTokens: 0,
          costUsd: 0,
        },
      },
      {
        type: 'usage',
        messageId: 'a1',
        usage: {
          promptTokens: 1,
          completionTokens: 1,
          totalTokens: 2,
          cachedTokens: 0,
          costUsd: 0.000005,
        },
      },
    );
    expect(withoutCached.usage.cachedTokens).toBe(0);
    expect(withoutCached.usage.costUsd).toBe(0.00001);
  });

  it('handles notices, activity dedupe, context usage and system message ordering', () => {
    const base = detail([assistantMessage('a1')]);
    const withNotice = applyConversationEvent(base, {
      type: 'notice',
      messageId: 'a1',
      tone: 'warn',
      text: 'heads up',
    });
    expect((withNotice.messages[0] as AssistantMessage).parts[0]).toEqual({
      kind: 'notice',
      tone: 'warn',
      text: 'heads up',
    });

    const activity = { kind: 'waiting' as const, startedAtMs: 100 };
    const withActivity = applyConversationEvent(withNotice, {
      type: 'activity',
      messageId: 'a1',
      activity,
    });
    expect((withActivity.messages[0] as AssistantMessage).activity).toEqual(activity);
    expect(
      applyConversationEvent(withActivity, {
        type: 'activity',
        messageId: 'a1',
        activity,
      }),
    ).toBe(withActivity);
    const cleared = applyConversationEvent(withActivity, {
      type: 'activity',
      messageId: 'a1',
      activity: null,
    });
    expect((cleared.messages[0] as AssistantMessage).activity).toBeUndefined();

    const contextUsage = {
      usedTokens: 42,
      contextWindow: 1000,
      reservedOutputTokens: 10,
      compressionThreshold: 800,
      systemPromptTokens: 5,
      toolTokens: 3,
      messageTokens: 34,
      messageCount: 2,
      source: 'provider' as const,
    };
    expect(
      applyConversationEvent(base, { type: 'context_usage', contextUsage }).contextUsage,
    ).toEqual(contextUsage);

    // A blank streaming assistant bubble receives an in-turn system notice above it.
    const streaming = {
      ...detail([userMessage('u1'), assistantMessage('a1', { parts: [] })]),
      running: true,
    };
    const inserted = applyConversationEvent(streaming, {
      type: 'system_message',
      message: systemMessage('sys-1', 'memory recall'),
    });
    expect(messageIds(inserted.messages)).toEqual(['u1', 'sys-1', 'a1']);
    const appended = applyConversationEvent(detail([userMessage('u1')]), {
      type: 'system_message',
      message: systemMessage('sys-2'),
    });
    expect(messageIds(appended.messages)).toEqual(['u1', 'sys-2']);
  });

  it('finalizes terminal messages without overriding authoritative running', () => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-01-01T00:00:03Z'));
    const running: ConversationDetail = {
      ...detail([
        assistantMessage('a1', {
          activity: { kind: 'waiting', startedAtMs: 1 },
          parts: [{ kind: 'reasoning', text: 'think', streaming: true, startedAt: Date.now() - 1000 }],
        }),
      ]),
      running: true,
      pendingClarify,
      meta: { ...detail([]).meta, running: true },
    };

    const completed = applyConversationEvent(running, {
      type: 'completed',
      messageId: 'a1',
    });
    expect(completed.running).toBe(true);
    expect(completed.meta.running).toBe(true);
    expect(completed.pendingClarify).toBeNull();
    expect(completed.messages[0]).toMatchObject({ state: 'completed' });
    expect((completed.messages[0] as AssistantMessage).activity).toBeUndefined();
    expect((completed.messages[0] as AssistantMessage).parts[0]).toMatchObject({
      streaming: false,
      durationMs: 1000,
    });

    const interrupted = applyConversationEvent(running, {
      type: 'interrupted',
      messageId: 'a1',
      reason: 'user_stop',
    });
    expect(interrupted.running).toBe(true);
    expect(interrupted.meta.running).toBe(true);
    expect(interrupted.pendingClarify).toBeNull();
    expect(interrupted.messages[0]).toMatchObject({ state: 'interrupted' });
    expect((interrupted.messages[0] as AssistantMessage).parts).toContainEqual({
      kind: 'notice',
      tone: 'warn',
      text: `已中断（${'user_stop'}）`,
    });

    const failed = applyConversationEvent(running, {
      type: 'failed',
      messageId: 'a1',
      error: 'network down',
    });
    expect(failed.running).toBe(true);
    expect(failed.meta.running).toBe(true);
    expect(failed.pendingClarify).toBeNull();
    expect(failed.messages[0]).toMatchObject({ state: 'failed' });
    expect((failed.messages[0] as AssistantMessage).parts).toContainEqual({
      kind: 'notice',
      tone: 'error',
      text: `失败：${'network down'}`,
    });
  });

  it('does not let a late terminal event from an old turn clear a newer turn', () => {
    const withNewTurn: ConversationDetail = {
      ...detail([
        assistantMessage('turn-old', { state: 'streaming' }),
        assistantMessage('turn-new', { state: 'streaming' }),
      ]),
      running: true,
      pendingClarify,
      meta: { ...detail([]).meta, running: true },
    };

    for (const terminal of [
      { type: 'completed' as const, messageId: 'turn-old' },
      { type: 'interrupted' as const, messageId: 'turn-old', reason: 'user_stop' },
      { type: 'failed' as const, messageId: 'turn-old', error: 'old failure' },
    ]) {
      const next = applyConversationEvent(withNewTurn, terminal);
      expect(next.running).toBe(true);
      expect(next.meta.running).toBe(true);
      expect(next.pendingClarify).toEqual(pendingClarify);
      expect(next.messages[0]).toMatchObject({
        id: 'turn-old',
        state:
          terminal.type === 'completed'
            ? 'completed'
            : terminal.type === 'interrupted'
              ? 'interrupted'
              : 'failed',
      });
      expect(next.messages[1]).toMatchObject({ id: 'turn-new', state: 'streaming' });
    }
  });

  it('clears pending clarify only when the terminal event matches the latest turn', () => {
    const current: ConversationDetail = {
      ...detail([assistantMessage('a1')]),
      running: true,
      pendingClarify,
      meta: { ...detail([]).meta, running: true },
    };
    const cleared = applyConversationEvent(current, { type: 'completed', messageId: 'a1' });
    expect(cleared.pendingClarify).toBeNull();
  });

  it('replaces queue, steers, todos, meta and ignores unknown events', () => {
    const base = detail([]);
    const queueItem = { id: 'q1', text: 'queued', createdAt: '2026-01-01T00:00:00Z' };
    expect(
      applyConversationEvent(base, { type: 'queue_updated', queue: [queueItem] }).queue,
    ).toEqual([queueItem]);
    const steer = { id: 's1', text: 'steer', kind: 'user' as const, createdAt: '2026-01-01T00:00:00Z' };
    expect(
      applyConversationEvent(base, { type: 'steer_updated', steers: [steer] }).steers,
    ).toEqual([steer]);
    const todo = {
      id: 'td1',
      content: 'task',
      status: 'pending',
    };
    expect(
      applyConversationEvent(base, { type: 'todo_updated', todos: [todo] }).todos,
    ).toEqual([todo]);
    const meta = { ...detail([]).meta, title: 'Renamed', running: true };
    const updated = applyConversationEvent(base, { type: 'conversation_updated', meta });
    expect(updated.meta).toEqual(meta);
    expect(updated.running).toBe(true);
    const unknown = { type: 'unknown_future_event' } as unknown as ConversationEvent;
    expect(applyConversationEvent(base, unknown)).toBe(base);
  });
});
