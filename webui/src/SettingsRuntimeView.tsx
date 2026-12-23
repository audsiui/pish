import { useEffect, useRef, useState, type ReactNode } from 'react';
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
import { formatCost, formatDateTime, formatRelativeTime, formatTokens } from './format';
import { FADE_IN_TRANSITION, MotionFlex, SKELETON_PULSE } from './motionUi';
import { UiCardsSkeleton, UiEmptyState, UiSkeleton } from './UiState';
import { motion } from 'motion/react';
import { usePolling } from './usePolling';
import { describeError } from './utils/errors';
import type {
  RuntimeLogsResult,
  RuntimeStatus,
  RuntimeUsageSummary,
  UpdateStatusInfo,
  UsageBreakdownInfo,
} from './types';

const TELEGRAM_STATE_LABELS: Record<string, string> = {
  disabled: '未启用',
  starting: '启动中',
  running: '运行中',
  stopped: '已停止',
  error: '异常',
};

const SOURCE_KIND_LABELS: Record<string, string> = {
  user: '用户对话',
  cron: '定时任务',
  subagent: '子代理',
  ephemeral: '临时会话',
};

function sourceKindLabel(name: string): string {
  return SOURCE_KIND_LABELS[name] ?? (name || '未知来源');
}

function modelLabel(name: string): string {
  return name || '未知模型';
}

function UsageBreakdownList({
  rows,
  labelFor,
}: {
  rows: UsageBreakdownInfo[];
  labelFor: (name: string) => string;
}) {
  if (rows.length === 0) {
    return (
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
        暂无用量记录
      </Typography.Text>
    );
  }
  return (
    <Flex vertical gap={6}>
      {rows.map((row) => (
        <Flex
          key={row.name}
          justify="space-between"
          align="baseline"
          gap={12}
          wrap
          style={{
            padding: '6px 10px',
            borderRadius: 6,
            background: 'rgba(128, 128, 128, 0.06)',
          }}
        >
          <Typography.Text strong style={{ fontSize: 13 }}>
            {labelFor(row.name)}
          </Typography.Text>
          <Typography.Text style={{ fontSize: 12 }}>
            {formatTokens(row.usage.promptTokens)} 输入 · {formatTokens(row.usage.completionTokens)} 输出 ·{' '}
            {formatTokens(row.usage.totalTokens)} 合计 · {formatTokens(row.usage.cachedTokens)} 缓存 ·{' '}
            {formatTokens(row.usage.reasoningTokens)} 思考 · {formatCost(row.usage.estimatedCostUsd)}
          </Typography.Text>
        </Flex>
      ))}
    </Flex>
  );
}

function UsagePricingAlert({ summary, model }: { summary: RuntimeUsageSummary; model: string }) {
  const historicalUnpriced = summary.unpricedModels;
  const currentlyUnpriced = summary.currentlyUnpricedModels;
  const defaultModelMissing =
    summary.pricingConfigured &&
    !summary.currentModelPriced &&
    !currentlyUnpriced.includes(model);
  const needsWarning =
    !summary.pricingConfigured ||
    historicalUnpriced.length > 0 ||
    currentlyUnpriced.length > 0 ||
    defaultModelMissing;
  if (!needsWarning) return null;

  const title = !summary.pricingConfigured
    ? '未配置模型价格，之后新产生的用量按 $0 计'
    : historicalUnpriced.length > 0
      ? '部分历史用量缺价格，已按 $0 记录'
      : '部分模型缺少价格，之后新产生的用量按 $0 计';

  return (
    <Alert
      type="warning"
      showIcon
      title={title}
      description={
        <Flex vertical gap={6}>
          {!summary.pricingConfigured && (
            <span>
              当前未配置任何模型价格，之后新产生的用量按 $0 计；下方估算费用为历史已记录值（按记账时价格计算）。在“模型计费”中填写单价只对之后新产生的用量生效。
            </span>
          )}
          {historicalUnpriced.length > 0 && (
            <Space size={4} wrap>
              <span>以下模型的部分历史用量在记账时未配置价格，已按 $0 记录（实际花费更高）：</span>
              {historicalUnpriced.map((name) => (
                <Tag key={name} style={{ margin: 0 }}>
                  {name}
                </Tag>
              ))}
            </Space>
          )}
          {summary.pricingConfigured && currentlyUnpriced.length > 0 && (
            <Space size={4} wrap>
              <span>以下模型当前未配置价格，之后新产生的用量按 $0 计：</span>
              {currentlyUnpriced.map((name) => (
                <Tag key={name} style={{ margin: 0 }}>
                  {name}
                </Tag>
              ))}
            </Space>
          )}
          {defaultModelMissing && (
            <span>当前默认模型 {model} 未配置价格，之后新产生的用量按 $0 计。</span>
          )}
        </Flex>
      }
    />
  );
}

