import { useEffect, useRef, useState, type UIEvent } from 'react';
import {
  Alert,
  App as AntdApp,
  Button,
  Drawer,
  Flex,
  Input,
  Popconfirm,
  Tag,
  Tooltip,
  Typography,
  theme,
} from 'antd';
import {
  ArrowDownOutlined,
  ArrowLeftOutlined,
  CheckCircleOutlined,
  CloseCircleOutlined,
  CodeOutlined,
  LoadingOutlined,
  ReloadOutlined,
  RightOutlined,
  SendOutlined,
  StopOutlined,
  VerticalAlignBottomOutlined,
  WarningOutlined,
} from '@ant-design/icons';
import { ErrorBoundary } from './ErrorBoundary';
import { UiCardsSkeleton, UiEmptyState } from './UiPrimitives';
import { useNow } from './hooks/useNow';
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
  const selectedProcess = selectedId
    ? (processes.find((item) => item.id === selectedId) ?? null)
    : null;
  const selectionKey = `${conversationId ?? ''}:${selectedProcess?.id ?? ''}`;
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

  usePolling(
    async (signal, attempt) => {
      if (!conversationId || !selectedProcess) return null;
      if (attempt === 1) setLogLoading(true);
      try {
        const result = await backend.getProcessLog(conversationId, selectedProcess.id, 1000);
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
    open && Boolean(conversationId) && Boolean(selectedProcess),
    `${conversationId ?? ''}:${selectedProcess?.id ?? ''}:${logReloadToken}`,
  );

  const handleWrite = async () => {
    if (!conversationId || !selectedProcess || actionBusy) return;
    setActionBusy('write');
    try {
      await backend.writeProcess(conversationId, selectedProcess.id, stdin, true);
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
    if (!conversationId || !selectedProcess || actionBusy) return;
    setActionBusy('close');
    try {
      await backend.closeProcessStdin(conversationId, selectedProcess.id);
      setStdinClosed(true);
      message.success('已关闭进程 stdin');
    } catch (error) {
      message.error(errorText(error));
    } finally {
      setActionBusy(null);
    }
  };

  const handleKill = async () => {
    if (!conversationId || !selectedProcess || actionBusy) return;
    setActionBusy('kill');
    try {
      const result = await backend.killProcess(conversationId, selectedProcess.id);
      setLog((prev) => (prev ? { ...prev, process: result.process } : prev));
      message.success(`已终止${TERMS.backgroundTerminal}`);
      await onRefresh();
    } catch (error) {
      message.error(errorText(error));
    } finally {
      setActionBusy(null);
    }
  };

  const now = useNow(open && runningCount > 0);
  const running = selectedProcess ? isProcessRunning(selectedProcess.status) : false;

  return (
    <Drawer
      open={open}
      onClose={onClose}
      destroyOnHidden
      placement="right"
      size="min(94vw, 680px)"
      closable={{ placement: 'end' }}
      title={
        <Flex align="center" gap={8}>
          <CodeOutlined aria-hidden="true" style={{ color: token.colorPrimary }} />
          <span>{TERMS.backgroundTerminal}</span>
        </Flex>
      }
      extra={
        <Tooltip title={`刷新${TERMS.backgroundTerminal}`}>
          <Button
            size="small"
            icon={<ReloadOutlined />}
            loading={loading}
            aria-label={`刷新${TERMS.backgroundTerminal}`}
            onClick={() => void onRefresh()}
          >
            {UI_TEXT.refresh}
          </Button>
        </Tooltip>
      }
      rootClassName="processes-drawer"
      styles={{
        body: {
          padding: '12px 16px 16px',
          display: 'flex',
          flexDirection: 'column',
          overflow: 'hidden',
        },
      }}
    >
      <ErrorBoundary
        compact
        title="面板内容渲染异常"
        description="可重试或关闭抽屉后继续其他操作。"
        resetKey={open}
        onClose={onClose}
      >
        <Flex vertical gap={10} style={{ flex: 1, minHeight: 0, overflow: 'hidden' }}>
          <Flex wrap gap={6} style={{ flex: 'none' }}>
            <Tag color="processing" style={{ margin: 0 }}>
              运行中 {runningCount}
            </Tag>
            <Tag style={{ margin: 0 }}>共 {processes.length} 个</Tag>
          </Flex>

          {selectedProcess ? (
            <div className="process-detail-view">
              <div className="process-detail-head">
                <Flex align="center" gap={10} wrap={false} style={{ minWidth: 0 }}>
                  <Button
                    type="text"
                    size="small"
                    icon={<ArrowLeftOutlined />}
                    aria-label="返回进程列表"
                    onClick={() => onSelect(null)}
                  >
                    返回列表
                  </Button>
                  <Typography.Text
                    strong
                    ellipsis={{ tooltip: selectedProcess.command }}
                    className="process-detail-command"
                    title={selectedProcess.command}
                    style={{ flex: 1, minWidth: 0 }}
                  >
                    {selectedProcess.command}
                  </Typography.Text>
                </Flex>
                <Flex wrap gap={6} align="center" style={{ marginTop: 6 }}>
                  <Tag
                    color={processStatusColor(selectedProcess.status, selectedProcess.exitCode)}
                    icon={<ProcessStatusIcon status={selectedProcess.status} />}
                    className="ui-text-meta"
                    style={{ margin: 0 }}
                  >
                    {processStatusLabel(selectedProcess.status)}
                  </Tag>
                  <Typography.Text type="secondary" className="ui-text-meta">
                    {selectedProcess.pid != null ? `PID ${selectedProcess.pid}` : selectedProcess.id}
                    {selectedProcess.exitCode != null ? ` · exit ${selectedProcess.exitCode}` : ''}
                  </Typography.Text>
                  <Typography.Text
                    type="secondary"
                    className="ui-text-meta"
                    style={{ fontVariantNumeric: 'tabular-nums' }}
                  >
                    {running
                      ? formatProcessRunningTime(selectedProcess.startedAt, now)
                      : formatProcessStartedAt(selectedProcess.startedAt)}
                  </Typography.Text>
                </Flex>
              </div>

              <div className="process-log-stage">
                <div className="process-log-body">
                  {logError && (
                    <Alert
                      type="error"
                      showIcon
                      title={log ? '日志刷新失败' : '日志加载失败'}
                      description={logError}
                      style={{ marginBottom: 8, flex: 'none' }}
                    />
                  )}
                  <pre
                    ref={logRef}
                    className={`process-log-output${!followLog && !logLoading && log !== null ? ' is-unfollowed' : ''}`}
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
              </div>

              <div className="process-detail-actions">
                <Flex align="center" justify="space-between" gap={8} wrap>
                  <Flex align="center" gap={6}>
                    <Button
                      size="small"
                      icon={<ReloadOutlined />}
                      loading={logLoading}
                      aria-label="刷新日志"
                      onClick={retryLog}
                    >
                      刷新日志
                    </Button>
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
                  {log?.truncated && (
                    <Typography.Text type="secondary" className="ui-text-meta">
                      仅显示末尾部分
                    </Typography.Text>
                  )}
                </Flex>

                {running && (
                  <Flex vertical gap={6} style={{ marginTop: 8 }}>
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
                        style={{ fontFamily: 'var(--font-mono)', fontSize: 12 }}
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
              </div>
            </div>
          ) : (
            <div className="process-list-scroll">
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
                      size="small"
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
                      style={{ marginBottom: 8 }}
                    />
                  )}
                  {processes.map((item) => {
                    const itemRunning = isProcessRunning(item.status);
                    return (
                      <button
                        key={item.id}
                        type="button"
                        className="process-roster-card"
                        onClick={() => onSelect(item.id)}
                      >
                        <span className="process-roster-topline">
                          <span className="process-roster-status-icon">
                            <ProcessStatusIcon status={item.status} />
                          </span>
                          <span className="process-roster-command" title={item.command}>
                            {item.command}
                          </span>
                          <RightOutlined className="process-roster-chevron" aria-hidden="true" />
                        </span>
                        <span className="process-roster-meta-line">
                          <Tag
                            color={processStatusColor(item.status, item.exitCode)}
                            className="ui-text-meta"
                            style={{ margin: 0 }}
                          >
                            {processStatusLabel(item.status)}
                          </Tag>
                          {item.pid != null && (
                            <span className="process-roster-meta">PID {item.pid}</span>
                          )}
                          <span className="process-roster-duration">
                            {itemRunning
                              ? formatProcessRunningTime(item.startedAt, now)
                              : formatProcessStartedAt(item.startedAt)}
                          </span>
                        </span>
                      </button>
                    );
                  })}
                </>
              )}
            </div>
          )}
        </Flex>
      </ErrorBoundary>
    </Drawer>
  );
}
