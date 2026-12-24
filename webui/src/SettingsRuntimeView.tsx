import { useState, type ReactNode } from 'react';
import {
  Alert,
  App as AntdApp,
  Button,
  Card,
  Checkbox,
  Descriptions,
  Flex,
  Space,
  Spin,
  Tag,
  Tooltip,
  Typography,
} from 'antd';
import {
  CloseCircleOutlined,
  CloudDownloadOutlined,
  PoweroffOutlined,
  ReloadOutlined,
  SyncOutlined,
} from '@ant-design/icons';
import type { GatewayBackend } from './gatewayBackend';
import { formatDateTime, formatRelativeTime } from './format';
import { FADE_IN_TRANSITION } from './motionUi';
import { MotionFlex, useSkeletonPulse } from './motionPrimitives';
import { UiCardsSkeleton, UiEmptyState, UiSkeleton } from './UiPrimitives';
import { motion } from 'motion/react';
import { useResource } from './hooks/useResource';
import {
  getRestartState,
  isRestartInProgress,
  trySetRestartAction,
  useRestartState,
} from './restartStore';
import {
  WEBUI_RESTART_MANUAL_MESSAGE,
  restartBannerDescription,
  restartConfirmContent,
} from './settingsRestart';
import { usePolling } from './usePolling';
import { sleep } from './utils/async';
import { describeError } from './utils/errors';
import { settingsOptionLabel } from './messages';
import type {
  RuntimeLogsResult,
  RuntimeStatus,
  UpdateStatusInfo,
} from './types';

const TELEGRAM_STATE_LABELS: Record<string, string> = {
  disabled: '未启用',
  starting: '启动中',
  running: '运行中',
  stopped: '已停止',
  error: '异常',
};

function updateSummary(update: UpdateStatusInfo): ReactNode {
  if (update.available) {
    return (
      <Space size={6} wrap>
        <Tag color="orange" style={{ margin: 0 }}>
          可更新到 v{update.latestVersion ?? '?'}
        </Tag>
        {update.releaseUrl && (
          <a href={update.releaseUrl} target="_blank" rel="noopener noreferrer">
            发布说明
          </a>
        )}
      </Space>
    );
  }
  if (update.error) {
    return (
      <Typography.Text type="warning" className="ui-text-meta">
        检查失败：{update.error}
      </Typography.Text>
    );
  }
  return (
    <Typography.Text type="secondary" className="ui-text-meta">
      已是最新版本
      {update.checkedAt ? (
        <>
          （检查于{' '}
          <time dateTime={update.checkedAt} title={formatDateTime(update.checkedAt)}>
            {formatRelativeTime(update.checkedAt) || formatDateTime(update.checkedAt)}
          </time>
          ）
        </>
      ) : null}
    </Typography.Text>
  );
}

