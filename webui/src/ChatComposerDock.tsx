import type { ReactNode } from 'react';
import {
  Alert,
  Avatar,
  Button,
  Card,
  Flex,
  Image,
  Layout,
  Popconfirm,
  Space,
  Spin,
  Tag,
  Typography,
} from 'antd';
import {
  ApartmentOutlined,
  ClockCircleOutlined,
  CloseCircleOutlined,
  CloseOutlined,
  CodeOutlined,
  FileOutlined,
  SendOutlined,
} from '@ant-design/icons';
import { ComposerInput } from './ComposerInput';
import { ContextUsageMeter } from './ContextUsageMeter';
import { useMediaQuery } from './hooks/useMediaQuery';
import { ProcessStrip } from './ProcessStrip';
import { SubagentStrip } from './SubagentStrip';
import type { UploadTask } from './hooks/useComposerAttachments';
import type {
  AttachmentInfo,
  BackgroundProcessInfo,
  ConversationDetail,
  SubagentInfo,
} from './types';

interface ChatComposerDockProps {
  detail: ConversationDetail;
  activeId: string | null;
  subagents: SubagentInfo[];
  processes: BackgroundProcessInfo[];
  activeStagedAttachments: AttachmentInfo[];
  activeUploadTasks: UploadTask[];
  activeUploading: number;
  steerDefault: boolean;
  runningSubagentCount: number;
  runningProcessCount: number;
  touchInput: boolean;
  composerPrefill: { conversationId: string; text: string; seq: number } | null;
  retryingPaused: boolean;
  discarding: boolean;
  stopping?: boolean;
  onStop: () => void;
  onOpenSubagents: () => void;
  onSelectSubagent: (subagent: SubagentInfo) => void;
  onOpenProcesses: () => void;
  onSelectProcess: (process: BackgroundProcessInfo) => void;
  onRecoveryRetry: () => void;
  onStartDiscardUnknown: () => void;
  onRemoveSteer: (itemId: string) => void;
  onClearQueue: () => void;
  onRemoveQueueItem: (itemId: string) => void;
  onReplaceStagedAttachments: (conversationId: string, attachments: AttachmentInfo[]) => void;
  onCancelUploadTask: (task: UploadTask) => void;
  onRetryUploadTask: (task: UploadTask) => void;
  onPreviewStaged: (attachment: AttachmentInfo) => void;
  onSteerDefaultChange: (steer: boolean) => void;
  onPrefillConsumed: () => void;
  onSend: (
    raw: string,
    clearAfter?: boolean,
    delivery?: 'steer' | 'queue',
  ) => Promise<boolean>;
  onFiles: (files: FileList | File[]) => Promise<void> | void;
  onOpenSettings: () => void;
}

/** Entry animation is CSS-driven (see .composer-dock-item keyframes). */
function DockItem({ children }: { children: ReactNode }) {
  return <div className="composer-dock-item">{children}</div>;
}

