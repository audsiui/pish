import { useEffect, useRef, useState } from 'react';
import {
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
  CheckCircleOutlined,
  CloseCircleOutlined,
  CodeOutlined,
  LoadingOutlined,
  ReloadOutlined,
  SendOutlined,
  StopOutlined,
  WarningOutlined,
} from '@ant-design/icons';
import { UiEmptyState } from './UiState';
import { GatewayBackend } from './gatewayBackend';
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
  selectedId: string | null;
  onSelect: (id: string | null) => void;
  onRefresh: () => void | Promise<void>;
  onError: (message: string) => void;
  backend: GatewayBackend;
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function ProcessStatusIcon({ status }: { status: string }) {
  const { token } = theme.useToken();
  if (status === 'running') return <LoadingOutlined spin style={{ color: token.colorPrimary }} />;
  if (status === 'exited') return <CheckCircleOutlined style={{ color: token.colorSuccess }} />;
  if (status === 'killed') return <WarningOutlined style={{ color: token.colorWarning }} />;
  return <CloseCircleOutlined style={{ color: token.colorError }} />;
}

export function ProcessesDrawer({
  open,
  onClose,
  conversationId,
  processes,
  runningCount,
  loading = false,
  selectedId,
  onSelect,
  onRefresh,
  onError,
  backend,
}: ProcessesDrawerProps) {
  const { token } = theme.useToken();
  const { message } = AntdApp.useApp();
  const [log, setLog] = useState<ProcessLogResult | null>(null);
  const [logLoading, setLogLoading] = useState(false);
  const [stdin, setStdin] = useState('');
  const [stdinClosed, setStdinClosed] = useState(false);
  const [actionBusy, setActionBusy] = useState<'write' | 'close' | 'kill' | null>(null);
  const onErrorRef = useRef(onError);
  const logRef = useRef<HTMLPreElement | null>(null);
  useEffect(() => {
    onErrorRef.current = onError;
  }, [onError]);

  useEffect(() => {
    if (!open) return;
    if (selectedId && processes.some((item) => item.id === selectedId)) return;
    const next = processes.find((item) => isProcessRunning(item.status)) ?? processes[0] ?? null;
    if ((next?.id ?? null) !== selectedId) onSelect(next?.id ?? null);
  }, [open, conversationId, processes, selectedId, onSelect]);

  useEffect(() => {
    setStdin('');
    setStdinClosed(false);
    setLog(null);
  }, [selectedId, conversationId]);

  useEffect(() => {
    const node = logRef.current;
    if (node) node.scrollTop = node.scrollHeight;
  }, [log?.output]);

  useEffect(() => {
    if (!open || !conversationId || !selectedId) {
      setLog(null);
      setLogLoading(false);
      return;
    }
    let disposed = false;
    let timer: number | undefined;
    const id = selectedId;
    const conversation = conversationId;
    setLogLoading(true);
    const load = async (initial: boolean) => {
      try {
        const result = await backend.getProcessLog(conversation, id, 1000);
        if (disposed) return;
        setLog(result);
        setLogLoading(false);
        if (result.process.status === 'running') {
          timer = window.setTimeout(() => void load(false), 900);
        }
      } catch (error) {
        if (disposed) return;
        setLogLoading(false);
        if (initial) {
          setLog(null);
          onErrorRef.current(errorText(error));
        } else {
          timer = window.setTimeout(() => void load(false), 2500);
        }
      }
    };
    void load(true);
    return () => {
      disposed = true;
      if (timer !== undefined) window.clearTimeout(timer);
    };
  }, [open, conversationId, selectedId, backend]);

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
      message.success('已终止后台进程');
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
      placement="right"
      size="min(94vw, 640px)"
      title={
        <Flex align="center" gap={8}>
          <CodeOutlined style={{ color: token.colorPrimary }} />
          <span>后台终端</span>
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
        <Tooltip title="刷新后台终端">
          <Button
            size="small"
            icon={<ReloadOutlined />}
            loading={loading}
            onClick={() => void onRefresh()}
          >
            刷新
          </Button>
        </Tooltip>
      }
      rootClassName="processes-drawer"
      styles={{ body: { padding: '8px 14px 24px' } }}
    >
      <Flex vertical gap={10}>
        <Typography.Paragraph
          type="secondary"
          style={{ margin: 0, fontSize: 12.5, lineHeight: 1.55 }}
        >
          仅显示当前 WebUI 会话启动的后台终端命令。可查看实时输出、向 stdin 发送输入、关闭 stdin
          或终止进程。
        </Typography.Paragraph>
        <Flex wrap gap={6}>
          <Tag color="processing" style={{ margin: 0 }}>
            运行中 {runningCount}
          </Tag>
          <Tag style={{ margin: 0 }}>共 {processes.length} 个</Tag>
        </Flex>
        {processes.length === 0 ? (
          <UiEmptyState
            compact
            icon={<CodeOutlined />}
            title="暂无后台进程"
            description="当 AI 使用 terminal background=true 启动后台命令后，可在这里查看输出、状态并管理进程。"
          />
        ) : (
          <List
            dataSource={processes}
            loading={loading}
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
                  onClick={() => onSelect(item.id)}
                  style={{
                    cursor: 'pointer',
                    display: 'block',
                    padding: '11px 12px',
                    marginBottom: 8,
                    borderRadius: 14,
                    border: `1px solid ${selected ? token.colorPrimary : token.colorBorderSecondary}`,
                    background: selected ? token.colorPrimaryBg : token.colorBgContainer,
                    transition: 'border-color 160ms ease, background 160ms ease',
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
                        <Typography.Text
                          strong
                          ellipsis={{ tooltip: item.command }}
                          style={{
                            fontSize: 13,
                            lineHeight: 1.45,
                            fontFamily: 'var(--font-mono)',
                          }}
                        >
                          {item.command}
                        </Typography.Text>
                        <Flex wrap gap={6} align="center">
                          <Tag
                            color={processStatusColor(item.status, item.exitCode)}
                            icon={<ProcessStatusIcon status={item.status} />}
                            style={{ margin: 0, fontSize: 11.5 }}
                          >
                            {processStatusLabel(item.status)}
                          </Tag>
                          <Typography.Text type="secondary" style={{ fontSize: 11.5 }}>
                            {item.id}
                            {item.pid != null ? ` · PID ${item.pid}` : ''}
                            {item.exitCode != null ? ` · exit ${item.exitCode}` : ''}
                          </Typography.Text>
                        </Flex>
                      </Flex>
                      <Typography.Text
                        type="secondary"
                        style={{ fontSize: 11.5, flex: 'none' }}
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
                          <Typography.Text type="secondary" style={{ fontSize: 11.5 }}>
                            {log?.truncated ? '输出日志（仅显示末尾部分）' : '输出日志'}
                          </Typography.Text>
                          {logLoading && <Spin size="small" />}
                        </Flex>
                        <pre ref={logRef} className="process-log-output">
                          {log?.output || (logLoading ? '正在读取输出…' : '暂无输出')}
                        </pre>
                        {running && (
                          <Flex vertical gap={6}>
                            {stdinClosed ? (
                              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                                stdin 已关闭，进程仍会继续运行
                              </Typography.Text>
                            ) : (
                              <Input.TextArea
                                value={stdin}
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
                                title="终止该后台进程？"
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
        )}
      </Flex>
    </Drawer>
  );
}
