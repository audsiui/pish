import { useEffect, useRef, useState, type UIEvent } from 'react';
import {
  Alert,
  App as AntdApp,
  Avatar,
  Badge,
  Button,
  Drawer,
  Flex,
  Input,
  List,
  Popconfirm,
  Spin,
  Tag,
  Tooltip,
  Typography,
  theme,
} from 'antd';
import {
  ArrowDownOutlined,
  CheckCircleOutlined,
  CloseCircleOutlined,
  CodeOutlined,
  LoadingOutlined,
  ReloadOutlined,
  SendOutlined,
  StopOutlined,
  VerticalAlignBottomOutlined,
  WarningOutlined,
} from '@ant-design/icons';
import { UiCardsSkeleton, UiEmptyState } from './UiPrimitives';
import { pollingRetryDelay, usePolling } from './usePolling';
import { describeError as errorText, isNotFoundError } from './utils/errors';
import { GatewayBackend } from './gatewayBackend';
import { TERMS, UI_TEXT } from './messages';
import {
  formatProcessRunningTime,
  formatProcessStartedAt,
  isProcessRunning,
  processStatusColor,
  processStatusLabel,
} from './processFormat';
import type { BackgroundProcessInfo, ProcessLogResult } from './types';

interface ProcessesDrawerProps {
  open: boolean;
  onClose: () => void;
  conversationId: string | null;
  processes: BackgroundProcessInfo[];
  runningCount: number;
  loading?: boolean;
  error?: string | null;
  selectedId: string | null;
  onSelect: (id: string | null) => void;
  onRefresh: () => void | Promise<void>;
  onError?: (message: string) => void;
  backend: GatewayBackend;
}

function sameProcessLog(prev: ProcessLogResult | null, next: ProcessLogResult): boolean {
  return (
    prev !== null &&
    prev.output === next.output &&
    prev.truncated === next.truncated &&
    prev.process.id === next.process.id &&
    prev.process.status === next.process.status &&
    prev.process.exitCode === next.process.exitCode &&
    prev.process.pid === next.process.pid
  );
}

function ProcessStatusIcon({ status }: { status: string }) {
  const { token } = theme.useToken();
  if (status === 'running') {
    return <LoadingOutlined spin aria-hidden="true" style={{ color: token.colorPrimary }} />;
  }
  if (status === 'exited') {
    return <CheckCircleOutlined aria-hidden="true" style={{ color: token.colorSuccess }} />;
  }
  if (status === 'killed') {
    return <WarningOutlined aria-hidden="true" style={{ color: token.colorWarning }} />;
  }
  return <CloseCircleOutlined aria-hidden="true" style={{ color: token.colorError }} />;
}

