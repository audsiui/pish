import { describe, expect, it } from 'vitest';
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

const meta = {
  id: 'c1',
  title: 'Title',
  model: 'model',
  createdAt: '2026-01-01T00:00:00Z',
  updatedAt: '2026-01-01T00:00:00Z',
  preview: '',
  running: false,
};

const notification = {
  id: 'n1',
  title: 'Title',
  body: 'Body',
  kind: 'cron_done',
  channel: 'webui',
  createdAt: '2026-01-01T00:00:00Z',
  target: 'run',
  read: false,
};

const attachment = {
  id: 'a1',
  kind: 'file',
  name: 'a.txt',
  mime: 'text/plain',
  size: 12,
  url: '/api/x',
};

describe('protocolEvents runtime validation', () => {
  it('validates conversation upsert payloads', () => {
    expect(parseConversationUpsertPayload({ conversation: meta })).toEqual({
      conversation: meta,
    });
    expect(parseConversationUpsertPayload(null)).toBeNull();
    expect(parseConversationUpsertPayload([])).toBeNull();
    expect(parseConversationUpsertPayload({ conversation: {} })).toBeNull();
    expect(
      parseConversationUpsertPayload({ conversation: { ...meta, running: 'yes' } }),
    ).toBeNull();
    expect(
      parseConversationUpsertPayload({ conversation: { ...meta, title: 123 } }),
    ).toBeNull();
    expect(
      parseConversationUpsertPayload({ conversation: { ...meta, updatedAt: undefined } }),
    ).toBeNull();
  });

  it('validates conversation removed payloads', () => {
    expect(parseConversationRemovedPayload({ id: 'c1' })).toEqual({ id: 'c1' });
    expect(parseConversationRemovedPayload({ id: '' })).toBeNull();
    expect(parseConversationRemovedPayload({ id: 5 })).toBeNull();
    expect(parseConversationRemovedPayload('c1')).toBeNull();
  });

  it('validates notification payloads', () => {
    expect(
      parseNotificationCreatedPayload({ notification, unreadCount: 3 }),
    ).toEqual({ notification, unreadCount: 3 });
    expect(
      parseNotificationCreatedPayload({ notification, unreadCount: Number.NaN }),
    ).toBeNull();
    expect(
      parseNotificationCreatedPayload({ notification: { ...notification, read: 'no' }, unreadCount: 1 }),
    ).toBeNull();
    expect(
      parseNotificationCreatedPayload({ notification: { ...notification, body: null }, unreadCount: 1 }),
    ).toBeNull();
    expect(parseNotificationCreatedPayload({ notification, unreadCount: 1, extra: true })).toEqual({
      notification,
      unreadCount: 1,
    });
  });

  it('validates resync and ticket payloads', () => {
    expect(parseResyncRequiredPayload({ missed: 4 })).toEqual({ missed: 4 });
    expect(parseResyncRequiredPayload({ missed: '4' })).toEqual({});
    expect(parseResyncRequiredPayload(undefined)).toEqual({});
    expect(parseResyncRequiredPayload({ missed: Infinity })).toEqual({});
    expect(parseTicketPayload({ ticket: 't-1' })).toBe('t-1');
    expect(parseTicketPayload({ ticket: '' })).toBeNull();
    expect(parseTicketPayload({ ticket: 1 })).toBeNull();
    expect(parseTicketPayload(null)).toBeNull();
  });

  it('validates frame envelopes', () => {
    expect(parseFrame({ type: 'res', id: '1', ok: true, payload: { x: 1 } })).toMatchObject({
      type: 'res',
      id: '1',
      ok: true,
    });
    expect(parseFrame({ type: 'res', id: 2, ok: true })).toBeNull();
    expect(parseFrame({ type: 'res', id: '1', ok: 'yes' })).toBeNull();
    expect(parseFrame({ type: 'res', id: '1' })).toBeNull();
    expect(parseFrame({ type: 'event', event: 'conversation.event', payload: {} })).toMatchObject({
      type: 'event',
      event: 'conversation.event',
    });
    expect(parseFrame({ type: 'event', event: 1 })).toBeNull();
    expect(parseFrame({ type: 'other' })).toBeNull();
    expect(parseFrame(null)).toBeNull();
    expect(parseFrame([])).toBeNull();
    expect(parseFrame('res')).toBeNull();
  });

  it('validates attachment and conversation event payloads', () => {
    expect(parseAttachmentInfo(attachment)).toEqual(attachment);
    expect(parseAttachmentInfo({ ...attachment, kind: 'video' })).toBeNull();
    expect(parseAttachmentInfo({ ...attachment, size: -Infinity })).toBeNull();
    expect(parseAttachmentInfo({ ...attachment, url: undefined })).toBeNull();
    expect(parseAttachmentInfo([])).toBeNull();

    const eventPayload = {
      conversationId: 'c1',
      seq: 12,
      event: { type: 'text_delta', messageId: 'a1', delta: 'hi' },
    };
    expect(parseConversationEventPayload(eventPayload)).toEqual(eventPayload);
    expect(parseConversationEventPayload({ ...eventPayload, seq: undefined })).toBeNull();
    expect(parseConversationEventPayload({ ...eventPayload, event: {} })).toBeNull();
    expect(parseConversationEventPayload({ ...eventPayload, event: { type: 1 } })).toBeNull();
    expect(parseConversationEventPayload(null)).toBeNull();
  });
});
