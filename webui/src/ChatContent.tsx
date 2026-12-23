import { Suspense, lazy } from 'react';
import { Alert, Button, Flex } from 'antd';
import { CloseCircleOutlined, ReloadOutlined } from '@ant-design/icons';
import type { BubbleListProps } from '@ant-design/x';
import { ChatBubbles } from './ChatBubbles';
import { EmptyState, NoConversation } from './EmptyState';
import { ErrorBoundary } from './ErrorBoundary';
import { TodoPanel } from './TodoPanel';
import { UiChatSkeleton, UiEmptyState, UiLoadingState } from './UiPrimitives';
import type { GatewayBackend } from './gatewayBackend';
import type { SettingsSection } from './SettingsPage';
import type {
  AppView,
  ConversationDetail,
  PendingClarify,
  SubagentDetailResult,
} from './types';

const CronView = lazy(() =>
  import('./CronView').then((module) => ({ default: module.CronView })),
);
const SettingsPage = lazy(() =>
  import('./SettingsPage').then((module) => ({ default: module.SettingsPage })),
);
const SubagentView = lazy(() =>
  import('./SubagentView').then((module) => ({ default: module.SubagentView })),
);

interface ChatContentProps {
  view: AppView;
  viewPaneKey: string;
  backend: GatewayBackend;
  settingsSection: SettingsSection;
  onSettingsSectionChange: (section: SettingsSection) => void;
  pendingCronRunId: string | null;
  onCronRunConsumed: () => void;
  onRefreshNotifications: () => void;
  onOpenChatView: () => void;
  onCronError: (message: string) => void;
  viewingSubagent: boolean;
  activeId: string | null;
  selectedSubagentId: string | null;
  subagentDetail: SubagentDetailResult | null;
  subagentLoading: boolean;
  subagentError: string | null;
  subagentHistoryLoading: boolean;
  onSubagentBack: () => void;
  onOpenSubagents: () => void;
  onSubagentRetry: () => void;
  onLoadOlderSubagent: () => void;
  booted: boolean;
  activeDetailError: string | null;
  detail: ConversationDetail | null;
  onRetryDetail: () => void;
  onNewConversation: () => void;
  onSendPrompt: (prompt: string) => void;
  bubbleRole: NonNullable<BubbleListProps['role']>;
  onClarifyAnswer: (clarifyId: string, values: string[]) => Promise<void>;
  canMutateMessages: boolean;
  onRewind: (userOffset: number) => void;
  onRetry: () => void;
  hasMore: boolean;
  loadingHistory: boolean;
  onLoadOlder: () => void;
  pendingClarify: PendingClarify | null;
  onScrollToClarify: (clarifyId: string) => void;
}

export function ChatContent({
  view,
  viewPaneKey,
  backend,
  settingsSection,
  onSettingsSectionChange,
  pendingCronRunId,
  onCronRunConsumed,
  onRefreshNotifications,
  onOpenChatView,
  onCronError,
  viewingSubagent,
  activeId,
  selectedSubagentId,
  subagentDetail,
  subagentLoading,
  subagentError,
  subagentHistoryLoading,
  onSubagentBack,
  onOpenSubagents,
  onSubagentRetry,
  onLoadOlderSubagent,
  booted,
  activeDetailError,
  detail,
  onRetryDetail,
  onNewConversation,
  onSendPrompt,
  bubbleRole,
  onClarifyAnswer,
  canMutateMessages,
  onRewind,
  onRetry,
  hasMore,
  loadingHistory,
  onLoadOlder,
  pendingClarify,
  onScrollToClarify,
}: ChatContentProps) {
  return (
    <div
      key={viewPaneKey}
      className={`pish-view-pane ${
        view === 'settings'
          ? 'settings-body'
          : view === 'cron'
            ? 'cron-body'
            : 'chat-body'
      }`}
    >
      <Suspense
          fallback={
            <div className="center-state">
              <UiLoadingState title="正在加载…" />
            </div>
          }
        >
          {view === 'settings' ? (
            <SettingsPage
              backend={backend}
              section={settingsSection}
              onSectionChange={onSettingsSectionChange}
            />
          ) : view === 'cron' ? (
            <CronView
              backend={backend}
              openRunId={pendingCronRunId}
              onOpenRunConsumed={onCronRunConsumed}
              onJobRemoved={onRefreshNotifications}
              onRunUnavailable={onRefreshNotifications}
              onOpenChat={onOpenChatView}
              onError={onCronError}
            />
          ) : viewingSubagent ? (
            <ErrorBoundary
              compact
              scope="subagent-view"
              title="子代理视图渲染失败"
              description="可返回父会话或重试。"
              resetKey={`${activeId ?? ''}:${selectedSubagentId ?? ''}`}
            >
              <SubagentView
                detail={subagentDetail}
                loading={subagentLoading}
                error={subagentError}
                onBack={onSubagentBack}
                onOpenList={onOpenSubagents}
                onRetry={onSubagentRetry}
                onLoadOlder={onLoadOlderSubagent}
                loadingOlder={subagentHistoryLoading}
              />
            </ErrorBoundary>
          ) : !detail ? (
            activeId && activeDetailError ? (
              <Flex flex={1} align="center" justify="center" className="empty-wrap">
                <UiEmptyState
                  tone="danger"
                  icon={<CloseCircleOutlined />}
                  title="会话加载失败"
                  description={activeDetailError}
                  actions={
                    <>
                      <Button
                        type="primary"
                        icon={<ReloadOutlined />}
                        onClick={onRetryDetail}
                      >
                        重新加载
                      </Button>
                      <Button onClick={onNewConversation}>新建会话</Button>
                    </>
                  }
                />
              </Flex>
            ) : activeId || !booted ? (
              <UiChatSkeleton />
            ) : (
              <Flex flex={1} align="center" justify="center" className="empty-wrap">
                <NoConversation onNew={onNewConversation} />
              </Flex>
            )
          ) : detail.messages.length === 0 ? (
            <Flex flex={1} align="center" justify="center" className="empty-wrap">
              <EmptyState onPrompt={onSendPrompt} />
            </Flex>
          ) : (
            <Flex vertical flex={1} className="chat-inner">
              {pendingClarify && (
                <Alert
                  className="clarify-jump-banner"
                  type="info"
                  showIcon
                  title="有待回答的问题"
                  description={pendingClarify.question}
                  action={
                    <Button
                      size="small"
                      type="primary"
                      onClick={() => onScrollToClarify(pendingClarify.clarifyId)}
                    >
                      前往回答
                    </Button>
                  }
                />
              )}
              <TodoPanel key={detail.meta.id} todos={detail.todos} running={detail.running} />
              <ErrorBoundary
                compact
                scope="chat"
                title="聊天内容渲染失败"
                description="消息渲染遇到异常，可重试或切换会话。"
                resetKey={detail.meta.id}
              >
                <ChatBubbles
                  conversationId={detail.meta.id}
                  messages={detail.messages}
                  bubbleRole={bubbleRole}
                  onClarifyAnswer={onClarifyAnswer}
                  canMutate={canMutateMessages}
                  onRewind={onRewind}
                  onRetry={onRetry}
                  hasMore={hasMore}
                  loadingHistory={loadingHistory}
                  onLoadOlder={onLoadOlder}
                />
              </ErrorBoundary>
            </Flex>
          )}
      </Suspense>
    </div>
  );
}