export function ProcessesDrawer({
  open,
  onClose,
  conversationId,
  processes,
  runningCount,
  loading = false,
  error = null,
  selectedId,
  onSelect,
  onRefresh,
  backend,
}: ProcessesDrawerProps) {
  const { token } = theme.useToken();
  const { message } = AntdApp.useApp();
  const [log, setLog] = useState<ProcessLogResult | null>(null);
  const [logLoading, setLogLoading] = useState(false);
  const [logError, setLogError] = useState<string | null>(null);
  const [logReloadToken, setLogReloadToken] = useState(0);
  const [followLog, setFollowLog] = useState(true);
  const [stdin, setStdin] = useState('');
  const [stdinClosed, setStdinClosed] = useState(false);
  const [actionBusy, setActionBusy] = useState<'write' | 'close' | 'kill' | null>(null);
  const logRef = useRef<HTMLPreElement | null>(null);
  const selectionKey = `${conversationId ?? ''}:${selectedId ?? ''}`;
  const [selectionResetKey, setSelectionResetKey] = useState(selectionKey);
  if (selectionResetKey !== selectionKey) {
    setSelectionResetKey(selectionKey);
    setStdin('');
    setStdinClosed(false);
    setLog(null);
    setLogLoading(false);
    setLogError(null);
    setFollowLog(true);
  }

  useEffect(() => {
    if (!open) return;
    if (selectedId && processes.some((item) => item.id === selectedId)) return;
    const next = processes.find((item) => isProcessRunning(item.status)) ?? processes[0] ?? null;
    if ((next?.id ?? null) !== selectedId) onSelect(next?.id ?? null);
  }, [open, conversationId, processes, selectedId, onSelect]);

  useEffect(() => {
    if (!followLog) return;
    const node = logRef.current;
    if (node) node.scrollTop = node.scrollHeight;
  }, [log?.output, followLog]);

  const scrollLogToBottom = () => {
    const node = logRef.current;
    if (node) node.scrollTop = node.scrollHeight;
  };

  const resumeLogFollow = () => {
    setFollowLog(true);
    scrollLogToBottom();
  };

  const handleToggleFollow = () => {
    if (followLog) {
      setFollowLog(false);
      return;
    }
    resumeLogFollow();
  };

  const handleLogScroll = (event: UIEvent<HTMLPreElement>) => {
    const node = event.currentTarget;
    const atBottom =
      node.scrollHeight - node.scrollTop - node.clientHeight <= 24;
    setFollowLog(atBottom);
  };

  const retryLog = () => {
    setLogError(null);
    setLogLoading(true);
    setLogReloadToken((value) => value + 1);
  };

  const selectProcess = (id: string) => {
    if (id === selectedId) {
      retryLog();
      return;
    }
    onSelect(id);
  };

  usePolling(
    async (signal, attempt) => {
      if (!conversationId || !selectedId) return null;
      if (attempt === 1) setLogLoading(true);
      try {
        const result = await backend.getProcessLog(conversationId, selectedId, 1000);
        if (signal.aborted) return null;
        setLog((prev) => (sameProcessLog(prev, result) ? prev : result));
        setLogError(null);
        setLogLoading(false);
        return isProcessRunning(result.process.status) ? 900 : null;
      } catch (err) {
        if (signal.aborted) return null;
        setLogLoading(false);
        setLogError(errorText(err));
        if (isNotFoundError(err)) return null;
        return pollingRetryDelay(attempt);
      }
    },
    open && Boolean(conversationId) && Boolean(selectedId),
    `${conversationId ?? ''}:${selectedId ?? ''}:${logReloadToken}`,
  );

  const handleWrite = async () => {
    if (!conversationId || !selectedId || actionBusy) return;
    setActionBusy('write');
    try {
      await backend.writeProcess(conversationId, selectedId, stdin, true);
      setStdin('');
      message.success('已发送到进程 stdin');
      await onRefresh();
    } catch (error) {
      message.error(errorText(error));
    } finally {
      setActionBusy(null);
    }
  };

  const handleCloseStdin = async () => {
    if (!conversationId || !selectedId || actionBusy) return;
    setActionBusy('close');
    try {
      await backend.closeProcessStdin(conversationId, selectedId);
      setStdinClosed(true);
      message.success('已关闭进程 stdin');
    } catch (error) {
      message.error(errorText(error));
    } finally {
      setActionBusy(null);
    }
  };

  const handleKill = async () => {
    if (!conversationId || !selectedId || actionBusy) return;
    setActionBusy('kill');
    try {
      const result = await backend.killProcess(conversationId, selectedId);
      setLog((prev) => (prev ? { ...prev, process: result.process } : prev));
      message.success(`已终止${TERMS.backgroundTerminal}`);
      await onRefresh();
    } catch (error) {
      message.error(errorText(error));
    } finally {
      setActionBusy(null);
    }
  };

  return (
    <Drawer
      open={open}
      onClose={onClose}
      destroyOnHidden
      placement="right"
      size="min(94vw, 640px)"
      title={
        <Flex align="center" gap={8}>
          <CodeOutlined aria-hidden="true" style={{ color: token.colorPrimary }} />
          <span>{TERMS.backgroundTerminal}</span>
          {processes.length > 0 && (
            <Badge
              count={runningCount > 0 ? runningCount : processes.length}
              showZero
              color={runningCount > 0 ? token.colorPrimary : token.colorTextTertiary}
              size="small"
            />
          )}
        </Flex>
      }
      extra={
        <Tooltip title={`刷新${TERMS.backgroundTerminal}`}>
          <Button
            size="small"
            icon={<ReloadOutlined />}
            loading={loading}
            onClick={() => void onRefresh()}
          >
            {UI_TEXT.refresh}
          </Button>
        </Tooltip>
      }
      rootClassName="processes-drawer"
      styles={{ body: { padding: '8px 14px 24px' } }}
    >
      <Flex vertical gap={10}>
        <Flex wrap gap={6}>
          <Tag color="processing" style={{ margin: 0 }}>
            运行中 {runningCount}
          </Tag>
          <Tag style={{ margin: 0 }}>共 {processes.length} 个</Tag>
        </Flex>
        {loading && processes.length === 0 ? (
          <UiCardsSkeleton cards={3} rows={2} />
        ) : error && processes.length === 0 ? (
          <UiEmptyState
            compact
            tone="danger"
            icon={<CloseCircleOutlined />}
            title="加载后台终端失败"
            description={error}
            actions={
              <Button
                icon={<ReloadOutlined />}
                loading={loading}
                onClick={() => void onRefresh()}
              >
                {UI_TEXT.retry}
              </Button>
            }
          />
        ) : processes.length === 0 ? (
          <UiEmptyState
            compact
            icon={<CodeOutlined />}
            title={`暂无${TERMS.backgroundTerminal}`}
            description={
              <>
                当 AI 使用 <Typography.Text code>terminal background=true</Typography.Text>{' '}
                启动后台命令后，可在这里查看输出、状态并管理。
              </>
            }
          />
        ) : (
          <>
          {error && (
            <Alert
              type="error"
              showIcon
              title="刷新后台终端失败"
              description={error}
              action={
                <Button
                  size="small"
                  loading={loading}
                  onClick={() => void onRefresh()}
                >
                  {UI_TEXT.retry}
                </Button>
              }
            />
          )}
          <List
            dataSource={processes}
            split={false}
            rowKey={(item) => item.id}
            style={{ marginTop: 2 }}
            renderItem={(item) => {
              const selected = item.id === selectedId;
              const running = isProcessRunning(item.status);
              return (
                <List.Item
                  key={item.id}
                  className={`process-roster-item${selected ? ' is-active' : ''}`}
                  onClick={() => selectProcess(item.id)}
                  style={{
                    cursor: 'pointer',
                    display: 'block',
                    padding: '11px 12px',
                    marginBottom: 8,
                    borderRadius: 14,
                    border: `1px solid ${selected ? token.colorPrimary : token.colorBorderSecondary}`,
                    background: selected ? token.colorPrimaryBg : token.colorBgContainer,
                  }}
                >
                  <Flex vertical gap={8} style={{ minWidth: 0 }}>
                    <Flex align="flex-start" gap={9} style={{ minWidth: 0 }}>
                      <Avatar
                        shape="square"
                        size={32}
                        icon={<CodeOutlined />}
                        style={{
                          flex: 'none',
                          background: running ? token.colorPrimaryBg : token.colorFillTertiary,
                          color: running ? token.colorPrimary : token.colorTextSecondary,
                          borderRadius: token.borderRadius,
                        }}
                      />
                      <Flex vertical gap={4} style={{ flex: 1, minWidth: 0 }}>
                        <button
                          type="button"
                          className="card-title-action card-title-action-mono"
                          onClick={(event) => {
                            event.stopPropagation();
                            selectProcess(item.id);
                          }}
                          aria-current={selected ? 'true' : undefined}
                          title={item.command}
                        >
                          {item.command}
                        </button>
                        <Flex wrap gap={6} align="center">
                          <Tag
                            color={processStatusColor(item.status, item.exitCode)}
                            icon={<ProcessStatusIcon status={item.status} />}
                            className="ui-text-meta"
                            style={{ margin: 0 }}
                          >
                            {processStatusLabel(item.status)}
                          </Tag>
                          <Typography.Text type="secondary" className="ui-text-meta">
                            {item.id}
                            {item.pid != null ? ` · PID ${item.pid}` : ''}
                            {item.exitCode != null ? ` · exit ${item.exitCode}` : ''}
                          </Typography.Text>
                        </Flex>
                      </Flex>
                      <Typography.Text
                        type="secondary"
                        className="ui-text-meta"
                        style={{ flex: 'none' }}
                      >
                        {running
                          ? formatProcessRunningTime(item.startedAt)
                          : formatProcessStartedAt(item.startedAt)}
                      </Typography.Text>
                    </Flex>

                    {selected && (
                      <Flex
                        vertical
                        gap={8}
                        onClick={(event) => event.stopPropagation()}
                        style={{ minWidth: 0 }}
                      >
                        <Flex align="center" justify="space-between" gap={8}>
                          <Typography.Text type="secondary" className="ui-text-meta">
                            {log?.truncated ? '输出日志（仅显示末尾部分）' : '输出日志'}
                          </Typography.Text>
                          <Flex align="center" gap={6}>
                            {logLoading && <Spin size="small" />}
                            <Button
                              size="small"
                              type="text"
                              className={`process-follow-btn${followLog ? ' is-following' : ''}`}
                              icon={<VerticalAlignBottomOutlined />}
                              aria-pressed={followLog}
                              onClick={handleToggleFollow}
                            >
                              {followLog ? '跟随最新' : '已暂停跟随'}
                            </Button>
                          </Flex>
                        </Flex>
                        {logError && (
                          <Alert
                            type="error"
                            showIcon
                            title={log ? '日志刷新失败' : '日志加载失败'}
                            description={logError}
                            action={
                              <Button
                                size="small"
                                icon={<ReloadOutlined />}
                                loading={logLoading}
                                onClick={retryLog}
                              >
                                {UI_TEXT.retry}
                              </Button>
                            }
                          />
                        )}
                        {(log !== null || logLoading || !logError) && (
                          <div className="process-log-body">
                            <pre
                              ref={logRef}
                              className="process-log-output"
                              tabIndex={0}
                              aria-label="进程输出日志"
                              onScroll={handleLogScroll}
                            >
                              {log?.output || (logLoading ? '正在读取输出…' : '暂无输出')}
                            </pre>
                            {!followLog && !logLoading && log !== null && (
                              <button
                                type="button"
                                key="log-jump-bottom"
                                className="process-log-jump"
                                onClick={resumeLogFollow}
                                aria-label="回到最新输出"
                              >
                                <ArrowDownOutlined />
                                <span>回到底部</span>
                              </button>
                            )}
                          </div>
                        )}
                        {running && (
                          <Flex vertical gap={6}>
                            {stdinClosed ? (
                              <Typography.Text type="secondary" className="ui-text-meta">
                                stdin 已关闭，进程仍会继续运行
                              </Typography.Text>
                            ) : (
                              <Input.TextArea
                                value={stdin}
                                aria-label="发送到进程标准输入"
                                onChange={(event) => setStdin(event.target.value)}
                                autoSize={{ minRows: 1, maxRows: 3 }}
                                maxLength={16384}
                                placeholder="发送到进程 stdin（Enter 发送，Shift+Enter 换行）"
                                onPressEnter={(event) => {
                                  if (!event.shiftKey) {
                                    event.preventDefault();
                                    void handleWrite();
                                  }
                                }}
                                style={{
                                  fontFamily: 'var(--font-mono)',
                                  fontSize: 12.5,
                                }}
                              />
                            )}
                            <Flex wrap gap={6} align="center">
                              {!stdinClosed && (
                                <Button
                                  size="small"
                                  type="primary"
                                  icon={<SendOutlined />}
                                  loading={actionBusy === 'write'}
                                  onClick={() => void handleWrite()}
                                >
                                  发送
                                </Button>
                              )}
                              {!stdinClosed && (
                                <Popconfirm
                                  title="关闭 stdin？"
                                  description="进程会继续运行，但之后不能再发送输入。"
                                  okText="关闭"
                                  cancelText="取消"
                                  onConfirm={() => void handleCloseStdin()}
                                >
                                  <Button size="small" loading={actionBusy === 'close'}>
                                    关闭 stdin
                                  </Button>
                                </Popconfirm>
                              )}
                              <span style={{ flex: 1 }} />
                              <Popconfirm
                                title={`终止该${TERMS.backgroundTerminal}？`}
                                description="将立即结束该进程树。"
                                okText="终止"
                                cancelText="取消"
                                okButtonProps={{ danger: true }}
                                onConfirm={() => void handleKill()}
                              >
                                <Button
                                  size="small"
                                  danger
                                  icon={<StopOutlined />}
                                  loading={actionBusy === 'kill'}
                                >
                                  终止进程
                                </Button>
                              </Popconfirm>
                            </Flex>
                          </Flex>
                        )}
                      </Flex>
                    )}
                  </Flex>
                </List.Item>
              );
            }}
          />
          </>
        )}
      </Flex>
    </Drawer>
  );
}