export function ChatComposerDock({
  detail,
  activeId,
  subagents,
  processes,
  activeStagedAttachments,
  activeUploadTasks,
  activeUploading,
  steerDefault,
  runningSubagentCount,
  runningProcessCount,
  touchInput,
  composerPrefill,
  retryingPaused,
  discarding,
  stopping = false,
  onStop,
  onOpenSubagents,
  onSelectSubagent,
  onOpenProcesses,
  onSelectProcess,
  onRecoveryRetry,
  onStartDiscardUnknown,
  onRemoveSteer,
  onClearQueue,
  onRemoveQueueItem,
  onReplaceStagedAttachments,
  onCancelUploadTask,
  onRetryUploadTask,
  onPreviewStaged,
  onSteerDefaultChange,
  onPrefillConsumed,
  onSend,
  onFiles,
  onOpenSettings,
}: ChatComposerDockProps) {
  // On phones the two full-width strip cards each took a row above the
  // composer. Collapse them into one compact activity pill row that opens the
  // same drawers, reclaiming ~60px of vertical space (more while typing).
  const compactActivity = useMediaQuery('(max-width: 640px)');
  const hasRunningActivity = runningSubagentCount > 0 || runningProcessCount > 0;
  const showCompactActivity = compactActivity && hasRunningActivity;
  const steers = detail.steers ?? [];
  const hint = detail.pendingClarify
    ? '请先在上方卡片中回答或跳过'
    : activeUploading > 0
      ? '附件上传中…'
      : detail.paused
        ? '上一回合被中断 · 请在横幅中重试上一轮或丢弃未知回合'
        : detail.running
          ? steerDefault
            ? '回合运行中 · Enter 插话 · Ctrl/Cmd+Enter 排队'
            : '回合运行中 · Enter 排队 · Ctrl/Cmd+Enter 插话'
          : touchInput
            ? '点回形针添加图片/文件，支持粘贴'
            : 'Enter 发送 · Shift+Enter 换行 · Ctrl+/ 聚焦输入框 · 支持拖拽/粘贴图片和文件';
  const hintCritical = Boolean(
    detail.pendingClarify ||
      activeUploading > 0 ||
      detail.paused ||
      (!detail.running && touchInput),
  );
  return (
    <Layout.Footer className="composer-area">
      <div className="composer-dock">
        {showCompactActivity ? (
          <DockItem key={`mobile-activity:${activeId ?? 'none'}`}>
            <div className="mobile-activity-bar" role="group" aria-label="运行中的后台任务">
              {runningSubagentCount > 0 && (
                <button
                  type="button"
                  aria-label={`${runningSubagentCount} 个子代理运行中，点击查看`}
                  onClick={onOpenSubagents}
                >
                  <ApartmentOutlined aria-hidden="true" />
                  <span>子代理 {runningSubagentCount} 运行中</span>
                </button>
              )}
              {runningProcessCount > 0 && (
                <button
                  type="button"
                  aria-label={`${runningProcessCount} 个后台终端运行中，点击查看`}
                  onClick={onOpenProcesses}
                >
                  <CodeOutlined aria-hidden="true" />
                  <span>终端 {runningProcessCount} 运行中</span>
                </button>
              )}
            </div>
          </DockItem>
        ) : (
          <>
            {runningSubagentCount > 0 && (
              <DockItem key={`subagent-strip:${activeId ?? 'none'}`}>
                <SubagentStrip
                  conversationId={activeId}
                  subagents={subagents}
                  onOpenAll={onOpenSubagents}
                  onSelect={onSelectSubagent}
                />
              </DockItem>
            )}
            {runningProcessCount > 0 && (
              <DockItem key={`process-strip:${activeId ?? 'none'}`}>
                <ProcessStrip
                  conversationId={activeId}
                  processes={processes}
                  onOpenAll={onOpenProcesses}
                  onSelect={onSelectProcess}
                />
              </DockItem>
            )}
          </>
        )}
        {detail.paused && (
          <DockItem key="paused-banner">
            <Alert
              className="paused-banner"
              type="warning"
              showIcon
              title="上一回合被中断"
              description="上一回合因程序重启或中断没有正常结束，结果可能不完整。可直接重试上一轮（若有排队消息或待生效插话，请先在“排队中”卡片点“清空”并逐条取消“待生效插话”），或丢弃未知回合后继续。"
              action={
                <Space size={6} wrap>
                  <Button
                    size="small"
                    type="primary"
                    loading={retryingPaused}
                    disabled={discarding}
                    onClick={onRecoveryRetry}
                  >
                    重试上一轮
                  </Button>
                  <Button
                    size="small"
                    danger
                    loading={discarding}
                    disabled={retryingPaused}
                    onClick={onStartDiscardUnknown}
                  >
                    丢弃未知回合
                  </Button>
                </Space>
              }
            />
          </DockItem>
        )}
        {steers.length > 0 && (
          <DockItem key="steer-strip">
            <Card
              size="small"
              className="queue-strip steer-strip"
              title={
                <Space size={6}>
                  <SendOutlined />
                  <span>待生效插话（{steers.length}）</span>
                </Space>
              }
              styles={{ body: { padding: '6px 12px' } }}
            >
              <Flex vertical gap={4} className="queue-list">
                {steers.map((item, index) => (
                  <Flex align="center" gap={8} className="queue-item" key={item.id}>
                    <Avatar
                      size={20}
                      shape="square"
                      className="ui-text-meta"
                      style={{ flex: 'none' }}
                    >
                      {index + 1}
                    </Avatar>
                    {item.kind !== 'user' ? (
                      <Tag color="blue" style={{ margin: 0, flex: 'none' }}>
                        后台通知
                      </Tag>
                    ) : null}
                    <Typography.Text
                      ellipsis
                      className="queue-text"
                      title={item.text}
                      style={{ flex: 1, minWidth: 0, fontSize: 12.5 }}
                    >
                      {item.text}
                    </Typography.Text>
                    <Button
                      type="text"
                      size="small"
                      icon={<CloseOutlined />}
                      aria-label={`取消第 ${index + 1} 条插话：${item.text.slice(0, 24)}`}
                      title="取消这条插话"
                      onClick={() => onRemoveSteer(item.id)}
                    />
                  </Flex>
                ))}
              </Flex>
            </Card>
          </DockItem>
        )}
        {detail.queue.length > 0 && (
          <DockItem key="queue-strip">
            <Card
              size="small"
              className="queue-strip"
              title={
                <Space size={6}>
                  <ClockCircleOutlined />
                  <span>排队中（{detail.queue.length}）</span>
                </Space>
              }
              extra={
                <Popconfirm
                  title="清空排队消息？"
                  description="队列中的消息会被全部移除。"
                  okText="清空"
                  cancelText="取消"
                  okButtonProps={{ danger: true }}
                  onConfirm={onClearQueue}
                >
                  <Button type="link" size="small">
                    清空
                  </Button>
                </Popconfirm>
              }
              styles={{ body: { padding: '6px 12px' } }}
            >
              <Flex vertical gap={4} className="queue-list">
                {detail.queue.map((item, index) => (
                  <Flex align="center" gap={8} className="queue-item" key={item.id}>
                    <Avatar
                      size={20}
                      shape="square"
                      className="ui-text-meta"
                      style={{ flex: 'none' }}
                    >
                      {index + 1}
                    </Avatar>
                    <Typography.Text
                      ellipsis
                      className="queue-text"
                      title={item.text}
                      style={{ flex: 1, minWidth: 0, fontSize: 12.5 }}
                    >
                      {item.text}
                    </Typography.Text>
                    <Button
                      type="text"
                      size="small"
                      icon={<CloseOutlined />}
                      aria-label={`取消第 ${index + 1} 条排队：${item.text.slice(0, 24)}`}
                      title="取消这条排队消息"
                      onClick={() => onRemoveQueueItem(item.id)}
                    />
                  </Flex>
                ))}
              </Flex>
            </Card>
          </DockItem>
        )}
        {(activeStagedAttachments.length > 0 || activeUploadTasks.length > 0) && (
          <DockItem key="composer-attachments">
            <Flex wrap="wrap" gap={6} align="center" className="composer-attachments">
              {activeStagedAttachments.map((attachment) => (
                <Tag
                  key={attachment.id}
                  closable
                  icon={attachment.kind === 'image' ? undefined : <FileOutlined />}
                  onClose={() => {
                    if (!activeId) return;
                    onReplaceStagedAttachments(
                      activeId,
                      activeStagedAttachments.filter((item) => item.id !== attachment.id),
                    );
                  }}
                  style={{
                    display: 'inline-flex',
                    alignItems: 'center',
                    gap: 6,
                    margin: 0,
                    maxWidth: 260,
                    paddingBlock: 4,
                  }}
                >
                  {attachment.kind === 'image' ? (
                    <button
                      type="button"
                      className="staged-image-trigger"
                      aria-label={`预览图片：${attachment.name}`}
                      onClick={(event) => {
                        event.stopPropagation();
                        onPreviewStaged(attachment);
                      }}
                    >
                      <Image
                        src={attachment.url}
                        alt={attachment.name}
                        width={22}
                        height={22}
                        preview={false}
                        style={{ objectFit: 'cover', borderRadius: 4 }}
                      />
                    </button>
                  ) : null}
                  <Typography.Text
                    ellipsis
                    className="ui-text-meta"
                    style={{ maxWidth: 170 }}
                  >
                    {attachment.name}
                  </Typography.Text>
                </Tag>
              ))}
              {activeUploadTasks.map((task) => (
                <Tag
                  key={task.id}
                  closable
                  color={task.status === 'error' ? 'error' : undefined}
                  icon={
                    task.status === 'uploading' ? (
                      <Spin size="small" />
                    ) : (
                      <CloseCircleOutlined />
                    )
                  }
                  onClose={() => onCancelUploadTask(task)}
                  title={task.error ?? task.name}
                  style={{
                    display: 'inline-flex',
                    alignItems: 'center',
                    gap: 6,
                    margin: 0,
                    maxWidth: 320,
                    paddingBlock: 4,
                  }}
                >
                  <Typography.Text ellipsis className="ui-text-meta" style={{ maxWidth: 170 }}>
                    {task.name}
                  </Typography.Text>
                  {task.status === 'uploading' ? (
                    <Typography.Text type="secondary" className="ui-text-meta">
                      {task.progress}%
                    </Typography.Text>
                  ) : (
                    <>
                      <Typography.Text type="danger" className="ui-text-meta">
                        失败
                      </Typography.Text>
                      <Button
                        type="link"
                        size="small"
                        className="ui-text-meta"
                        style={{ padding: 0, height: 'auto' }}
                        onClick={() => onRetryUploadTask(task)}
                      >
                        重试
                      </Button>
                    </>
                  )}
                </Tag>
              ))}
              <Typography.Text
                type="secondary"
                className="ui-text-meta"
                style={{ flexBasis: '100%' }}
              >
                附件不随草稿保存，刷新页面后需重新添加
              </Typography.Text>
            </Flex>
          </DockItem>
        )}
      </div>
      <div className="composer-inner">
        <ComposerInput
          key={activeId ?? 'composer'}
          conversationId={activeId ?? ''}
          pendingClarify={Boolean(detail.pendingClarify)}
          running={detail.running}
          touchInput={touchInput}
          hasStagedAttachments={activeStagedAttachments.length > 0}
          uploading={activeUploading}
          steerDefault={steerDefault}
          prefill={
            composerPrefill && composerPrefill.conversationId === activeId
              ? { text: composerPrefill.text, seq: composerPrefill.seq }
              : null
          }
          onPrefillConsumed={onPrefillConsumed}
          onSteerDefaultChange={onSteerDefaultChange}
          onSend={onSend}
          onStop={onStop}
          stopping={stopping}
          onFiles={onFiles}
        />
        <Flex align="center" gap={10} wrap className="composer-meta">
          <Typography.Text
            type="secondary"
            className={`composer-hint${hintCritical ? ' is-critical' : ''}`}
          >
            {hint}
          </Typography.Text>
          <ContextUsageMeter usage={detail.contextUsage} onClick={onOpenSettings} />
        </Flex>
      </div>
    </Layout.Footer>
  );
}
