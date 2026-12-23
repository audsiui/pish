import type {
  AssistantPart,
  ConversationRemovedPayload,
  ConversationUpsertPayload,
  NotificationCreatedPayload,
} from './protocol.generated';

export type {
  AssistantActivity,
  AssistantMessage,
  AssistantState,
  AssistantPart,
  AttachmentInfo,
  AttachmentKind,
  AttachmentPreviewKind,
  BackgroundProcessInfo,
  ChatMessage,
  ClarifyChoiceInfo,
  ClarifyReason,
  ClarifyState,
  ConversationDetail,
  ConversationEvent,
  ConversationMeta,
  ConversationRemovedPayload,
  ConversationSettings,
  ConversationUpsertPayload,
  ContextUsageInfo,
  ContextUsageSource,
  CronJobInfo,
  CronRunDetailResult,
  CronRunGetParams,
  CronRunInfo,
  CronRunsListParams,
  CronRunsListResult,
  MemoryEntryDeleteParams,
  MemoryEntryDetail,
  MemoryEntryGetParams,
  MemoryEntryInfo,
  MemoryEntrySaveParams,
  MemoryFileInfo,
  MemorySaveParams,
  MemorySnapshot,
  NoticeTone,
  NotificationCreatedPayload,
  NotificationInfo,
  NotificationMarkReadParams,
  NotificationsListParams,
  NotificationsListResult,
  PendingClarify,
  PendingSteer,
  PresetActivateParams,
  PresetDeleteParams,
  PresetDetail,
  PresetGetParams,
  PresetInfo,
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
  QueueItem,
  ReasoningLevel,
  RuntimeLogsResult,
  RuntimeRestartResult,
  RuntimeStatus,
  RuntimeUpdateCheckResult,
  RuntimeUpdateResult,
  RuntimeUsageSummary,
  SearchHit,
  SendDelivery,
  ServiceStatusInfo,
  SettingsField,
  SettingsFieldKind,
  SettingsGroup,
  SettingsPricingEntry,
  SettingsSnapshot,
  SkillCatalogEntry,
  SkillCatalogResult,
  SkillCreateParams,
  SkillDeleteParams,
  SkillDetail,
  SkillFileContent,
  SkillFileInfo,
  SkillFileParams,
  SkillGetParams,
  SkillInfo,
  SkillSaveParams,
  SkillUsageInfo,
  SubagentDetailResult,
  SubagentGetParams,
  SubagentInfo,
  SubagentLiveInfo,
  SubagentResultInfo,
  SubagentRetryInfo,
  SubagentsListParams,
  SubagentsListResult,
  SystemMessage,
  TodoInfo,
  ToolStatus,
  UpdateStatusInfo,
  UsageBreakdownInfo,
  UsageInfo,
  UsageTotalsInfo,
  UserMessage,
} from './protocol.generated';

export type ReasoningPart = Extract<AssistantPart, { kind: 'reasoning' }>;
export type TextPart = Extract<AssistantPart, { kind: 'text' }>;
export type ToolPart = Extract<AssistantPart, { kind: 'tool' }>;
export type NoticePart = Extract<AssistantPart, { kind: 'notice' }>;
export type ClarifyPart = Extract<AssistantPart, { kind: 'clarify' }>;

/** App-level authentication/view state shared by App and polling hooks. */
export type AppAuthState = 'checking' | 'login' | 'unavailable' | 'ready';
export type AppView = 'chat' | 'cron' | 'settings';

/**
 * Client-side global events emitted by the gateway layer. Payload fields are
 * derived from the generated protocol payloads so they cannot drift.
 */
export type GlobalEvent =
  | { type: 'conversation_upsert'; meta: ConversationUpsertPayload['conversation'] }
  | { type: 'conversation_removed'; id: ConversationRemovedPayload['id'] }
  | {
      type: 'notification_created';
      notification: NotificationCreatedPayload['notification'];
      unreadCount: NotificationCreatedPayload['unreadCount'];
    }
  | { type: 'resync_required'; missed?: number }
  | { type: 'reconnected' };