function usageCostQualifier(summary: RuntimeUsageSummary | null): string {
  if (!summary) return '';
  if (summary.unpricedModels.length > 0) {
    return '（含按 $0 记录的历史缺价用量）';
  }
  if (
    !summary.pricingConfigured ||
    summary.currentlyUnpricedModels.length > 0 ||
    !summary.currentModelPriced
  ) {
    return '（之后新产生的用量按 $0 计）';
  }
  return '';
}

function sleep(ms: number): Promise<void> {
  const { promise, resolve } = Promise.withResolvers<void>();
  window.setTimeout(resolve, ms);
  return promise;
}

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
      <Typography.Text type="warning" style={{ fontSize: 12 }}>
        检查失败：{update.error}
      </Typography.Text>
    );
  }
  return (
    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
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

export function SettingsRuntimeView({ backend }: { backend: GatewayBackend }) {
  const { message, modal } = AntdApp.useApp();
  const [status, setStatus] = useState<RuntimeStatus | null>(null);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [statusLoading, setStatusLoading] = useState(true);
  const [logs, setLogs] = useState<RuntimeLogsResult | null>(null);
  const [logsLoading, setLogsLoading] = useState(true);
  const [autoLogs, setAutoLogs] = useState(false);
  const [force, setForce] = useState(false);
  const [busyAction, setBusyAction] = useState<
    'check' | 'update' | 'restart' | 'reconnect' | null
  >(null);
  const disposedRef = useRef(false);

  const fetchStatus = async () => {
    try {
      const next = await backend.getRuntimeStatus();
      if (disposedRef.current) return;
      setStatus(next);
      setStatusError(null);
    } catch (error) {
      if (!disposedRef.current) setStatusError(describeError(error));
    } finally {
      if (!disposedRef.current) setStatusLoading(false);
    }
  };

  const loadStatus = async () => {
    setStatusLoading(true);
    await fetchStatus();
  };

  const fetchLogs = async (quiet = false) => {
    try {
      const next = await backend.getRuntimeLogs(300);
      if (!disposedRef.current) setLogs(next);
    } catch (error) {
      if (!quiet && !disposedRef.current) message.error(`读取日志失败：${describeError(error)}`);
    } finally {
      if (!quiet && !disposedRef.current) setLogsLoading(false);
    }
  };

  const loadLogs = async (quiet = false) => {
    if (!quiet) setLogsLoading(true);
    await fetchLogs(quiet);
  };

  useEffect(() => {
    disposedRef.current = false;
    void (async () => {
      await Promise.all([fetchStatus(), fetchLogs()]);
    })();
    return () => {
      disposedRef.current = true;
    };
    // fetchers only touch stable setters and the backend instance
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [backend]);

  usePolling(
    async (signal) => {
      try {
        const next = await backend.getRuntimeLogs(300);
        if (!signal.aborted && !disposedRef.current) setLogs(next);
      } catch {
        // Transient failures retry on the next interval.
      }
      return 3000;
    },
    autoLogs,
    autoLogs ? 'auto-logs' : '',
  );

  const waitForReconnect = async (label: string) => {
    setBusyAction('reconnect');
    for (let attempt = 0; attempt < 60; attempt += 1) {
      await sleep(1500);
      if (disposedRef.current) return;
      try {
        const next = await backend.getRuntimeStatus();
        if (disposedRef.current) return;
        setStatus(next);
        setStatusError(null);
        setBusyAction(null);
        message.success(`${label}完成，daemon 已重新连接`);
        void loadLogs();
        return;
      } catch {
        // daemon still starting; keep waiting
      }
    }
    if (disposedRef.current) return;
    setBusyAction(null);
    message.error('等待 daemon 重启超时，请稍后手动刷新');
  };

  const handleCheckUpdate = async () => {
    if (busyAction) return;
    setBusyAction('check');
    try {
      const update = await backend.checkUpdate();
      if (disposedRef.current) return;
      setStatus((prev) => (prev ? { ...prev, update } : prev));
      message.success(
        update.available
          ? `发现新版本 v${update.latestVersion ?? '?'}`
          : '当前已是最新版本',
      );
    } catch (error) {
      message.error(describeError(error));
    } finally {
      if (!disposedRef.current) setBusyAction(null);
    }
  };

  const handleUpdate = () => {
    if (busyAction) return;
    modal.confirm({
      title: '执行更新',
      content: force
        ? '将强制检查并安装最新版本，可能打断运行中的回合。继续？'
        : '将检查并安装最新版本，期间 daemon 会短暂离线；有运行中回合时会中止。继续？',
      okText: '更新',
      cancelText: '取消',
      centered: true,
      onOk: async () => {
        setBusyAction('update');
        let started = false;
        try {
          const result = await backend.updateRuntime(force);
          if (disposedRef.current) return;
          setStatus((prev) => (prev ? { ...prev, update: result.update } : prev));
          if (!result.started) {
            message.warning(result.message);
            return;
          }
          started = true;
          message.info(result.message);
          void waitForReconnect('更新');
        } catch (error) {
          message.error(describeError(error));
        } finally {
          if (!started && !disposedRef.current) setBusyAction(null);
        }
      },
    });
  };

  const handleRestart = () => {
    if (busyAction) return;
    modal.confirm({
      title: '重启 daemon',
      content: force
        ? '将强制重启 daemon，可能打断运行中的回合与后台任务。继续？'
        : '确定重启 pish daemon？运行中的回合会被忙碌检查拦住，空闲会话不受影响。',
      okText: '重启',
      cancelText: '取消',
      centered: true,
      okButtonProps: { danger: force },
      onOk: async () => {
        setBusyAction('restart');
        let started = false;
        try {
          const result = await backend.restartRuntime(force);
          if (disposedRef.current) return;
          if (!result.started) {
            message.warning(result.message);
            return;
          }
          started = true;
          message.info(result.message);
          void waitForReconnect('重启');
        } catch (error) {
          message.error(describeError(error));
        } finally {
          if (!started && !disposedRef.current) setBusyAction(null);
        }
      },
    });
  };

  const usageSummary = status?.usageSummary ?? null;
  const hasHistoricalUnpriced = (usageSummary?.unpricedModels.length ?? 0) > 0;
  const hasCurrentPricingGap =
    usageSummary !== null &&
    (!usageSummary.pricingConfigured ||
      usageSummary.currentlyUnpricedModels.length > 0 ||
      !usageSummary.currentModelPriced);

  const restartAlert = status?.restartRequired ? (
    <Alert
      type="warning"
      showIcon
      title="磁盘配置与运行中的 daemon 不一致"
      description="修改配置后需要重启 daemon 才能生效。重启会短暂断开 WebUI，页面会自动等待重连，登录状态保持不变。"
      action={
        <Button
          size="small"
          danger
          icon={<PoweroffOutlined />}
          loading={busyAction === 'restart'}
          disabled={busyAction !== null}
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
      {busyAction === 'reconnect' && (
        <Alert
          type="info"
          showIcon
          icon={<Spin size="small" />}
          title="daemon 正在重启或更新，等待重新连接…"
          description="连接恢复后会自动刷新运行状态与配置。"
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
                children: `${status.model} · 思考 ${status.reasoningEffort ?? 'auto'}`,
              },
              {
                key: 'home',
                label: 'PISH_HOME',
                children: (
                  <Typography.Text code copyable style={{ wordBreak: 'break-all', fontSize: 12 }}>
                    {status.home}
                  </Typography.Text>
                ),
              },
              {
                key: 'workspace',
                label: '工作区',
                children: (
                  <Typography.Text code copyable style={{ wordBreak: 'break-all', fontSize: 12 }}>
                    {status.workspace}
                  </Typography.Text>
                ),
              },
              {
                key: 'config',
                label: '配置文件',
                children: (
                  <Typography.Text code copyable style={{ wordBreak: 'break-all', fontSize: 12 }}>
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
                    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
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
                      <Typography.Text type="danger" style={{ fontSize: 12 }}>
                        {status.telegramError}
                      </Typography.Text>
                    )}
                  </Space>
                ),
              },
              {
                key: 'sessions',
                label: '会话与用量',
                children: `${status.sessions} 个会话 · ${formatTokens(status.usage.totalTokens)} tokens · 估算 ${formatCost(status.usage.costUsd)}${usageCostQualifier(usageSummary)}`,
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

      {status && usageSummary && (
        <Card
          size="small"
          title="用量统计"
          extra={
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              持续累计（含已删除会话）
            </Typography.Text>
          }
        >
          <Flex vertical gap={14}>
            <UsagePricingAlert summary={usageSummary} model={status.model} />
            <Descriptions
              size="small"
              column={{ xs: 1, sm: 2, md: 3 }}
              colon={false}
              items={[
                {
                  key: 'prompt',
                  label: '输入 tokens',
                  children: formatTokens(usageSummary.totals.promptTokens),
                },
                {
                  key: 'completion',
                  label: '输出 tokens',
                  children: formatTokens(usageSummary.totals.completionTokens),
                },
                {
                  key: 'total',
                  label: '合计 tokens',
                  children: formatTokens(usageSummary.totals.totalTokens),
                },
                {
                  key: 'cached',
                  label: '缓存命中 tokens',
                  children: formatTokens(usageSummary.totals.cachedTokens),
                },
                {
                  key: 'reasoning',
                  label: '思考 tokens',
                  children: formatTokens(usageSummary.totals.reasoningTokens),
                },
                {
                  key: 'cost',
                  label: '估算费用',
                  children: (
                    <Space size={6} wrap>
                      <span>{formatCost(usageSummary.totals.estimatedCostUsd)}</span>
                      {hasHistoricalUnpriced && (
                        <Tag color="warning" style={{ margin: 0 }}>
                          含历史缺价用量（已按 $0 记录）
                        </Tag>
                      )}
                      {hasCurrentPricingGap && (
                        <Tag color="warning" style={{ margin: 0 }}>
                          当前缺价，之后新用量按 $0 计
                        </Tag>
                      )}
                    </Space>
                  ),
                },
              ]}
            />
            <Flex vertical gap={8}>
              <Typography.Text strong>按来源</Typography.Text>
              <UsageBreakdownList rows={usageSummary.bySource} labelFor={sourceKindLabel} />
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                按会话类型拆分。后台自审、压缩摘要等调用会直接累加到所属会话，无法单独拆分；
                子代理使用独立会话，因此单独列出。用量持续累计，删除会话或清理定时任务会话不会减少。
              </Typography.Text>
            </Flex>
            <Flex vertical gap={8}>
              <Typography.Text strong>按模型</Typography.Text>
              <UsageBreakdownList rows={usageSummary.byModel} labelFor={modelLabel} />
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                按记账时的模型归因，中途切换会话模型不会改动历史用量；估算费用按记账时价格固化，之后修改价格只影响新用量。
              </Typography.Text>
            </Flex>
          </Flex>
        </Card>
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
            disabled={busyAction !== null}
            onChange={(event) => setForce(event.target.checked)}
          >
            强制操作（可能打断运行中的回合，或跳过开发构建检查）
          </Checkbox>
          <Flex wrap="wrap" gap={8}>
            <Button
              icon={<SyncOutlined />}
              loading={busyAction === 'check'}
              disabled={busyAction !== null}
              onClick={() => void handleCheckUpdate()}
            >
              检查更新
            </Button>
            <Button
              icon={<CloudDownloadOutlined />}
              loading={busyAction === 'update'}
              disabled={busyAction !== null}
              onClick={handleUpdate}
            >
              执行更新
            </Button>
            <Tooltip title="通过 handoff helper 退出并重新拉起 daemon">
              <Button
                danger
                icon={<PoweroffOutlined />}
                loading={busyAction === 'restart'}
                disabled={busyAction !== null}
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
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              最后更新：
              <time dateTime={logs.updatedAt} title={formatDateTime(logs.updatedAt)}>
                {formatRelativeTime(logs.updatedAt) || formatDateTime(logs.updatedAt)}
              </time>
            </Typography.Text>
          )}
          {logs ? (
            <motion.pre
              className="runtime-log-pre"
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
              initial={SKELETON_PULSE.initial}
              animate={SKELETON_PULSE.animate}
              transition={SKELETON_PULSE.transition}
            >
              {['62%', '84%', '46%', '74%', '92%', '58%', '70%', '38%'].map((width, index) => (
                <UiSkeleton key={index} width={width} height={10} />
              ))}
            </motion.div>
          ) : (
            <pre className="runtime-log-pre">暂无日志</pre>
          )}
        </Flex>
      </Card>
    </MotionFlex>
  );
}
