import type {
  AssistantMessage,
  AssistantPart,
  ConversationMeta,
  NotificationInfo,
} from './protocol.generated';

export type {
  AssistantMessage,
  AssistantPart,
  AttachmentInfo,
  AttachmentKind,
  BackgroundProcessInfo,
  ChatMessage,
  ClarifyReason,
  ClarifyState,
  ConversationDetail,
  ConversationEvent,
  ConversationMeta,
  ConversationSettings,
  CronJobInfo,
  CronRunDetailResult,
  CronRunGetParams,
  CronRunInfo,
  CronRunsListParams,
  CronRunsListResult,
  NoticeTone,
  NotificationCreatedPayload,
  NotificationInfo,
  NotificationMarkReadParams,
  NotificationsListParams,
  NotificationsListResult,
  PendingClarify,
  ProcessActionParams,
  ProcessEntryResult,
  ProcessLogParams,
  ProcessLogResult,
  ProcessWriteParams,
  ProcessesListParams,
  ProcessesListResult,
  QueueItem,
  ReasoningLevel,
  SearchHit,
  SkillInfo,
  SubagentDetailResult,
  SubagentGetParams,
  SubagentInfo,
  SubagentLiveInfo,
  SubagentResultInfo,
  SubagentRetryInfo,
  SubagentsListParams,
  SubagentsListResult,
  SystemMessage,
  ToolStatus,
  UsageInfo,
  UserMessage,
} from './protocol.generated';

export type ReasoningPart = Extract<AssistantPart, { kind: 'reasoning' }>;
export type TextPart = Extract<AssistantPart, { kind: 'text' }>;
export type ToolPart = Extract<AssistantPart, { kind: 'tool' }>;
export type NoticePart = Extract<AssistantPart, { kind: 'notice' }>;
export type ClarifyPart = Extract<AssistantPart, { kind: 'clarify' }>;
export type AssistantState = AssistantMessage['state'];

export type GlobalEvent =
  | { type: 'conversation_upsert'; meta: ConversationMeta }
  | { type: 'conversation_removed'; id: string }
  | { type: 'notification_created'; notification: NotificationInfo; unreadCount: number };
