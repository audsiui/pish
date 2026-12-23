import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Alert,
  App as AntdApp,
  Button,
  Card,
  Flex,
  Input,
  Segmented,
  Select,
  Space,
  Spin,
  Switch,
  Tag,
  Tooltip,
  Typography,
  theme,
} from 'antd';
import {
  CloseCircleOutlined,
  PoweroffOutlined,
  ReloadOutlined,
  RollbackOutlined,
  SaveOutlined,
  SearchOutlined,
} from '@ant-design/icons';
import { AuthRequiredError, type GatewayBackend } from './gatewayBackend';
import { FADE_IN_TRANSITION, MotionFlex } from './motionUi';
import { UiEmptyState, UiSettingsSkeleton } from './UiState';
import { useUnsavedChangesGuard } from './unsavedGuard';
import {
  RESTART_TIMEOUT_MESSAGE,
  WEBUI_RESTART_MANUAL_MESSAGE,
  hasWebuiRestartKeys,
  nextPendingWebuiRestart,
  reconnectProgressDescription,
  reconnectResult,
  restartBannerDescription,
  restartBusyMessage,
  restartConfirmContent,
  snapshotChangedWebuiRestartKeys,
  type RestartAction,
} from './settingsRestart';
import { describeError } from './utils/errors';
import type {
  SettingsField,
  SettingsGroup,
  SettingsPricingEntry,
  SettingsSnapshot,
} from './types';

type SettingsScope = 'basic' | 'advanced';

function sleep(ms: number): Promise<void> {
  const { promise, resolve } = Promise.withResolvers<void>();
  window.setTimeout(resolve, ms);
  return promise;
}

const BASIC_FIELD_KEYS = new Set([
  'api_base',
  'api_key',
  'model',
  'reasoning_effort',
  'preset',
  'workspace',
  'context_window',
  'max_output_tokens',
  'webui.enabled',
  'webui.host',
  'webui.port',
  'webui.token',
  'telegram.bot_token',
  'telegram.allowed_user_id',
  'cron.timezone',
]);

