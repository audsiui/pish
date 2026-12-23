import type {
  AttachmentInfo,
  ConversationEventPayload,
  ConversationRemovedPayload,
  ConversationUpsertPayload,
  EventFrame,
  NotificationCreatedPayload,
  ResponseFrame,
} from './protocol.generated';
import type { ConversationMeta, NotificationInfo } from './types';

/**
 * Lightweight runtime validation for gateway event payloads. Keeps malformed
 * frames from reaching the UI while avoiding a full schema validator.
 */

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isString(value: unknown): value is string {
  return typeof value === 'string';
}

function isFiniteNumber(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

function parseConversationMeta(value: unknown): ConversationMeta | null {
  if (!isRecord(value)) return null;
  if (
    !isString(value.id) ||
    !isString(value.title) ||
    !isString(value.model) ||
    !isString(value.updatedAt) ||
    typeof value.running !== 'boolean'
  ) {
    return null;
  }
  return value as unknown as ConversationMeta;
}

function parseNotification(value: unknown): NotificationInfo | null {
  if (!isRecord(value)) return null;
  if (
    !isString(value.id) ||
    !isString(value.title) ||
    !isString(value.body) ||
    !isString(value.kind) ||
    !isString(value.channel) ||
    !isString(value.createdAt) ||
    !isString(value.target) ||
    typeof value.read !== 'boolean'
  ) {
    return null;
  }
  return value as unknown as NotificationInfo;
}

export function parseResyncRequiredPayload(payload: unknown): { missed?: number } {
  if (!isRecord(payload)) return {};
  return isFiniteNumber(payload.missed) ? { missed: payload.missed } : {};
}

export function parseConversationUpsertPayload(
  payload: unknown,
): ConversationUpsertPayload | null {
  if (!isRecord(payload)) return null;
  const conversation = parseConversationMeta(payload.conversation);
  if (!conversation) return null;
  return { conversation };
}

export function parseConversationRemovedPayload(
  payload: unknown,
): ConversationRemovedPayload | null {
  if (!isRecord(payload) || !isString(payload.id) || payload.id.length === 0) return null;
  return { id: payload.id };
}

export function parseNotificationCreatedPayload(
  payload: unknown,
): NotificationCreatedPayload | null {
  if (!isRecord(payload)) return null;
  const notification = parseNotification(payload.notification);
  if (!notification || !isFiniteNumber(payload.unreadCount)) return null;
  return { notification, unreadCount: payload.unreadCount };
}

export function parseFrame(value: unknown): ResponseFrame | EventFrame | null {
  if (!isRecord(value) || !isString(value.type)) return null;
  if (value.type === 'res') {
    if (!isString(value.id) || typeof value.ok !== 'boolean') return null;
    return value as unknown as ResponseFrame;
  }
  if (value.type === 'event') {
    if (!isString(value.event)) return null;
    return value as unknown as EventFrame;
  }
  return null;
}

export function parseTicketPayload(value: unknown): string | null {
  if (!isRecord(value) || !isString(value.ticket) || value.ticket.length === 0) {
    return null;
  }
  return value.ticket;
}

export function parseAttachmentInfo(value: unknown): AttachmentInfo | null {
  if (!isRecord(value)) return null;
  const kind = value.kind;
  if (
    !isString(value.id) ||
    !isString(value.name) ||
    !isString(value.mime) ||
    !isString(value.url) ||
    (kind !== 'image' && kind !== 'file') ||
    !isFiniteNumber(value.size)
  ) {
    return null;
  }
  return value as unknown as AttachmentInfo;
}

export function parseConversationEventPayload(
  payload: unknown,
): ConversationEventPayload | null {
  if (!isRecord(payload)) return null;
  if (
    !isString(payload.conversationId) ||
    !isFiniteNumber(payload.seq) ||
    !isRecord(payload.event) ||
    !isString(payload.event.type)
  ) {
    return null;
  }
  return payload as unknown as ConversationEventPayload;
}