export function SettingsRuntimeView({
  backend,
  active = true,
}: {
  backend: GatewayBackend;
  active?: boolean;
}) {
  const { message, modal } = AntdApp.useApp();
  const logSkeletonPulse = useSkeletonPulse();
  const restartState = useRestartState();
  const statusResource = useResource<RuntimeStatus>(
    () => backend.getRuntimeStatus(),
    'runtime-status',
  );
  const logsResource = useResource<RuntimeLogsResult>(
    () => backend.getRuntimeLogs(300),
    'runtime-logs',
  );
  const {
    data: status,
    setData: setStatus,
    setError: setStatusError,
    loading: statusLoading,
    error: statusError,
    reload: loadStatus,
    isDisposed,
  } = statusResource;
  const {
    data: logs,
    loading: logsLoading,
    error: logsError,
    reload: loadLogs,
  } = logsResource;
  const [autoLogs, setAutoLogs] = useState(false);
  const [force, setForce] = useState(false);
  const [busyAction, setBusyAction] = useState<
    'check' | 'update' | 'restart' | 'reconnect' | null
  >(null);
  const webuiPending = restartState.webuiPending;
  const sharedRestartInProgress = isRestartInProgress(restartState.action);
  const actionLocked = busyAction !== null || sharedRestartInProgress;

  usePolling(
    async () => {
      await loadLogs({ quiet: true, keepError: true });
      return 3000;
    },
    autoLogs && active,
    autoLogs ? 'auto-logs' : '',
  );

  const waitForReconnect = async (label: string) => {
    setBusyAction('reconnect');
    trySetRestartAction('reconnect', 'runtime');
    for (let attempt = 0; attempt < 60; attempt += 1) {
      await sleep(1500);
      if (isDisposed()) return;
      try {
        const next = await backend.getRuntimeStatus();
        if (isDisposed()) return;
        setStatus(next);
        setStatusError(null);
        setBusyAction(null);
        trySetRestartAction(null, 'runtime');
        message.success(`${label}完成，daemon 已重新连接`);
        void loadLogs();
        return;
      } catch {
        // daemon still starting; keep waiting
      }
    }
    if (isDisposed()) return;
    setBusyAction(null);
    trySetRestartAction(null, 'runtime');
    message.error('等待 daemon 重启超时，请稍后手动刷新');
  };

  const handleCheckUpdate = async () => {
    if (actionLocked || isRestartInProgress(getRestartState().action)) return;
    setBusyAction('check');
    try {
      const update = await backend.checkUpdate();
      if (isDisposed()) return;
      setStatus((prev) => (prev ? { ...prev, update } : prev));
      message.success(
        update.available
          ? `发现新版本 v${update.latestVersion ?? '?'}`
          : '当前已是最新版本',
      );
    } catch (error) {
      message.error(describeError(error));
    } finally {
      if (!isDisposed()) setBusyAction(null);
    }
  };

  const handleUpdate = () => {
    if (actionLocked || isRestartInProgress(getRestartState().action)) return;
    const webuiNote = restartConfirmContent({
      unsavedCount: 0,
      webuiRestartPending: webuiPending,
    });
    modal.confirm({
      title: '执行更新',
      content: `${
        force
          ? '将强制检查并安装最新版本，可能打断运行中的回合。'
          : '将检查并安装最新版本，期间 daemon 会短暂离线；有运行中回合时会中止。'
      }${webuiNote}`,
      okText: '更新',
      cancelText: '取消',
      centered: true,
      onOk: async () => {
        if (isRestartInProgress(getRestartState().action)) return;
        if (!trySetRestartAction('restart', 'runtime')) return;
        setBusyAction('update');
        let started = false;
        try {
          const result = await backend.updateRuntime(force);
          if (isDisposed()) return;
          setStatus((prev) => (prev ? { ...prev, update: result.update } : prev));
          if (!result.started) {
            message.warning(result.message);
            return;
          }
          started = true;
          message.info(result.message);
          if (webuiPending) {
            trySetRestartAction('manual', 'runtime');
            setBusyAction(null);
            message.warning(WEBUI_RESTART_MANUAL_MESSAGE);
            return;
          }
          void waitForReconnect('更新');
        } catch (error) {
          message.error(describeError(error));
        } finally {
          if (!started && !isDisposed()) {
            setBusyAction(null);
            trySetRestartAction(null, 'runtime');
          }
        }
      },
    });
  };

  const handleRestart = () => {
    if (actionLocked || isRestartInProgress(getRestartState().action)) return;
    const webuiNote = restartConfirmContent({
      unsavedCount: 0,
      webuiRestartPending: webuiPending,
    });
    modal.confirm({
      title: '重启 daemon',
      content: `${
        force
          ? '将强制重启 daemon，可能打断运行中的回合与后台任务。'
          : '确定重启 pish daemon？运行中的回合会被忙碌检查拦住，空闲会话不受影响。'
      }${webuiNote}`,
      okText: '重启',
      cancelText: '取消',
      centered: true,
      okButtonProps: { danger: force },
      onOk: async () => {
        if (isRestartInProgress(getRestartState().action)) return;
        if (!trySetRestartAction('restart', 'runtime')) return;
        setBusyAction('restart');
        let started = false;
        try {
          const result = await backend.restartRuntime(force);
          if (isDisposed()) return;
          if (!result.started) {
            message.warning(result.message);
            return;
          }
          started = true;
          message.info(result.message);
          if (webuiPending) {
            trySetRestartAction('manual', 'runtime');
            setBusyAction(null);
            message.warning(WEBUI_RESTART_MANUAL_MESSAGE);
            return;
          }
          void waitForReconnect('重启');
        } catch (error) {
          message.error(describeError(error));
        } finally {
          if (!started && !isDisposed()) {
            setBusyAction(null);
            trySetRestartAction(null, 'runtime');
          }
        }
      },
    });
  };

  const restartAlert = status?.restartRequired ? (
    <Alert
      type="warning"
      showIcon
      title="磁盘配置与运行中的 daemon 不一致"
      description={restartBannerDescription(restartState.action, webuiPending)}
      action={
        <Button
          size="small"
          danger
          icon={<PoweroffOutlined />}
          loading={busyAction === 'restart'}
          disabled={actionLocked}
          onClick={handleRestart}
        >
          立即重启
        </Button>
      }
    />
  ) : null;

  return (
    <MotionFlex
      vertical
      gap={14}
      className="settings-view"
      key={status ? 'ready' : 'loading'}
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      transition={FADE_IN_TRANSITION}
    >
      <div className="settings-view-header">
        <div>
          <Typography.Title level={2} className="settings-view-title">
            运行与维护
          </Typography.Title>
          <Typography.Text type="secondary">
            查看 daemon 运行状态、执行更新或重启，并检查运行日志。
          </Typography.Text>
        </div>
      </div>

      {restartAlert}
      {restartState.action === 'reconnect' && !isDisposed() && (
        <Alert
          type="info"
          showIcon
          icon={<Spin size="small" />}
          title="daemon 正在重启或更新，等待重新连接…"
          description={
            webuiPending
              ? WEBUI_RESTART_MANUAL_MESSAGE
              : '连接恢复后会自动刷新运行状态与配置。'
          }
        />
      )}
      {!status && statusError ? (
        <UiEmptyState
          tone="danger"
          icon={<CloseCircleOutlined />}
          title="读取运行状态失败"
          description={statusError}
          actions={
            <Button
              icon={<ReloadOutlined />}
              loading={statusLoading}
              onClick={() => void loadStatus()}
            >
              重试
            </Button>
          }
        />
      ) : !status && statusLoading ? (
        <UiCardsSkeleton cards={1} rows={6} />
      ) : status ? (
        <Card
          size="small"
          title={
            <Space size={6}>
              <span>运行状态</span>
              {status.restartRequired && (
                <Tag color="warning" style={{ margin: 0 }}>
                  待重启
                </Tag>
              )}
            </Space>
          }
          extra={
            <Button
              size="small"
              icon={<ReloadOutlined />}
              loading={statusLoading}
              onClick={() => void loadStatus()}
            >
              刷新
            </Button>
          }
        >
          <Descriptions
            size="small"
            column={{ xs: 1, md: 2 }}
            colon={false}
            items={[
              {
                key: 'version',
                label: '版本 / PID',
                children: `v${status.version} · PID ${status.pid}`,
              },
              {
                key: 'model',
                label: '默认模型',
                children: `${status.model} · 思考 ${settingsOptionLabel(status.reasoningEffort ?? 'auto')}`,
              },
              {
                key: 'home',
                label: 'PISH_HOME',
                children: (
                  <Typography.Text code copyable className="ui-text-meta" style={{ wordBreak: 'break-all' }}>
                    {status.home}
                  </Typography.Text>
                ),
              },
              {
                key: 'workspace',
                label: '工作区',
                children: (
                  <Typography.Text code copyable className="ui-text-meta" style={{ wordBreak: 'break-all' }}>
                    {status.workspace}
                  </Typography.Text>
                ),
              },
              {
                key: 'config',
                label: '配置文件',
                children: (
                  <Typography.Text code copyable className="ui-text-meta" style={{ wordBreak: 'break-all' }}>
                    {status.configPath}
                  </Typography.Text>
                ),
              },
              {
                key: 'service',
                label: '系统服务',
                children: status.service.installed ? (
                  <Space size={6} wrap>
                    <Tag color="success" style={{ margin: 0 }}>
                      已安装
                    </Tag>
                    <Typography.Text type="secondary" className="ui-text-meta">
                      {status.service.name}
                    </Typography.Text>
                  </Space>
                ) : (
                  <Tag style={{ margin: 0 }}>未安装</Tag>
                ),
              },
              {
                key: 'telegram',
                label: 'Telegram',
                children: (
                  <Space size={6} wrap>
                    <Tag
                      color={
                        status.telegramState === 'running'
                          ? 'success'
                          : status.telegramState === 'error'
                            ? 'error'
                            : 'default'
                      }
                      style={{ margin: 0 }}
                    >
                      {TELEGRAM_STATE_LABELS[status.telegramState] ?? status.telegramState}
                    </Tag>
                    {status.telegramError && (
                      <Typography.Text type="danger" className="ui-text-meta">
                        {status.telegramError}
                      </Typography.Text>
                    )}
                  </Space>
                ),
              },
              {
                key: 'sessions',
                label: '会话',
                children: `${status.sessions} 个会话`,
              },
              {
                key: 'update',
                label: '更新',
                children: updateSummary(status.update),
              },
              {
                key: 'log',
                label: '当前日志',
                children: status.logFile ?? '暂无日志',
              },
            ]}
          />
        </Card>
      ) : null}
      {status && statusError && (
        <Alert
          type="error"
          showIcon
          title="刷新运行状态失败"
          description={statusError}
          action={
            <Button size="small" onClick={() => void loadStatus()}>
              重试
            </Button>
          }
        />
      )}

      <Card size="small" title="运维操作">
        <Flex vertical gap={12}>
          <Alert
            type="info"
            showIcon
            title="重启与更新会短暂断开 WebUI 连接"
            description="操作前请确认没有必须保留的进行中回合；勾选“强制”可跳过忙碌或开发构建检查。"
          />
          <Checkbox
            checked={force}
            disabled={actionLocked}
            onChange={(event) => setForce(event.target.checked)}
          >
            强制操作（可能打断运行中的回合，或跳过开发构建检查）
          </Checkbox>
          <Flex wrap="wrap" gap={8}>
            <Button
              icon={<SyncOutlined />}
              loading={busyAction === 'check'}
              disabled={actionLocked}
              onClick={() => void handleCheckUpdate()}
            >
              检查更新
            </Button>
            <Button
              icon={<CloudDownloadOutlined />}
              loading={busyAction === 'update'}
              disabled={actionLocked}
              onClick={handleUpdate}
            >
              执行更新
            </Button>
            <Tooltip title="通过 handoff helper 退出并重新拉起 daemon">
              <Button
                danger
                icon={<PoweroffOutlined />}
                loading={busyAction === 'restart'}
                disabled={actionLocked}
                onClick={handleRestart}
              >
                重启 daemon
              </Button>
            </Tooltip>
          </Flex>
        </Flex>
      </Card>

      <Card
        size="small"
        title={
          <Space size={6} wrap>
            <span>运行日志</span>
            {logs?.file && (
              <Tag style={{ margin: 0 }} variant="filled">
                {logs.file}
              </Tag>
            )}
            {logs?.truncated && (
              <Tag color="warning" style={{ margin: 0 }}>
                仅显示末尾
              </Tag>
            )}
          </Space>
        }
        extra={
          <Space size={10} wrap>
            <Checkbox checked={autoLogs} onChange={(event) => setAutoLogs(event.target.checked)}>
              自动刷新
            </Checkbox>
            <Button
              size="small"
              icon={<ReloadOutlined />}
              loading={logsLoading}
              onClick={() => void loadLogs()}
            >
              刷新
            </Button>
          </Space>
        }
      >
        <Flex vertical gap={8}>
          {logs?.updatedAt && (
            <Typography.Text type="secondary" className="ui-text-meta">
              最后更新：
              <time dateTime={logs.updatedAt} title={formatDateTime(logs.updatedAt)}>
                {formatRelativeTime(logs.updatedAt) || formatDateTime(logs.updatedAt)}
              </time>
            </Typography.Text>
          )}
          {logsError && (
            <Alert
              type="error"
              showIcon
              title={logs ? '刷新运行日志失败' : '读取运行日志失败'}
              description={logsError}
              action={
                <Button
                  size="small"
                  icon={<ReloadOutlined />}
                  loading={logsLoading}
                  onClick={() => void loadLogs()}
                >
                  重试
                </Button>
              }
            />
          )}
          {logs ? (
            <motion.pre
              className="runtime-log-pre"
              tabIndex={0}
              aria-label="运行日志"
              initial={{ opacity: 0 }}
              animate={{ opacity: 1 }}
              transition={FADE_IN_TRANSITION}
            >
              {logs.content || '暂无日志'}
            </motion.pre>
          ) : logsLoading ? (
            <motion.div
              className="runtime-log-skeleton"
              aria-hidden="true"
              initial={logSkeletonPulse.initial}
              animate={logSkeletonPulse.animate}
              transition={logSkeletonPulse.transition}
            >
              {['62%', '84%', '46%', '74%', '92%', '58%', '70%', '38%'].map((width, index) => (
                <UiSkeleton key={index} width={width} height={10} />
              ))}
            </motion.div>
          ) : !logsError ? (
            <pre className="runtime-log-pre">暂无日志</pre>
          ) : null}
        </Flex>
      </Card>
    </MotionFlex>
  );
}
