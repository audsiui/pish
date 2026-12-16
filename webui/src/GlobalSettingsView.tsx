import { useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import {
  Alert,
  App as AntdApp,
  Button,
  Card,
  Checkbox,
  Descriptions,
  Flex,
  Input,
  Select,
  Space,
  Spin,
  Switch,
  Tabs,
  Tag,
  Tooltip,
  Typography,
  theme,
} from 'antd';
import {
  CloseCircleOutlined,
  CloudDownloadOutlined,
  PoweroffOutlined,
  ReloadOutlined,
  RollbackOutlined,
  SaveOutlined,
  SearchOutlined,
  SyncOutlined,
} from '@ant-design/icons';
import type { GatewayBackend } from './gatewayBackend';
import { formatCost, formatTokens } from './format';
import { UiEmptyState, UiLoadingState } from './UiState';
import type {
  RuntimeLogsResult,
  RuntimeStatus,
  SettingsField,
  SettingsGroup,
  SettingsPricingEntry,
  SettingsSnapshot,
  UpdateStatusInfo,
} from './types';

const TELEGRAM_STATE_LABELS: Record<string, string> = {
  disabled: '未启用',
  starting: '启动中',
  running: '运行中',
  stopped: '已停止',
  error: '异常',
};

function describeError(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function sleep(ms: number): Promise<void> {
  const { promise, resolve } = Promise.withResolvers<void>();
  window.setTimeout(resolve, ms);
  return promise;
}

function convertScalar(
  field: SettingsField,
  raw: string,
): { value?: unknown; error?: string } {
  if (field.kind === 'bool') return { value: raw === 'true' };
  if (field.kind === 'int' || field.kind === 'float') {
    const trimmed = raw.trim();
    if (trimmed === '') {
      return field.nullable
        ? { value: null }
        : { error: `${field.label} 不能为空` };
    }
    const number = Number(trimmed);
    if (!Number.isFinite(number)) return { error: `${field.label} 需要数字` };
    if (field.kind === 'int' && !Number.isInteger(number)) {
      return { error: `${field.label} 需要整数` };
    }
    if (field.kind === 'int' && number < 0) {
      return { error: `${field.label} 需要非负整数` };
    }
    if (field.min != null && number < field.min) {
      return { error: `${field.label} 不能小于 ${field.min}` };
    }
    if (field.max != null && number > field.max) {
      return { error: `${field.label} 不能大于 ${field.max}` };
    }
    return { value: number };
  }
  if (field.kind === 'list') {
    return {
      value: raw
        .split(',')
        .map((item) => item.trim())
        .filter(Boolean),
    };
  }
  if (field.nullable && raw.trim() === '') return { value: null };
  return { value: raw };
}

function pricingEntriesForSettings(settings: SettingsSnapshot): SettingsPricingEntry[] {
  const pricingField = settings.fields.find((field) => field.kind === 'pricing');
  const configured = pricingField?.entries ?? [];
  const currentModel = settings.fields.find((field) => field.key === 'model')?.value.trim() ?? '';
  if (!currentModel || configured.some((entry) => entry.model === currentModel)) {
    return configured;
  }
  return [
    {
      model: currentModel,
      inputPerMillion: '0',
      outputPerMillion: '0',
      cachedInputPerMillion: '0',
    },
    ...configured,
  ];
}

function canonicalPricing(entries: SettingsPricingEntry[]): string {
  const rows = entries
    .map((entry) => [
      entry.model.trim(),
      entry.inputPerMillion.trim(),
      entry.outputPerMillion.trim(),
      entry.cachedInputPerMillion.trim(),
    ])
    .sort((left, right) => left[0].localeCompare(right[0]));
  return JSON.stringify(rows);
}

function pricingPayload(entries: SettingsPricingEntry[]): {
  value?: Record<string, Record<string, number>>;
  error?: string;
} {
  const result: Record<string, Record<string, number>> = {};
  for (const [index, entry] of entries.entries()) {
    const model = entry.model.trim();
    if (model === '') return { error: `第 ${index + 1} 行模型名不能为空` };
    if (model in result) return { error: `模型名重复：${model}` };
    const prices: Record<string, number> = {};
    for (const [field, raw] of [
      ['input_per_million', entry.inputPerMillion],
      ['output_per_million', entry.outputPerMillion],
      ['cached_input_per_million', entry.cachedInputPerMillion],
    ] as const) {
      const trimmed = raw.trim();
      const number = trimmed === '' ? 0 : Number(trimmed);
      if (!Number.isFinite(number) || number < 0) {
        return { error: `${model} 的 ${field} 必须是非负数字` };
      }
      prices[field] = number;
    }
    result[model] = prices;
  }
  return { value: result };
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
  if (!update.checkedAt) {
    return (
      <Tag style={{ margin: 0 }}>
        尚未检查
      </Tag>
    );
  }
  return (
    <Tag color="success" style={{ margin: 0 }}>
      已是最新
    </Tag>
  );
}

function PricingEditor({
  entries,
  onChange,
}: {
  entries: SettingsPricingEntry[];
  onChange: (entries: SettingsPricingEntry[]) => void;
}) {
  const updateEntry = (index: number, patch: Partial<SettingsPricingEntry>) => {
    onChange(entries.map((entry, position) => (position === index ? { ...entry, ...patch } : entry)));
  };
  return (
    <Flex vertical gap={10} className="pricing-editor">
      {entries.map((entry, index) => (
        <Flex key={entry.model || index} vertical gap={8} className="pricing-card">
          <Typography.Text strong>{entry.model || '当前模型'}</Typography.Text>
          <div className="pricing-inputs">
            <label className="pricing-input">
              <Typography.Text type="secondary">输入（美元 / 百万 token）</Typography.Text>
              <Input
                aria-label="输入价格"
                placeholder="0"
                inputMode="decimal"
                value={entry.inputPerMillion}
                onChange={(event) => updateEntry(index, { inputPerMillion: event.target.value })}
              />
            </label>
            <label className="pricing-input">
              <Typography.Text type="secondary">输出（美元 / 百万 token）</Typography.Text>
              <Input
                aria-label="输出价格"
                placeholder="0"
                inputMode="decimal"
                value={entry.outputPerMillion}
                onChange={(event) => updateEntry(index, { outputPerMillion: event.target.value })}
              />
            </label>
            <label className="pricing-input">
              <Typography.Text type="secondary">缓存读取（美元 / 百万 token）</Typography.Text>
              <Input
                aria-label="缓存读取价格"
                placeholder="0"
                inputMode="decimal"
                value={entry.cachedInputPerMillion}
                onChange={(event) =>
                  updateEntry(index, { cachedInputPerMillion: event.target.value })
                }
              />
            </label>
          </div>
        </Flex>
      ))}
    </Flex>
  );
}

export function GlobalSettingsView({ backend }: { backend: GatewayBackend }) {
  const { message, modal } = AntdApp.useApp();
  const { token } = theme.useToken();
  const [tab, setTab] = useState<'config' | 'ops'>('config');
  const [search, setSearch] = useState('');
  const [status, setStatus] = useState<RuntimeStatus | null>(null);
  const [statusError, setStatusError] = useState<string | null>(null);
  const [statusLoading, setStatusLoading] = useState(false);
  const [logs, setLogs] = useState<RuntimeLogsResult | null>(null);
  const [logsLoading, setLogsLoading] = useState(false);
  const [autoLogs, setAutoLogs] = useState(false);
  const [force, setForce] = useState(false);
  const [busyAction, setBusyAction] = useState<
    'check' | 'update' | 'restart' | 'reconnect' | null
  >(null);
  const [settings, setSettings] = useState<SettingsSnapshot | null>(null);
  const [settingsError, setSettingsError] = useState<string | null>(null);
  const [settingsLoading, setSettingsLoading] = useState(false);
  const [draft, setDraft] = useState<Record<string, string>>({});
  const [clearSecrets, setClearSecrets] = useState<string[]>([]);
  const [pricingDraft, setPricingDraft] = useState<SettingsPricingEntry[] | null>(null);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const disposedRef = useRef(false);

  const loadStatus = async () => {
    setStatusLoading(true);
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

  const loadLogs = async (quiet = false) => {
    if (!quiet) setLogsLoading(true);
    try {
      const next = await backend.getRuntimeLogs(300);
      if (!disposedRef.current) setLogs(next);
    } catch (error) {
      if (!quiet && !disposedRef.current) message.error(`读取日志失败：${describeError(error)}`);
    } finally {
      if (!quiet && !disposedRef.current) setLogsLoading(false);
    }
  };

  const loadSettings = async () => {
    setSettingsLoading(true);
    try {
      const next = await backend.getSettings();
      if (disposedRef.current) return;
      setSettings(next);
      setSettingsError(null);
      setSaveError(null);
      setDraft({});
      setClearSecrets([]);
      const pricingField = next.fields.find((field) => field.kind === 'pricing');
      setPricingDraft(pricingField ? pricingEntriesForSettings(next) : null);
    } catch (error) {
      if (!disposedRef.current) setSettingsError(describeError(error));
    } finally {
      if (!disposedRef.current) setSettingsLoading(false);
    }
  };

  useEffect(() => {
    disposedRef.current = false;
    void loadStatus();
    void loadLogs();
    void loadSettings();
    return () => {
      disposedRef.current = true;
    };
    // loaders only touch stable setters and the backend instance
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [backend]);

  useEffect(() => {
    if (!autoLogs) return;
    const timer = window.setInterval(() => {
      void backend
        .getRuntimeLogs(300)
        .then((next) => {
          if (!disposedRef.current) setLogs(next);
        })
        .catch(() => undefined);
    }, 3000);
    return () => window.clearInterval(timer);
  }, [autoLogs, backend]);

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
        void loadSettings();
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

  const setFieldValue = (field: SettingsField, value: string) => {
    if (field.secret) {
      setClearSecrets((prev) => prev.filter((key) => key !== field.key));
      setDraft((prev) => {
        const next = { ...prev };
        if (value === '') delete next[field.key];
        else next[field.key] = value;
        return next;
      });
      return;
    }
    setDraft((prev) => {
      const next = { ...prev };
      if (value === field.value) delete next[field.key];
      else next[field.key] = value;
      return next;
    });
  };

  const resetToDefault = (field: SettingsField) => {
    if (field.defaultValue == null) return;
    setDraft((prev) => {
      const next = { ...prev };
      if (field.defaultValue === field.value) delete next[field.key];
      else next[field.key] = field.defaultValue!;
      return next;
    });
  };

  const pricingField = settings?.fields.find((field) => field.kind === 'pricing');
  const pricingOriginal = settings ? pricingEntriesForSettings(settings) : [];
  const pricingDirty =
    pricingDraft !== null &&
    Boolean(pricingField) &&
    canonicalPricing(pricingDraft) !== canonicalPricing(pricingOriginal);
  const pricingIssue =
    pricingDraft !== null && pricingDirty ? pricingPayload(pricingDraft).error : undefined;

  const groups = useMemo(() => {
    const map = new Map<string, SettingsField[]>();
    for (const field of settings?.fields ?? []) {
      const list = map.get(field.group) ?? [];
      list.push(field);
      map.set(field.group, list);
    }
    return (settings?.groups ?? [])
      .map((group) => ({ group, fields: map.get(group.id) ?? [] }))
      .filter((entry) => entry.fields.length > 0);
  }, [settings]);

  const query = search.trim().toLowerCase();
  const visibleGroups = groups
    .map(({ group, fields }) => ({
      group,
      fields: query
        ? fields.filter((field) =>
            [field.label, field.key, field.description, group.title, group.description].some(
              (text) => text.toLowerCase().includes(query),
            ),
          )
        : fields,
    }))
    .filter((entry) => entry.fields.length > 0);

  const isPending = (field: SettingsField) =>
    field.key in draft ||
    clearSecrets.includes(field.key) ||
    (field.kind === 'pricing' && pricingDirty);

  const pendingForGroup = (group: SettingsGroup) => {
    const fields = groups.find((entry) => entry.group.id === group.id)?.fields ?? [];
    return fields.filter(isPending).length;
  };

  const pendingCount =
    Object.keys(draft).length + clearSecrets.length + (pricingDirty ? 1 : 0);

  const handleSave = async () => {
    if (!settings || saving || pendingCount === 0) return;
    const changes: Record<string, unknown> = {};
    const errors: string[] = [];
    const fieldByKey = new Map(settings.fields.map((field) => [field.key, field]));
    for (const key of clearSecrets) changes[key] = '';
    for (const [key, raw] of Object.entries(draft)) {
      const field = fieldByKey.get(key);
      if (!field) continue;
      if (field.secret) {
        changes[key] = raw;
        continue;
      }
      const converted = convertScalar(field, raw);
      if (converted.error) {
        errors.push(converted.error);
        continue;
      }
      changes[key] = converted.value;
    }
    if (pricingDirty && pricingDraft) {
      const converted = pricingPayload(pricingDraft);
      if (converted.error) errors.push(converted.error);
      else changes.pricing = converted.value;
    }
    if (errors.length > 0) {
      setSaveError(errors.join('；'));
      return;
    }
    if (Object.keys(changes).length === 0) return;
    setSaving(true);
    setSaveError(null);
    try {
      const next = await backend.updateSettings(changes);
      if (disposedRef.current) return;
      setSettings(next);
      setDraft({});
      setClearSecrets([]);
      const nextPricing = next.fields.find((field) => field.kind === 'pricing');
      setPricingDraft(nextPricing ? pricingEntriesForSettings(next) : null);
      if (next.restartRequired) {
        message.success('配置已保存；重启 daemon 后生效');
      } else {
        message.success('配置已保存');
      }
      setStatus((prev) => (prev ? { ...prev, restartRequired: next.restartRequired } : prev));
    } catch (error) {
      const detail = describeError(error);
      setSaveError(detail);
      message.error('保存失败，请查看错误详情');
    } finally {
      if (!disposedRef.current) setSaving(false);
    }
  };

  const handleResetDraft = () => {
    setDraft({});
    setClearSecrets([]);
    const pricing = settings?.fields.find((field) => field.kind === 'pricing');
    setPricingDraft(pricing && settings ? pricingEntriesForSettings(settings) : null);
    setSaveError(null);
  };

  const scrollToGroup = (id: string) => {
    document
      .getElementById(`settings-group-${id}`)
      ?.scrollIntoView({ behavior: 'smooth', block: 'start' });
  };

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

  const opsTab = (
    <Flex vertical gap={14} className="settings-page-section">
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
        <Flex align="center" justify="center" style={{ minHeight: 220 }}>
          <UiLoadingState title="正在读取运行状态…" description="daemon 版本、会话与更新信息" />
        </Flex>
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
                children: `${status.sessions} 个会话 · ${formatTokens(status.usage.totalTokens)} tokens · ${formatCost(status.usage.costUsd)}`,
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
            <Checkbox
              checked={autoLogs}
              onChange={(event) => setAutoLogs(event.target.checked)}
            >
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
            <Typography.Text type="secondary" style={{ fontSize: 11.5 }}>
              最后更新：{logs.updatedAt}
            </Typography.Text>
          )}
          <pre className="runtime-log-pre">
            {logs?.content || (logsLoading ? '正在读取日志…' : '暂无日志')}
          </pre>
        </Flex>
      </Card>
    </Flex>
  );

  const renderFieldControl = (field: SettingsField) => {
    if (field.kind === 'bool') {
      const current = draft[field.key] ?? field.value;
      return (
        <Flex align="center" gap={8}>
          <Switch
            checked={current === 'true'}
            aria-label={field.label}
            onChange={(checked) => setFieldValue(field, checked ? 'true' : 'false')}
          />
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            {current === 'true' ? '开启' : '关闭'}
          </Typography.Text>
        </Flex>
      );
    }
    if (field.kind === 'select') {
      const current = draft[field.key] ?? field.value;
      return (
        <Select
          value={current}
          aria-label={field.label}
          style={{ width: '100%', maxWidth: 280 }}
          options={(field.options ?? []).map((option) => ({ value: option, label: option }))}
          onChange={(next) => setFieldValue(field, next)}
        />
      );
    }
    if (field.kind === 'secret') {
      const pendingClear = clearSecrets.includes(field.key);
      const value = draft[field.key] ?? '';
      return (
        <Flex vertical gap={6} style={{ width: '100%', maxWidth: 280 }}>
          <Input.Password
            value={pendingClear ? '' : value}
            aria-label={field.label}
            placeholder={
              pendingClear
                ? '保存后将清空'
                : field.configured
                  ? '已设置（留空保持不变）'
                  : '未设置'
            }
            style={{ width: '100%' }}
            onChange={(event) => setFieldValue(field, event.target.value)}
          />
          {(field.configured && !pendingClear && !value && field.key !== 'api_key') ||
          pendingClear ? (
            <Space size={6} wrap>
              {field.configured && !pendingClear && !value && field.key !== 'api_key' && (
                <Button
                  type="link"
                  size="small"
                  danger
                  style={{ padding: 0 }}
                  onClick={() => {
                    setDraft((prev) => {
                      const next = { ...prev };
                      delete next[field.key];
                      return next;
                    });
                    setClearSecrets((prev) =>
                      prev.includes(field.key) ? prev : [...prev, field.key],
                    );
                  }}
                >
                  清除
                </Button>
              )}
              {pendingClear && (
                <Button
                  type="link"
                  size="small"
                  style={{ padding: 0 }}
                  onClick={() => setClearSecrets((prev) => prev.filter((key) => key !== field.key))}
                >
                  取消清空
                </Button>
              )}
            </Space>
          ) : null}
        </Flex>
      );
    }
    const current = draft[field.key] ?? field.value;
    const issue =
      field.kind === 'int' || field.kind === 'float'
        ? convertScalar(field, current).error
        : undefined;
    return (
      <Flex vertical gap={4} align="flex-end">
        <Input
          value={current}
          aria-label={field.label}
          inputMode={field.kind === 'int' || field.kind === 'float' ? 'decimal' : undefined}
          placeholder={field.kind === 'list' ? '用逗号分隔' : undefined}
          status={issue ? 'error' : undefined}
          style={{ width: '100%', maxWidth: 320 }}
          onChange={(event) => setFieldValue(field, event.target.value)}
        />
        {issue && field.key in draft && (
          <Typography.Text type="danger" style={{ fontSize: 11.5 }}>
            {issue}
          </Typography.Text>
        )}
      </Flex>
    );
  };

  const configTab = (
    <Flex vertical gap={12} className="settings-page-section">
      {restartAlert}
      {!settings && settingsError ? (
        <UiEmptyState
          tone="danger"
          icon={<CloseCircleOutlined />}
          title="读取配置失败"
          description={settingsError}
          actions={
            <Button
              icon={<ReloadOutlined />}
              loading={settingsLoading}
              onClick={() => void loadSettings()}
            >
              重试
            </Button>
          }
        />
      ) : !settings && settingsLoading ? (
        <Flex align="center" justify="center" style={{ minHeight: 220 }}>
          <UiLoadingState title="正在读取配置…" description="加载 config.json 与设置目录" />
        </Flex>
      ) : settings ? (
        <>
          {settingsError && (
            <Alert
              type="error"
              showIcon
              title="重新读取配置失败"
              description={settingsError}
              action={
                <Button size="small" onClick={() => void loadSettings()}>
                  重试
                </Button>
              }
            />
          )}
          <div className="settings-toolbar">
            <Flex align="center" justify="space-between" gap={12} wrap="wrap">
              <Input
                allowClear
                prefix={<SearchOutlined />}
                placeholder="搜索设置项：名称、键名或说明"
                value={search}
                onChange={(event) => setSearch(event.target.value)}
                style={{ flex: '1 1 240px', maxWidth: 420 }}
              />
              <Space size={8} wrap>
                <Tag color={pendingCount > 0 ? 'blue' : 'default'} style={{ margin: 0 }}>
                  {pendingCount} 项待保存
                </Tag>
                <Tooltip title="重新读取配置与 daemon 状态">
                  <Button
                    icon={<ReloadOutlined />}
                    loading={settingsLoading || statusLoading}
                    aria-label="刷新全部"
                    onClick={() => {
                      void loadStatus();
                      void loadSettings();
                      void loadLogs();
                    }}
                  />
                </Tooltip>
                <Button
                  icon={<RollbackOutlined />}
                  disabled={pendingCount === 0 || saving || busyAction !== null}
                  onClick={handleResetDraft}
                >
                  放弃更改
                </Button>
                <Button
                  type="primary"
                  icon={<SaveOutlined />}
                  loading={saving}
                  disabled={pendingCount === 0 || busyAction !== null}
                  onClick={() => void handleSave()}
                >
                  保存配置
                </Button>
              </Space>
            </Flex>
            {saveError && (
              <Alert
                type="error"
                showIcon
                closable
                onClose={() => setSaveError(null)}
                title="保存失败"
                description={saveError}
                style={{ marginTop: 10 }}
              />
            )}
          </div>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            配置文件：<Typography.Text code copyable style={{ fontSize: 11.5 }}>{settings.configPath}</Typography.Text>
            。环境变量优先于配置文件；标记“被环境变量覆盖”的项修改后不会立即生效。保存后需重启 daemon。
          </Typography.Text>
          {visibleGroups.length === 0 ? (
            <UiEmptyState
              icon={<SearchOutlined />}
              title="没有匹配的设置项"
              description={`没有找到与“${search.trim()}”匹配的设置。`}
            />
          ) : (
            <div className="settings-layout">
              <nav className="settings-nav" aria-label="设置分组">
                {visibleGroups.map(({ group }) => {
                  const pending = pendingForGroup(group);
                  return (
                    <button
                      key={group.id}
                      type="button"
                      className="settings-nav-item"
                      onClick={() => scrollToGroup(group.id)}
                      title={group.description}
                    >
                      <span>{group.title}</span>
                      {pending > 0 && (
                        <span className="settings-nav-pending">{pending}</span>
                      )}
                    </button>
                  );
                })}
              </nav>
              <div className="settings-sections">
                {visibleGroups.map(({ group, fields }) => (
                  <section
                    key={group.id}
                    id={`settings-group-${group.id}`}
                    className="settings-section"
                  >
                    <Card
                      size="small"
                      title={
                        <Flex vertical gap={2}>
                          <Typography.Text strong>{group.title}</Typography.Text>
                          <Typography.Text type="secondary" style={{ fontSize: 12, fontWeight: 400 }}>
                            {group.description}
                          </Typography.Text>
                        </Flex>
                      }
                      extra={<Tag style={{ margin: 0 }}>{fields.length} 项</Tag>}
                    >
                      <Flex vertical>
                        {fields.map((field, index) => {
                          const pending = isPending(field);
                          const currentValue = field.secret
                            ? (draft[field.key] ?? '')
                            : (draft[field.key] ?? field.value);
                          const defaultResettable =
                            field.defaultValue != null &&
                            field.kind !== 'secret' &&
                            field.kind !== 'pricing' &&
                            currentValue !== field.defaultValue;
                          return (
                            <Flex
                              key={field.key}
                              vertical
                              gap={8}
                              className="settings-field"
                              style={
                                index + 1 < fields.length
                                  ? { borderBottom: `1px solid ${token.colorBorderSecondary}` }
                                  : undefined
                              }
                            >
                              <Flex
                                className="settings-field-head"
                                justify="space-between"
                                align="flex-start"
                                gap={16}
                                wrap="wrap"
                              >
                                <Flex
                                  vertical
                                  gap={3}
                                  style={{ flex: '1 1 300px', minWidth: 0 }}
                                >
                                  <Flex align="center" gap={6} wrap="wrap">
                                    <Typography.Text strong className="settings-field-label">
                                      {field.label}
                                    </Typography.Text>
                                    <Typography.Text code type="secondary" className="settings-field-key">
                                      {field.key}
                                    </Typography.Text>
                                    {pending && (
                                      <Tag color="blue" style={{ margin: 0 }}>
                                        待保存
                                      </Tag>
                                    )}
                                    {field.envOverridden && (
                                      <Tag color="warning" style={{ margin: 0 }}>
                                        被环境变量覆盖
                                      </Tag>
                                    )}
                                  </Flex>
                                  <Typography.Text type="secondary" className="settings-field-desc">
                                    {field.description}
                                  </Typography.Text>
                                  <Flex align="center" gap={10} wrap="wrap">
                                    {(field.envVars?.length ?? 0) > 0 && (
                                      <Typography.Text
                                        type="secondary"
                                        className="settings-field-meta"
                                      >
                                        环境变量：{(field.envVars ?? []).join(' / ')}
                                      </Typography.Text>
                                    )}
                                    {field.defaultValue != null &&
                                      field.kind !== 'pricing' && (
                                        <Typography.Text
                                          type="secondary"
                                          className="settings-field-meta"
                                        >
                                          默认：
                                          {field.kind === 'bool'
                                            ? field.defaultValue === 'true'
                                              ? '开启'
                                              : '关闭'
                                            : field.defaultValue === ''
                                              ? '（空）'
                                              : field.defaultValue}
                                        </Typography.Text>
                                      )}
                                    {defaultResettable && (
                                      <Button
                                        type="link"
                                        size="small"
                                        style={{ padding: 0, height: 'auto' }}
                                        onClick={() => resetToDefault(field)}
                                      >
                                        恢复默认
                                      </Button>
                                    )}
                                  </Flex>
                                </Flex>
                                {field.kind !== 'pricing' && (
                                  <Flex
                                    align="center"
                                    gap={6}
                                    className="settings-field-control"
                                    style={{ flex: '0 1 auto' }}
                                  >
                                    {renderFieldControl(field)}
                                  </Flex>
                                )}
                              </Flex>
                              {field.kind === 'pricing' && pricingDraft && (
                                <Flex vertical gap={8}>
                                  <PricingEditor
                                    entries={pricingDraft}
                                    onChange={setPricingDraft}
                                  />
                                  {pricingDirty && pricingIssue && (
                                    <Typography.Text type="danger" style={{ fontSize: 11.5 }}>
                                      {pricingIssue}
                                    </Typography.Text>
                                  )}
                                </Flex>
                              )}
                            </Flex>
                          );
                        })}
                      </Flex>
                    </Card>
                  </section>
                ))}
              </div>
            </div>
          )}
        </>
      ) : (
        <UiEmptyState
          tone="danger"
          icon={<CloseCircleOutlined />}
          title="未能加载配置"
          description="请检查配置文件是否存在，或点击上方重试。"
        />
      )}
    </Flex>
  );

  return (
    <div className="settings-page">
      <Tabs
        activeKey={tab}
        onChange={(key) => setTab(key === 'ops' ? 'ops' : 'config')}
        items={[
          {
            key: 'config',
            label: '通用设置',
            children: configTab,
          },
          {
            key: 'ops',
            label: '运行与维护',
            children: opsTab,
          },
        ]}
      />
    </div>
  );
}