function isAdvancedField(field: SettingsField): boolean {
  return !BASIC_FIELD_KEYS.has(field.key);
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

function PricingEditor({
  entries,
  onChange,
  disabled = false,
}: {
  entries: SettingsPricingEntry[];
  onChange: (entries: SettingsPricingEntry[]) => void;
  disabled?: boolean;
}) {
  const updateEntry = (index: number, patch: Partial<SettingsPricingEntry>) => {
    if (disabled) return;
    onChange(entries.map((entry, current) => (current === index ? { ...entry, ...patch } : entry)));
  };
  const removeEntry = (index: number) => {
    if (disabled) return;
    onChange(entries.filter((_, current) => current !== index));
  };
  return (
    <Flex vertical gap={10}>
      {entries.length === 0 && (
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          还没有计费配置，点击下方按钮添加模型价格。
        </Typography.Text>
      )}
      {entries.map((entry, index) => (
        <Flex key={`${entry.model}-${index}`} vertical gap={6} className="pricing-card">
          <Flex align="center" justify="space-between" gap={8} wrap="wrap">
            <Typography.Text strong>模型 {index + 1}</Typography.Text>
            <Button
              type="link"
              size="small"
              danger
              disabled={disabled}
              style={{ padding: 0 }}
              onClick={() => removeEntry(index)}
            >
              删除
            </Button>
          </Flex>
          <Flex vertical gap={4}>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              模型名
            </Typography.Text>
            <Input
              value={entry.model}
              aria-label="模型名"
              disabled={disabled}
              onChange={(event) => updateEntry(index, { model: event.target.value })}
            />
          </Flex>
          <div className="pricing-inputs">
            <label className="pricing-input">
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                输入价格 / 百万 token
              </Typography.Text>
              <Input
                value={entry.inputPerMillion}
                disabled={disabled}
                onChange={(event) => updateEntry(index, { inputPerMillion: event.target.value })}
              />
            </label>
            <label className="pricing-input">
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                输出价格 / 百万 token
              </Typography.Text>
              <Input
                value={entry.outputPerMillion}
                disabled={disabled}
                onChange={(event) => updateEntry(index, { outputPerMillion: event.target.value })}
              />
            </label>
            <label className="pricing-input">
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                缓存输入价格 / 百万 token
              </Typography.Text>
              <Input
                value={entry.cachedInputPerMillion}
                disabled={disabled}
                onChange={(event) =>
                  updateEntry(index, { cachedInputPerMillion: event.target.value })
                }
              />
            </label>
          </div>
        </Flex>
      ))}
      <Flex>
        <Button
          size="small"
          disabled={disabled}
          onClick={() =>
            onChange([
              ...entries,
              {
                model: '',
                inputPerMillion: '0',
                outputPerMillion: '0',
                cachedInputPerMillion: '0',
              },
            ])
          }
        >
          添加模型价格
        </Button>
      </Flex>
    </Flex>
  );
}

export function SettingsConfigView({
  backend,
  onOpenRuntime,
  syncVersion,
}: {
  backend: GatewayBackend;
  onOpenRuntime: () => void;
  syncVersion?: number;
}) {
  const { message, modal } = AntdApp.useApp();
  const { token } = theme.useToken();
  const [search, setSearch] = useState('');
  const [scope, setScope] = useState<SettingsScope>('basic');
  const [activeGroupId, setActiveGroupId] = useState<string | null>(null);
  const sectionsRef = useRef<HTMLDivElement | null>(null);
  const [settings, setSettings] = useState<SettingsSnapshot | null>(null);
  const [settingsError, setSettingsError] = useState<string | null>(null);
  const [settingsLoading, setSettingsLoading] = useState(true);
  const [draft, setDraft] = useState<Record<string, string>>({});
  const [clearSecrets, setClearSecrets] = useState<string[]>([]);
  const [pricingDraft, setPricingDraft] = useState<SettingsPricingEntry[] | null>(null);
  const [saving, setSaving] = useState(false);
  const [pruning, setPruning] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [restartAction, setRestartAction] = useState<RestartAction>(null);
  const [pendingWebuiRestart, setPendingWebuiRestart] = useState(false);
  const [externalStale, setExternalStale] = useState(false);
  const [models, setModels] = useState<string[]>([]);
  const [modelsLoading, setModelsLoading] = useState(true);
  const [modelsError, setModelsError] = useState<string | null>(null);
  const disposedRef = useRef(false);
  const settingsRef = useRef<SettingsSnapshot | null>(null);
  const lastSyncVersionRef = useRef(syncVersion ?? 0);
  const restartLocked = restartAction !== null;

  const fetchModels = async (refresh = false, useDraftProvider = true) => {
    const apiBase = useDraftProvider ? draft.api_base?.trim() : undefined;
    const apiKey = useDraftProvider ? draft.api_key?.trim() : undefined;
    try {
      const result = await backend.listModels({
        refresh: refresh || Boolean(apiBase || apiKey),
        ...(apiBase ? { apiBase } : {}),
        ...(apiKey ? { apiKey } : {}),
      });
      if (disposedRef.current) return;
      setModels((prev) =>
        result.models.length > 0 || !result.error ? result.models : prev,
      );
      setModelsError(result.error ?? null);
    } catch (error) {
      if (!disposedRef.current) setModelsError(describeError(error));
    } finally {
      if (!disposedRef.current) setModelsLoading(false);
    }
  };

  const loadModels = async (refresh = false, useDraftProvider = true) => {
    setModelsLoading(true);
    await fetchModels(refresh, useDraftProvider);
  };

  const fetchSettings = async (): Promise<SettingsSnapshot | null> => {
    try {
      const next = await backend.getSettings();
      if (disposedRef.current) return null;
      const previous = settingsRef.current;
      settingsRef.current = next;
      setSettings(next);
      setSettingsError(null);
      setSaveError(null);
      setExternalStale(false);
      setDraft({});
      setClearSecrets([]);
      const pricingField = next.fields.find((field) => field.kind === 'pricing');
      setPricingDraft(pricingField ? pricingEntriesForSettings(next) : null);
      setPendingWebuiRestart((pending) => {
        if (!next.restartRequired) return false;
        return pending || snapshotChangedWebuiRestartKeys(previous, next);
      });
      return next;
    } catch (error) {
      if (error instanceof AuthRequiredError) throw error;
      if (!disposedRef.current) setSettingsError(describeError(error));
      return null;
    } finally {
      if (!disposedRef.current) setSettingsLoading(false);
    }
  };

  const loadSettings = async () => {
    if (restartAction !== null) return;
    setSettingsLoading(true);
    try {
      await fetchSettings();
    } catch (error) {
      if (!(error instanceof AuthRequiredError) && !disposedRef.current) {
        setSettingsError(describeError(error));
      }
    }
  };

  useEffect(() => {
    disposedRef.current = false;
    void (async () => {
      try {
        await Promise.all([fetchSettings(), fetchModels()]);
      } catch (error) {
        if (!(error instanceof AuthRequiredError) && !disposedRef.current) {
          setSettingsError(describeError(error));
        }
      }
    })();
    return () => {
      disposedRef.current = true;
    };
    // fetchers only touch stable setters and the backend instance
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [backend]);

  const setFieldValue = (field: SettingsField, value: string) => {
    if (restartAction !== null) return;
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
    if (restartAction !== null || field.defaultValue == null) return;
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

  useEffect(() => {
    if (syncVersion === undefined) return;
    if (lastSyncVersionRef.current === syncVersion) return;
    lastSyncVersionRef.current = syncVersion;
    if (restartAction !== null) return;
    const dirty =
      Object.keys(draft).length + clearSecrets.length + (pricingDirty ? 1 : 0) > 0;
    if (!dirty) {
      // eslint-disable-next-line react/set-state-in-effect
      void loadSettings();
    } else {
      // eslint-disable-next-line react/set-state-in-effect
      setExternalStale(true);
    }
    // The version bump is the only trigger; draft state at that render decides stale vs reload.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [syncVersion]);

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
      fields: fields.filter((field) => {
        if (query) {
          return [field.label, field.key, field.description, group.title, group.description].some(
            (text) => text.toLowerCase().includes(query),
          );
        }
        return scope === 'advanced' ? isAdvancedField(field) : !isAdvancedField(field);
      }),
    }))
    .filter((entry) => entry.fields.length > 0);
  const visibleGroupKey = visibleGroups.map((entry) => entry.group.id).join('|');
  const basicCount = groups.reduce(
    (total, entry) => total + entry.fields.filter((field) => !isAdvancedField(field)).length,
    0,
  );
  const advancedCount = groups.reduce(
    (total, entry) => total + entry.fields.filter(isAdvancedField).length,
    0,
  );

  const isPending = (field: SettingsField) =>
    field.key in draft ||
    clearSecrets.includes(field.key) ||
    (field.kind === 'pricing' && pricingDirty);

  const pendingForGroup = (group: SettingsGroup) => {
    const fields = groups.find((entry) => entry.group.id === group.id)?.fields ?? [];
    return fields.filter(isPending).length;
  };

  const pendingForScope = (target: SettingsScope) =>
    groups.reduce(
      (total, entry) =>
        total +
        entry.fields.filter(
          (field) =>
            (target === 'advanced' ? isAdvancedField(field) : !isAdvancedField(field)) &&
            isPending(field),
        ).length,
      0,
    );

  const pendingCount =
    Object.keys(draft).length + clearSecrets.length + (pricingDirty ? 1 : 0);
  const hiddenPending = query ? 0 : pendingForScope(scope === 'basic' ? 'advanced' : 'basic');

  useUnsavedChangesGuard(pendingCount > 0);

  useEffect(() => {
    const scroller = sectionsRef.current?.closest('.settings-main') as HTMLElement | null;
    if (!scroller) return;
    let frame = 0;
    const updateActive = () => {
      frame = 0;
      const sections = Array.from(scroller.querySelectorAll<HTMLElement>('.settings-section'));
      if (sections.length === 0) {
        setActiveGroupId(null);
        return;
      }
      const scrollerTop = scroller.getBoundingClientRect().top;
      let current = sections[0].id;
      for (const section of sections) {
        if (section.getBoundingClientRect().top - scrollerTop <= 150) current = section.id;
        else break;
      }
      setActiveGroupId(current.replace('settings-group-', ''));
    };
    const schedule = () => {
      if (frame) return;
      frame = window.requestAnimationFrame(updateActive);
    };
    updateActive();
    scroller.addEventListener('scroll', schedule, { passive: true });
    window.addEventListener('resize', schedule);
    return () => {
      if (frame) window.cancelAnimationFrame(frame);
      scroller.removeEventListener('scroll', schedule);
      window.removeEventListener('resize', schedule);
    };
  }, [visibleGroupKey, settingsLoading, scope, query]);

  const handleScopeChange = (next: SettingsScope) => {
    if (next === scope) return;
    setScope(next);
    setActiveGroupId(null);
    const scroller = sectionsRef.current?.closest('.settings-main') as HTMLElement | null;
    scroller?.scrollTo({ top: 0 });
  };

  const requestReloadAll = () => {
    if (restartAction !== null) return;
    if (pendingCount > 0) {
      modal.confirm({
        title: '重新读取配置？',
        content: '重新读取会放弃尚未保存的配置修改。',
        okText: '重新读取',
        cancelText: '继续编辑',
        centered: true,
        zIndex: 1200,
        onOk: () => {
          if (restartAction !== null) return;
          void loadSettings();
          void loadModels(true);
        },
      });
      return;
    }
    void loadSettings();
    void loadModels(true);
  };

  const handleSave = async () => {
    if (!settings || saving || pendingCount === 0 || restartAction !== null) return;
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
    const providerChanged = 'api_base' in changes || 'api_key' in changes;
    const webuiChanged = hasWebuiRestartKeys(changes);
    try {
      const next = await backend.updateSettings(changes);
      if (disposedRef.current) return;
      settingsRef.current = next;
      setSettings(next);
      setExternalStale(false);
      setDraft({});
      setClearSecrets([]);
      const nextPricing = next.fields.find((field) => field.kind === 'pricing');
      setPricingDraft(nextPricing ? pricingEntriesForSettings(next) : null);
      const webuiPending = nextPendingWebuiRestart(
        pendingWebuiRestart,
        next.restartRequired,
        changes,
      );
      setPendingWebuiRestart(webuiPending);
      if (next.restartRequired) {
        message.success(
          webuiChanged && webuiPending
            ? '配置已保存；需重启 daemon 后生效（WebUI 配置变更，重启后需按新地址/新 token 重新登录）'
            : '配置已保存；需重启 daemon 后生效',
        );
      } else {
        message.success('配置已保存');
      }
      if (providerChanged) void loadModels(true, false);
    } catch (error) {
      const detail = describeError(error);
      setSaveError(detail);
      message.error('保存失败，请查看错误详情');
    } finally {
      if (!disposedRef.current) setSaving(false);
    }
  };

  const waitForRestartReconnect = async () => {
    setRestartAction('reconnect');
    for (let attempt = 0; attempt < 60; attempt += 1) {
      await sleep(1500);
      if (disposedRef.current) return;
      try {
        await backend.getRuntimeStatus();
        if (disposedRef.current) return;
        const refreshed = await fetchSettings();
        if (disposedRef.current) return;
        if (!refreshed) continue;
        const result = reconnectResult(refreshed);
        setRestartAction(null);
        if (result.kind === 'pending') {
          message.warning(result.message);
          return;
        }
        setPendingWebuiRestart(false);
        message.success(result.message);
        void loadModels(true);
        return;
      } catch (error) {
        if (disposedRef.current) return;
        if (error instanceof AuthRequiredError) {
          setRestartAction(null);
          message.warning('登录状态已失效，请重新登录');
          return;
        }
        // daemon still restarting; keep polling until it answers again
      }
    }
    if (disposedRef.current) return;
    setRestartAction(null);
    message.error(RESTART_TIMEOUT_MESSAGE);
  };

  const handleQuickRestart = () => {
    if (restartAction) return;
    const webuiPending = pendingWebuiRestart;
    modal.confirm({
      title: '立即重启 daemon？',
      content: restartConfirmContent({
        unsavedCount: pendingCount,
        webuiRestartPending: webuiPending,
      }),
      okText: '立即重启',
      cancelText: '稍后',
      centered: true,
      zIndex: 1200,
      onOk: async () => {
        setRestartAction('restart');
        let started = false;
        try {
          const result = await backend.restartRuntime(false);
          if (disposedRef.current) return;
          if (!result.started) {
            message.warning(restartBusyMessage(result.message));
            return;
          }
          started = true;
          message.info(result.message || '正在重启 daemon…');
          if (webuiPending) {
            setRestartAction('manual');
            message.warning(WEBUI_RESTART_MANUAL_MESSAGE);
            return;
          }
          void waitForRestartReconnect();
        } catch (error) {
          message.error(`重启失败：${describeError(error)}`);
        } finally {
          if (!started && !disposedRef.current) setRestartAction(null);
        }
      },
    });
  };

  const handleResetDraft = () => {
    if (restartAction !== null) return;
    setDraft({});
    setClearSecrets([]);
    const pricing = settings?.fields.find((field) => field.kind === 'pricing');
    setPricingDraft(pricing && settings ? pricingEntriesForSettings(settings) : null);
    setSaveError(null);
    if (externalStale) {
      setExternalStale(false);
      void loadSettings();
    }
  };

  const handlePruneUnused = () => {
    if (!settings || pruning || restartAction !== null) return;
    const keys = settings.unusedKeys;
    if (keys.length === 0) return;
    modal.confirm({
      title: '清空无用配置项',
      content: (
        <Flex vertical gap={8}>
          <Typography.Text>
            以下 {keys.length} 项当前版本已不再读取，将从 config.json 中删除：
          </Typography.Text>
          <div className="settings-unused-list">
            {keys.map((key) => (
              <Typography.Text key={key} code style={{ fontSize: 12 }}>
                {key}
              </Typography.Text>
            ))}
          </div>
        </Flex>
      ),
      okText: '清空',
      cancelText: '取消',
      okButtonProps: { danger: true },
      centered: true,
      onOk: async () => {
        if (restartAction !== null) return;
        setPruning(true);
        try {
          const next = await backend.pruneSettings();
          if (disposedRef.current) return;
          settingsRef.current = next;
          setSettings(next);
          setPendingWebuiRestart((pending) => (next.restartRequired ? pending : false));
          message.success('已清空无用配置项');
        } catch (error) {
          message.error(`清空失败：${describeError(error)}`);
        } finally {
          if (!disposedRef.current) setPruning(false);
        }
      },
    });
  };

  const scrollToGroup = (id: string) => {
    setActiveGroupId(id);
    document
      .getElementById(`settings-group-${id}`)
      ?.scrollIntoView({ behavior: 'smooth', block: 'start' });
  };

  const renderModelControl = (field: SettingsField) => {
    const current = draft[field.key] ?? field.value;
    const options = models.map((model) => ({ value: model, label: model }));
    if (current && !models.includes(current)) {
      options.unshift({
        value: current,
        label: `${current}（当前配置，不在 /models 列表中）`,
      });
    }
    const placeholder =
      field.key === 'model'
        ? modelsLoading
          ? '正在从提供商 /models 获取…'
          : '从提供商 /models 选择模型'
        : field.nullable
          ? '留空则沿用默认模型'
          : '从提供商 /models 选择模型';
    return (
      <Flex vertical gap={6} style={{ width: '100%', maxWidth: 420 }}>
        <Flex align="center" gap={8}>
          <Select
            aria-label={field.label}
            value={current || undefined}
            options={options}
            placeholder={placeholder}
            allowClear={field.nullable}
            disabled={restartLocked}
            showSearch
            optionFilterProp="value"
            style={{ flex: 1, minWidth: 0 }}
            notFoundContent={modelsLoading ? <Spin size="small" /> : '没有匹配的模型'}
            onChange={(value) => setFieldValue(field, value == null ? '' : String(value))}
          />
          <Tooltip title="从提供商 /models 刷新模型列表">
            <Button
              icon={<ReloadOutlined />}
              loading={modelsLoading}
              disabled={restartLocked}
              aria-label="从提供商 /models 刷新模型列表"
              onClick={() => void loadModels(true)}
            />
          </Tooltip>
        </Flex>
        {field.key === 'model' && (
          <Typography.Text
            type={modelsError ? 'warning' : 'secondary'}
            style={{ fontSize: 12 }}
          >
            {modelsLoading
              ? '正在从提供商 /models 刷新模型列表…'
              : modelsError
                ? `从提供商 /models 获取失败：${modelsError}${models.length > 0 ? '（已保留上次列表）' : ''}`
                : models.length > 0
                  ? `来自提供商 /models，共 ${models.length} 个模型`
                  : '尚未获取提供商 /models 模型列表'}
          </Typography.Text>
        )}
      </Flex>
    );
  };

  const renderFieldControl = (field: SettingsField) => {
    if (
      field.key === 'model' ||
      field.key === 'vision_model' ||
      field.key === 'compression_model'
    ) {
      return renderModelControl(field);
    }
    if (field.kind === 'bool') {
      const current = draft[field.key] ?? field.value;
      return (
        <Flex align="center" gap={8}>
          <Switch
            checked={current === 'true'}
            aria-label={field.label}
            disabled={restartLocked}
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
          disabled={restartLocked}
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
            disabled={restartLocked}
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
                  disabled={restartLocked}
                  style={{ padding: 0 }}
                  onClick={() => {
                    if (restartAction !== null) return;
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
                  disabled={restartLocked}
                  style={{ padding: 0 }}
                  onClick={() => {
                    if (restartAction !== null) return;
                    setClearSecrets((prev) => prev.filter((key) => key !== field.key));
                  }}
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
          disabled={restartLocked}
          inputMode={field.kind === 'int' || field.kind === 'float' ? 'decimal' : undefined}
          placeholder={field.kind === 'list' ? '用逗号分隔' : undefined}
          status={issue ? 'error' : undefined}
          style={{ width: '100%', maxWidth: 320 }}
          onChange={(event) => setFieldValue(field, event.target.value)}
        />
        {issue && field.key in draft && (
          <Typography.Text type="danger" style={{ fontSize: 12 }}>
            {issue}
          </Typography.Text>
        )}
      </Flex>
    );
  };

  return (
    <MotionFlex
      vertical
      gap={14}
      className="settings-view"
      key={settings ? 'ready' : 'loading'}
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      transition={FADE_IN_TRANSITION}
    >
      <div className="settings-view-header">
        <div>
          <Typography.Title level={2} className="settings-view-title">
            通用设置
          </Typography.Title>
          <Typography.Text type="secondary">
            编辑 config.json 中的全局配置；环境变量优先于配置文件，保存后需重启 daemon。
          </Typography.Text>
        </div>
      </div>

      {settings?.restartRequired && (
        <Alert
          type="warning"
          showIcon
          title="配置已修改，重启 daemon 后生效"
          description={restartBannerDescription(restartAction, pendingWebuiRestart)}
          action={
            <Space size={8} wrap>
              <Button
                size="small"
                type="primary"
                danger
                icon={<PoweroffOutlined />}
                loading={restartAction !== null}
                disabled={restartAction !== null}
                onClick={handleQuickRestart}
              >
                {restartAction === 'reconnect'
                  ? '正在重启…'
                  : restartAction !== null
                    ? '重启中…'
                    : '立即重启'}
              </Button>
              <Button size="small" disabled={restartAction !== null} onClick={onOpenRuntime}>
                前往运行与维护
              </Button>
            </Space>
          }
        />
      )}

      {restartAction === 'reconnect' && (
        <Alert
          type="info"
          showIcon
          icon={<Spin size="small" />}
          title="daemon 正在重启，等待重新连接…"
          description={reconnectProgressDescription(pendingWebuiRestart)}
        />
      )}

      {restartAction === 'manual' && (
        <Alert
          type="warning"
          showIcon
          title="WebUI 配置变更即将生效"
          description={WEBUI_RESTART_MANUAL_MESSAGE}
        />
      )}

      {externalStale && (
        <Alert
          type="warning"
          showIcon
          title="技能管理已更新自动加载配置"
          description="当前页面的数据已过期；重新加载会放弃本页尚未保存的修改。"
          action={
            <Button
              size="small"
              disabled={restartLocked}
              onClick={() => {
                if (restartAction !== null) return;
                setExternalStale(false);
                void loadSettings();
              }}
            >
              重新加载
            </Button>
          }
        />
      )}

      {settings && settings.unusedKeys.length > 0 && (
        <Alert
          type="warning"
          showIcon
          title={`发现 ${settings.unusedKeys.length} 个无用配置项`}
          description={
            <Flex vertical gap={6}>
              <Typography.Text type="secondary" style={{ fontSize: 12.5 }}>
                这些配置项来自旧版本，当前版本已不再读取；清理后会从 config.json 中删除。
              </Typography.Text>
              <div className="settings-unused-list">
                {settings.unusedKeys.map((key) => (
                  <Typography.Text key={key} code style={{ fontSize: 12 }}>
                    {key}
                  </Typography.Text>
                ))}
              </div>
            </Flex>
          }
          action={
            <Button
              size="small"
              danger
              loading={pruning}
              disabled={restartLocked}
              onClick={handlePruneUnused}
            >
              清空无用配置项
            </Button>
          }
        />
      )}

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
              disabled={restartLocked}
              onClick={() => void loadSettings()}
            >
              重试
            </Button>
          }
        />
      ) : !settings && settingsLoading ? (
        <UiSettingsSkeleton />
      ) : settings ? (
        <>
          {settingsError && (
            <Alert
              type="error"
              showIcon
              title="重新读取配置失败"
              description={settingsError}
              action={
                <Button
                  size="small"
                  disabled={restartLocked}
                  onClick={() => void loadSettings()}
                >
                  重试
                </Button>
              }
            />
          )}
          <div className="settings-toolbar">
            <Flex align="center" justify="space-between" gap={12} wrap="wrap">
              <Input
                allowClear
                prefix={<SearchOutlined aria-hidden="true" />}
                aria-label="搜索设置项"
                placeholder="搜索设置项：名称、键名或说明"
                value={search}
                onChange={(event) => setSearch(event.target.value)}
                style={{ flex: '1 1 240px', maxWidth: 420 }}
              />
              <Space size={8} wrap>
                <Tag color={pendingCount > 0 ? 'blue' : 'default'} style={{ margin: 0 }}>
                  {pendingCount} 项待保存
                </Tag>
                <Tooltip title="重新读取配置并从 /models 刷新模型列表">
                  <Button
                    icon={<ReloadOutlined />}
                    loading={settingsLoading || modelsLoading}
                    disabled={restartLocked}
                    aria-label="刷新全部"
                    onClick={requestReloadAll}
                  />
                </Tooltip>
                <Button
                  icon={<RollbackOutlined />}
                  disabled={pendingCount === 0 || saving || restartLocked}
                  onClick={handleResetDraft}
                >
                  放弃更改
                </Button>
                <Button
                  type="primary"
                  icon={<SaveOutlined />}
                  loading={saving}
                  disabled={pendingCount === 0 || restartLocked}
                  onClick={() => void handleSave()}
                >
                  保存配置
                </Button>
              </Space>
            </Flex>
            <Flex align="center" justify="space-between" gap={10} wrap="wrap" className="settings-scope-row">
              <Segmented
                aria-label="设置范围"
                value={scope}
                onChange={(value) => handleScopeChange(value as SettingsScope)}
                options={[
                  { value: 'basic', label: `基础 ${basicCount}` },
                  { value: 'advanced', label: `高级 ${advancedCount}` },
                ]}
              />
              <span className="settings-scope-hint">
                {query
                  ? '搜索覆盖基础与高级设置'
                  : scope === 'basic'
                    ? '默认只显示日常设置；压缩、缓存、计费、嵌入等调优项收在「高级」。'
                    : '高级调优：压缩、缓存、计费、嵌入与重试策略等，修改前请确认理解后果。'}
              </span>
              {hiddenPending > 0 && (
                <span className="settings-hidden-pending">
                  {scope === 'basic' ? '高级' : '基础'}设置还有 {hiddenPending} 项待保存
                </span>
              )}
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
            配置文件：
            <Typography.Text code copyable style={{ fontSize: 12 }}>
              {settings.configPath}
            </Typography.Text>
            。标记“被环境变量覆盖”的项修改后不会立即生效。
          </Typography.Text>
          {visibleGroups.length === 0 ? (
            <UiEmptyState
              icon={<SearchOutlined />}
              title="没有匹配的设置项"
              description={`没有找到与“${search.trim()}”匹配的设置。`}
              actions={
                <Button onClick={() => setSearch('')}>清空搜索</Button>
              }
            />
          ) : (
            <>
              <div className="settings-group-chips" role="navigation" aria-label="设置分组">
                {visibleGroups.map(({ group }) => {
                  const pending = pendingForGroup(group);
                  return (
                    <button
                      key={group.id}
                      type="button"
                      className={`settings-group-chip${activeGroupId === group.id ? ' is-active' : ''}`}
                      aria-current={activeGroupId === group.id ? 'true' : undefined}
                      onClick={() => scrollToGroup(group.id)}
                      title={group.description}
                    >
                      <span>{group.title}</span>
                      {pending > 0 && <span className="settings-chip-pending">{pending}</span>}
                    </button>
                  );
                })}
              </div>
              <div
                className={`settings-sections${restartLocked ? ' is-locked' : ''}`}
                ref={sectionsRef}
                aria-busy={restartLocked || undefined}
              >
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
                          <Typography.Text
                            type="secondary"
                            style={{ fontSize: 12, fontWeight: 400 }}
                          >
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
                                <Flex vertical gap={3} style={{ flex: '1 1 300px', minWidth: 0 }}>
                                  <Flex align="center" gap={6} wrap="wrap">
                                    <Typography.Text strong className="settings-field-label">
                                      {field.label}
                                    </Typography.Text>
                                    <Typography.Text
                                      code
                                      type="secondary"
                                      className="settings-field-key"
                                    >
                                      {field.key}
                                    </Typography.Text>
                                    {query && isAdvancedField(field) && (
                                      <Tag style={{ margin: 0 }}>高级</Tag>
                                    )}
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
                                  <Typography.Text
                                    type="secondary"
                                    className="settings-field-desc"
                                  >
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
                                    {field.defaultValue != null && field.kind !== 'pricing' && (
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
                                        className="settings-reset-btn"
                                        disabled={restartLocked}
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
                                    disabled={restartLocked}
                                    onChange={(entries) => {
                                      if (restartAction !== null) return;
                                      setPricingDraft(entries);
                                    }}
                                  />
                                  {pricingDirty && pricingIssue && (
                                    <Typography.Text type="danger" style={{ fontSize: 12 }}>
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
            </>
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
    </MotionFlex>
  );
}
