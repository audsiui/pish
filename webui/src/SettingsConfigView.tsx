import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import {
  Alert,
  App as AntdApp,
  Button,
  Card,
  Flex,
  Input,
  Segmented,
  Space,
  Spin,
  Tag,
  Tooltip,
  Typography,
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
import { FADE_IN_TRANSITION, scrollBehavior } from './motionUi';
import { MotionFlex } from './MotionFlex';
import { UiEmptyState, UiSettingsSkeleton } from './UiPrimitives';
import { PricingEditor } from './PricingEditor';
import { SettingsFieldControl } from './SettingsFieldControl';
import { useModels } from './hooks/useModels';
import { useResource } from './hooks/useResource';
import {
  getRestartState,
  isRestartInProgress,
  setWebuiPending,
  trySetRestartAction,
  useRestartState,
} from './restartStore';
import { notifySettingsChanged, subscribeSettingsChanged } from './settingsEvents';
import {
  canonicalPricing,
  convertScalar,
  findPricingField,
  isAdvancedField,
  isModelUsageField,
  isPricingKey,
  pricingEntriesForSettings,
  pricingPayload,
  settingsFieldId,
} from './settingsConfigModel';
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
} from './settingsRestart';
import { sleep } from './utils/async';
import { describeError, prefixedError } from './utils/errors';
import { UI_TEXT } from './messages';
import type {
  SettingsField,
  SettingsGroup,
  SettingsPricingEntry,
  SettingsSnapshot,
} from './types';

type SettingsScope = 'basic' | 'advanced';
export type SettingsConfigMode = 'general' | 'model';

export interface SettingsOverviewActions {
  onOpenPricing: () => void;
  onEditPricingModel: (model: string) => void;
  pricingDisabled: boolean;
}

export function SettingsConfigView({
  backend,
  onOpenRuntime,
  mode = 'general',
  renderOverview,
  headerExtra,
  overviewOnly = false,
}: {
  backend: GatewayBackend;
  onOpenRuntime: () => void;
  mode?: SettingsConfigMode;
  renderOverview?: (actions: SettingsOverviewActions) => ReactNode;
  headerExtra?: ReactNode;
  overviewOnly?: boolean;
}) {
  const { message, modal } = AntdApp.useApp();
  const isModelMode = mode === 'model';
  const [search, setSearch] = useState('');
  const [scope, setScope] = useState<SettingsScope>('basic');
  const [activeGroupId, setActiveGroupId] = useState<string | null>(null);
  const sectionsRef = useRef<HTMLDivElement | null>(null);
  const toolbarRef = useRef<HTMLDivElement | null>(null);
  const [draft, setDraft] = useState<Record<string, string>>({});
  const [clearSecrets, setClearSecrets] = useState<string[]>([]);
  const [pricingDraft, setPricingDraft] = useState<SettingsPricingEntry[] | null>(null);
  const [saving, setSaving] = useState(false);
  const [pruning, setPruning] = useState(false);
  const [saveError, setSaveError] = useState<{
    kind: 'validation' | 'save';
    message: string;
  } | null>(null);
  const [invalidField, setInvalidField] = useState<{
    key: string;
    message: string;
  } | null>(null);
  const [externalStale, setExternalStale] = useState(false);
  const restartState = useRestartState();
  const restartAction = restartState.action;
  const pendingWebuiRestart = restartState.webuiPending;
  const restartLocked = restartAction !== null;
  const settingsRef = useRef<SettingsSnapshot | null>(null);
  const ignoreOwnNotifyRef = useRef(false);
  const saveSnapshotRef = useRef<{
    draft: Record<string, string>;
    clearSecrets: string[];
    pricingDraft: SettingsPricingEntry[] | null;
  } | null>(null);

  const applyLoadedSettings = useCallback((next: SettingsSnapshot) => {
    const previous = settingsRef.current;
    settingsRef.current = next;
    setSaveError(null);
    setInvalidField(null);
    setExternalStale(false);
    setDraft({});
    setClearSecrets([]);
    const pricingField = findPricingField(next);
    setPricingDraft(pricingField ? pricingEntriesForSettings(next) : null);
    if (!next.restartRequired) {
      setWebuiPending(false);
    } else {
      setWebuiPending(
        getRestartState().webuiPending || snapshotChangedWebuiRestartKeys(previous, next),
      );
    }
  }, []);

  const settingsResource = useResource<SettingsSnapshot>(
    () => backend.getSettings(),
    'config-settings',
    {
      onSuccess: applyLoadedSettings,
      ignoreError: (error) => error instanceof AuthRequiredError,
    },
  );
  const {
    data: settings,
    setData: setSettings,
    loading: settingsLoading,
    error: settingsError,
    reload: reloadSettings,
    isDisposed,
  } = settingsResource;

  const loadSettings = useCallback(async () => {
    if (getRestartState().action !== null) return;
    await reloadSettings();
  }, [reloadSettings]);

  const {
    models,
    loading: modelsLoading,
    error: modelsError,
    refreshWith: refreshModelsWith,
  } = useModels(backend);

  const refreshModels = useCallback(
    async (refresh = true, useDraftProvider = true) => {
      const apiBase = useDraftProvider ? draft.api_base?.trim() : undefined;
      const apiKey = useDraftProvider ? draft.api_key?.trim() : undefined;
      await refreshModelsWith({ refresh, apiBase, apiKey });
    },
    [draft.api_base, draft.api_key, refreshModelsWith],
  );

  const clearFieldFeedback = () => {
    setSaveError(null);
    setInvalidField(null);
  };

  // While a save request is in flight, the persisted baseline is the value
  // that was just submitted, not the stale snapshot rendered from `settings`.
  // Comparing against it lets a user revert an in-flight field to the old
  // value without the draft entry being dropped as "unchanged".
  const pendingBaselineValue = (field: SettingsField): string => {
    const snapshot = saveSnapshotRef.current;
    if (snapshot) {
      if (Object.prototype.hasOwnProperty.call(snapshot.draft, field.key)) {
        return snapshot.draft[field.key] ?? field.value;
      }
      if (snapshot.clearSecrets.includes(field.key)) return '';
    }
    return field.value;
  };

  const setFieldValue = (field: SettingsField, value: string) => {
    if (restartAction !== null) return;
    clearFieldFeedback();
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
      if (value === pendingBaselineValue(field)) delete next[field.key];
      else next[field.key] = value;
      return next;
    });
  };

  const resetToDefault = (field: SettingsField) => {
    if (restartAction !== null || field.defaultValue == null) return;
    clearFieldFeedback();
    setDraft((prev) => {
      const next = { ...prev };
      if (field.defaultValue === pendingBaselineValue(field)) delete next[field.key];
      else next[field.key] = field.defaultValue!;
      return next;
    });
  };

  const pricingField = findPricingField(settings);
  const pricingOriginal = settings ? pricingEntriesForSettings(settings) : [];
  const pricingDirty =
    pricingDraft !== null &&
    Boolean(pricingField) &&
    canonicalPricing(pricingDraft) !== canonicalPricing(pricingOriginal);
  const pricingIssue =
    pricingDraft !== null && pricingDirty ? pricingPayload(pricingDraft).error : undefined;
  const pricingSuggestions = useMemo(() => {
    const currentModel = settings?.fields.find((field) => field.key === 'model')?.value.trim();
    return Array.from(new Set([...(currentModel ? [currentModel] : []), ...models]));
  }, [settings, models]);

  const configStateRef = useRef({ draft, clearSecrets, pricingDirty, restartAction });
  useEffect(() => {
    configStateRef.current = { draft, clearSecrets, pricingDirty, restartAction };
  });

  useEffect(
    () =>
      subscribeSettingsChanged(() => {
        if (ignoreOwnNotifyRef.current) {
          ignoreOwnNotifyRef.current = false;
          return;
        }
        if (isDisposed()) return;
        const current = configStateRef.current;
        if (current.restartAction !== null) return;
        const dirty =
          Object.keys(current.draft).length +
            current.clearSecrets.length +
            (current.pricingDirty ? 1 : 0) >
          0;
        if (!dirty) void loadSettings();
        else setExternalStale(true);
      }),
    [isDisposed, loadSettings],
  );

  const groups = useMemo(() => {
    const map = new Map<string, SettingsField[]>();
    for (const field of settings?.fields ?? []) {
      if (isModelUsageField(field) !== isModelMode) continue;
      const list = map.get(field.group) ?? [];
      list.push(field);
      map.set(field.group, list);
    }
    return (settings?.groups ?? [])
      .map((group) => ({ group, fields: map.get(group.id) ?? [] }))
      .filter((entry) => entry.fields.length > 0);
  }, [settings, isModelMode]);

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
        if (isModelMode) return true;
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
  const hiddenPending =
    isModelMode || query ? 0 : pendingForScope(scope === 'basic' ? 'advanced' : 'basic');
  const hasSettings = settings !== null;

  useUnsavedChangesGuard(pendingCount > 0);

  useEffect(() => {
    const toolbar = toolbarRef.current;
    const sections = sectionsRef.current;
    if (!toolbar || !sections) return;
    const update = () => {
      const height = Math.ceil(toolbar.getBoundingClientRect().height);
      sections.style.setProperty('--settings-toolbar-offset', `${height}px`);
    };
    update();
    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined') {
      observer = new ResizeObserver(update);
      observer.observe(toolbar);
    }
    window.addEventListener('resize', update);
    return () => {
      observer?.disconnect();
      window.removeEventListener('resize', update);
    };
  }, [hasSettings, visibleGroupKey, settingsError]);

  useEffect(() => {
    const scroller = sectionsRef.current?.closest('.settings-main') as HTMLElement | null;
    if (!scroller) return;
    let frame = 0;
    const updateActive = () => {
      frame = 0;
      const sectionEls = Array.from(scroller.querySelectorAll<HTMLElement>('.settings-section'));
      if (sectionEls.length === 0) {
        setActiveGroupId(null);
        return;
      }
      const scrollerTop = scroller.getBoundingClientRect().top;
      const styleRoot = sectionsRef.current ?? scroller;
      const toolbarSticky = toolbarRef.current
        ? getComputedStyle(toolbarRef.current).position === 'sticky'
        : true;
      const toolbarOffset = toolbarSticky
        ? parseFloat(getComputedStyle(styleRoot).getPropertyValue('--settings-toolbar-offset')) ||
          64
        : 0;
      const threshold = toolbarOffset + 40;
      let current = sectionEls[0].id;
      for (const section of sectionEls) {
        if (section.getBoundingClientRect().top - scrollerTop <= threshold) current = section.id;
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
        content: `重新读取会放弃尚未保存的 ${pendingCount} 项配置修改，并从 /models 刷新模型列表。`,
        okText: '重新读取',
        cancelText: '继续编辑',
        okButtonProps: { danger: true },
        centered: true,
        zIndex: 1200,
        onOk: () => {
          if (getRestartState().action !== null) return;
          void loadSettings();
          void refreshModels(true, false);
        },
      });
      return;
    }
    void loadSettings();
    void refreshModels(true, false);
  };

  const focusFirstInvalidField = (key: string, field: SettingsField | undefined) => {
    if (query) setSearch('');
    if (field) {
      if (isAdvancedField(field) && scope === 'basic') setScope('advanced');
      else if (!isAdvancedField(field) && scope === 'advanced') setScope('basic');
    }
    let attempts = 0;
    const tryFocus = () => {
      const containers = Array.from(
        sectionsRef.current?.querySelectorAll<HTMLElement>(
          `[data-settings-field="${CSS.escape(key)}"]`,
        ) ?? [],
      );
      const container = containers[containers.length - 1];
      if (!container) {
        // Clearing the search or scope switch can take more than a couple of
        // frames to commit; retry briefly instead of dropping focus silently.
        attempts += 1;
        if (attempts < 12) window.requestAnimationFrame(tryFocus);
        return;
      }
      const reduceMotion =
        window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false;
      container.scrollIntoView({
        behavior: reduceMotion ? 'auto' : 'smooth',
        block: 'center',
      });
      const control = container.querySelector<HTMLElement>(
        '.settings-field-control input, .settings-field-control textarea, .settings-field-control button, .settings-field-control .ant-select-input, .pricing-card input, input, textarea',
      );
      control?.focus({ preventScroll: true });
    };
    window.requestAnimationFrame(() => window.requestAnimationFrame(tryFocus));
  };

  const handleSave = async () => {
    if (!settings || saving || pendingCount === 0 || restartAction !== null) return;
    const changes: Record<string, unknown> = {};
    const errors: Array<{ key: string; message: string }> = [];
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
        errors.push({ key, message: converted.error });
        continue;
      }
      changes[key] = converted.value;
    }
    if (pricingDirty && pricingDraft) {
      const converted = pricingPayload(pricingDraft);
      if (converted.error) {
        errors.push({
          key: pricingField?.key ?? 'pricing',
          message: converted.error,
        });
      } else changes.pricing = converted.value;
    }
    if (errors.length > 0) {
      const first = errors[0]!;
      setSaveError({
        kind: 'validation',
        message: errors.map((item) => item.message).join('；'),
      });
      setInvalidField(first);
      focusFirstInvalidField(
        first.key,
        fieldByKey.get(first.key) ?? (isPricingKey(first.key, settings) ? pricingField : undefined),
      );
      return;
    }
    if (Object.keys(changes).length === 0) return;
    const submittedDraft = { ...draft };
    const submittedClearSecrets = [...clearSecrets];
    // Snapshot what we are about to persist so newer edits made while the
    // request is in flight are not wiped out when the response arrives.
    const submittedPricingDraft = pricingDraft
      ? pricingDraft.map((entry) => ({ ...entry }))
      : null;
    setSaving(true);
    setSaveError(null);
    setInvalidField(null);
    saveSnapshotRef.current = {
      draft: submittedDraft,
      clearSecrets: submittedClearSecrets,
      pricingDraft: submittedPricingDraft,
    };
    const providerChanged = 'api_base' in changes || 'api_key' in changes;
    const webuiChanged = hasWebuiRestartKeys(changes);
    try {
      const next = await backend.updateSettings(changes);
      if (isDisposed()) return;
      settingsRef.current = next;
      setSettings(next);
      setExternalStale(false);
      setDraft((prev) => {
        const nextDraft = { ...prev };
        let changed = false;
        for (const [key, value] of Object.entries(submittedDraft)) {
          if (nextDraft[key] === value) {
            delete nextDraft[key];
            changed = true;
          }
        }
        return changed ? nextDraft : prev;
      });
      setClearSecrets((prev) => {
        if (submittedClearSecrets.length === 0) return prev;
        const submitted = new Set(submittedClearSecrets);
        const nextClear = prev.filter((key) => !submitted.has(key));
        return nextClear.length === prev.length ? prev : nextClear;
      });
      const nextPricing = findPricingField(next);
      const nextPricingEntries = nextPricing ? pricingEntriesForSettings(next) : null;
      setPricingDraft((prev) => {
        if (
          prev !== null &&
          submittedPricingDraft !== null &&
          canonicalPricing(prev) !== canonicalPricing(submittedPricingDraft)
        ) {
          return prev;
        }
        return nextPricingEntries;
      });
      ignoreOwnNotifyRef.current = true;
      notifySettingsChanged();
      const webuiPending = nextPendingWebuiRestart(
        getRestartState().webuiPending,
        next.restartRequired,
        changes,
      );
      setWebuiPending(webuiPending);
      if (next.restartRequired) {
        message.success(
          webuiChanged && webuiPending
            ? '配置已保存；需重启 daemon 后生效（WebUI 配置变更，重启后需按新地址/新 token 重新登录）'
            : '配置已保存；需重启 daemon 后生效',
        );
      } else {
        message.success('配置已保存');
      }
      if (providerChanged) void refreshModels(true, false);
    } catch (error) {
      const detail = describeError(error);
      setSaveError({ kind: 'save', message: detail });
      setInvalidField(null);
      // The failed save left the persisted values untouched, so an in-flight
      // edit back to the old value is no longer a pending change.
      setDraft((prev) => {
        let nextDraft: Record<string, string> | null = null;
        for (const [key, value] of Object.entries(prev)) {
          const field = settings.fields.find((item) => item.key === key);
          if (field && !field.secret && value === field.value) {
            nextDraft ??= { ...prev };
            delete nextDraft[key];
          }
        }
        return nextDraft ?? prev;
      });
      message.error('保存失败，请查看错误详情');
    } finally {
      saveSnapshotRef.current = null;
      if (!isDisposed()) setSaving(false);
    }
  };

  const waitForRestartReconnect = async () => {
    trySetRestartAction('reconnect', 'config');
    for (let attempt = 0; attempt < 60; attempt += 1) {
      await sleep(1500);
      if (isDisposed()) return;
      try {
        await backend.getRuntimeStatus();
        if (isDisposed()) return;
        const refreshed = await reloadSettings({ quiet: true });
        if (isDisposed()) return;
        if (refreshed.status !== 'ok') continue;
        const result = reconnectResult(refreshed.data);
        trySetRestartAction(null, 'config');
        if (result.kind === 'pending') {
          message.warning(result.message);
          return;
        }
        setWebuiPending(false);
        message.success(result.message);
        void refreshModels(true, false);
        return;
      } catch (error) {
        if (isDisposed()) return;
        if (error instanceof AuthRequiredError) {
          trySetRestartAction(null, 'config');
          message.warning('登录状态已失效，请重新登录');
          return;
        }
        // daemon still restarting; keep polling until it answers again
      }
    }
    if (isDisposed()) return;
    trySetRestartAction(null, 'config');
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
        if (isRestartInProgress(getRestartState().action)) return;
        if (!trySetRestartAction('restart', 'config')) return;
        let started = false;
        try {
          const result = await backend.restartRuntime(false);
          if (isDisposed()) return;
          if (!result.started) {
            message.warning(restartBusyMessage(result.message));
            return;
          }
          started = true;
          message.info(result.message || '正在重启 daemon…');
          if (webuiPending) {
            trySetRestartAction('manual', 'config');
            message.warning(WEBUI_RESTART_MANUAL_MESSAGE);
            return;
          }
          void waitForRestartReconnect();
        } catch (error) {
          message.error(prefixedError('重启失败', error));
        } finally {
          if (!started) trySetRestartAction(null, 'config');
        }
      },
    });
  };

  const handleResetDraft = () => {
    if (restartAction !== null) return;
    setDraft({});
    setClearSecrets([]);
    const pricing = findPricingField(settings ?? null);
    setPricingDraft(pricing && settings ? pricingEntriesForSettings(settings) : null);
    clearFieldFeedback();
    if (externalStale) {
      setExternalStale(false);
      void loadSettings();
      void refreshModels(true, false);
    }
  };

  const requestResetDraft = () => {
    if (restartAction !== null || saving || pendingCount === 0) return;
    modal.confirm({
      title: '放弃未保存的修改？',
      content: `将撤销 ${pendingCount} 项尚未保存的配置修改。`,
      okText: '放弃更改',
      cancelText: '继续编辑',
      okButtonProps: { danger: true },
      centered: true,
      zIndex: 1200,
      onOk: handleResetDraft,
    });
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
              <Typography.Text key={key} code className="ui-text-meta">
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
          if (isDisposed()) return;
          settingsRef.current = next;
          setSettings(next);
          if (!next.restartRequired) setWebuiPending(false);
          ignoreOwnNotifyRef.current = true;
          notifySettingsChanged();
          message.success('已清空无用配置项');
        } catch (error) {
          message.error(prefixedError('清空失败', error));
        } finally {
          if (!isDisposed()) setPruning(false);
        }
      },
    });
  };

  const scrollToGroup = (id: string) => {
    setActiveGroupId(id);
    const target = document.getElementById(`settings-group-${id}`);
    if (!target) return;
    // Move keyboard focus with the scroll so the next Tab lands inside the
    // selected group instead of continuing along the chip row.
    target.focus({ preventScroll: true });
    target.scrollIntoView({ behavior: scrollBehavior(), block: 'start' });
  };

  const handleOpenPricing = () => {
    scrollToGroup('pricing');
  };

  const handleEditPricingModel = (model: string) => {
    if (restartAction !== null || !pricingField) return;
    const target = model.trim();
    if (!target) return;
    clearFieldFeedback();
    setPricingDraft((prev) => {
      const entries = prev ?? [];
      if (entries.some((entry) => entry.model.trim() === target)) return entries;
      return [
        ...entries,
        {
          model: target,
          inputPerMillion: '0',
          outputPerMillion: '0',
          cachedInputPerMillion: '0',
        },
      ];
    });
    scrollToGroup('pricing');
    window.requestAnimationFrame(() => {
      window.requestAnimationFrame(() => {
        const cards = Array.from(
          document.querySelectorAll<HTMLElement>('#settings-group-pricing .pricing-card'),
        );
        const card =
          cards.find(
            (item) =>
              (item.querySelector<HTMLInputElement>('input[aria-label="模型名"]')?.value ?? '') ===
              target,
          ) ?? cards[cards.length - 1];
        card?.querySelector<HTMLInputElement>('.pricing-input input')?.focus({
          preventScroll: true,
        });
      });
    });
  };

  const overview = renderOverview?.({
    onOpenPricing: handleOpenPricing,
    onEditPricingModel: handleEditPricingModel,
    pricingDisabled: restartLocked || !pricingField || pricingDraft === null,
  });

  return (
    <MotionFlex
      vertical
      gap={14}
      className={`settings-view${overviewOnly ? ' is-overview-only' : ''}`}
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      transition={FADE_IN_TRANSITION}
    >
      <div className="settings-view-header">
        <div>
          <Typography.Title level={2} className="settings-view-title">
            {isModelMode ? '模型与用量' : '通用设置'}
          </Typography.Title>
          <Typography.Text type="secondary" className="settings-view-desc">
            {isModelMode
              ? '配置默认模型、上下文参数与模型计费，并查看全局用量统计；保存后需重启 daemon 生效。'
              : '编辑 config.json 中的全局配置；环境变量优先于配置文件，保存后需重启 daemon。'}
          </Typography.Text>
        </div>
        {headerExtra && <div className="settings-view-header-extra">{headerExtra}</div>}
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
          title="设置已在其他页面更新"
          description="当前页面的数据已过期；重新加载会放弃本页尚未保存的修改。"
          action={
            <Button
              size="small"
              disabled={restartLocked}
              onClick={requestReloadAll}
            >
              重新加载
            </Button>
          }
        />
      )}

      {settings && !isModelMode && settings.unusedKeys.length > 0 && (
        <Alert
          type="warning"
          showIcon
          className="settings-unused-alert"
          title={`发现 ${settings.unusedKeys.length} 个无用配置项`}
          description={
            <span className="settings-unused-summary">
              <span className="settings-unused-note">旧版本遗留，当前不再读取。</span>
              <span className="settings-unused-keys">
                {settings.unusedKeys.slice(0, 3).map((key) => (
                  <Typography.Text key={key} code className="ui-text-meta">
                    {key}
                  </Typography.Text>
                ))}
                {settings.unusedKeys.length > 3 && (
                  <Typography.Text type="secondary" className="ui-text-meta">
                    +{settings.unusedKeys.length - 3}
                  </Typography.Text>
                )}
              </span>
            </span>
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

      {overview}

      <div className="settings-form-region">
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
              {UI_TEXT.retry}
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
                  onClick={requestReloadAll}
                >
                  {UI_TEXT.retry}
                </Button>
              }
            />
          )}
          <div className="settings-toolbar" ref={toolbarRef}>
            <Flex align="center" justify="space-between" gap={12} wrap="wrap">
              <Input
                allowClear
                prefix={<SearchOutlined aria-hidden="true" />}
                aria-label={isModelMode ? '搜索模型设置' : '搜索设置项'}
                placeholder={
                  isModelMode ? '搜索模型参数、模型名或计费项' : '搜索设置项：名称、键名或说明'
                }
                value={search}
                onChange={(event) => setSearch(event.target.value)}
                style={{ flex: '1 1 240px', maxWidth: 420 }}
              />
              <Space size={8} wrap className="settings-toolbar-actions">
                {pendingCount > 0 && (
                  <Tag color="blue" style={{ margin: 0 }}>
                    {pendingCount} 项待保存
                  </Tag>
                )}
                <Tooltip title="重新读取配置并从 /models 刷新模型列表">
                  <Button
                    icon={<ReloadOutlined />}
                    loading={settingsLoading || modelsLoading}
                    disabled={restartLocked}
                    aria-label="刷新全部"
                    onClick={requestReloadAll}
                  />
                </Tooltip>
                <Space className="settings-save-actions" size={6}>
                  <Button
                    icon={<RollbackOutlined />}
                    disabled={pendingCount === 0 || saving || restartLocked}
                    onClick={requestResetDraft}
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
              </Space>
            </Flex>
            {!isModelMode && (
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
                      ? '默认只显示日常设置；压缩、缓存、嵌入与重试策略等调优项收在「高级」。'
                      : '高级调优：压缩、缓存、嵌入与重试策略等，修改前请确认理解后果。'}
                </span>
                {hiddenPending > 0 && (
                  <span className="settings-hidden-pending">
                    {scope === 'basic' ? '高级' : '基础'}设置还有 {hiddenPending} 项待保存
                  </span>
                )}
              </Flex>
            )}
            {saveError && (
              <Alert
                type={saveError.kind === 'validation' ? 'warning' : 'error'}
                showIcon
                closable
                onClose={() => {
                  setSaveError(null);
                  setInvalidField(null);
                }}
                title={saveError.kind === 'validation' ? '配置校验失败' : '保存失败'}
                description={saveError.message}
                style={{ marginTop: 10 }}
              />
            )}
          </div>
          <Typography.Text type="secondary" className="ui-text-meta">
            配置文件：
            <Typography.Text code copyable className="ui-text-meta">
              {settings.configPath}
            </Typography.Text>
            。标注环境变量优先的项需移除环境变量并重启后修改才生效。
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
                    tabIndex={-1}
                    aria-label={`${group.title}设置`}
                  >
                    <Card
                      size="small"
                      title={
                        <Flex vertical gap={2}>
                          <Typography.Text strong>{group.title}</Typography.Text>
                          <Typography.Text
                            type="secondary"
                            className="ui-text-meta"
                            style={{ fontWeight: 400 }}
                          >
                            {group.description}
                          </Typography.Text>
                        </Flex>
                      }
                    >
                      <div className="settings-fields">
                        {fields.map((field) => {
                          const pending = isPending(field);
                          const controlId = settingsFieldId(field.key);
                          const currentValue = field.secret
                            ? (draft[field.key] ?? '')
                            : (draft[field.key] ?? field.value);
                          const pricingInvalid =
                            field.kind === 'pricing' &&
                            invalidField !== null &&
                            isPricingKey(invalidField.key, settings)
                              ? invalidField
                              : null;
                          const defaultResettable =
                            field.defaultValue != null &&
                            field.kind !== 'secret' &&
                            field.kind !== 'pricing' &&
                            currentValue !== field.defaultValue;
                          const isPricing = field.kind === 'pricing';
                          const hasMeta =
                            (field.envVars?.length ?? 0) > 0 ||
                            (field.defaultValue != null && !isPricing);
                          return (
                            <div
                              key={field.key}
                              className="settings-field"
                              data-settings-field={field.key}
                            >
                              <div
                                className={`settings-field-head${isPricing ? ' is-pricing' : ''}`}
                              >
                                <div className="settings-field-info">
                                  <div className="settings-field-title">
                                    <label
                                      className="settings-field-label"
                                      htmlFor={isPricing ? undefined : controlId}
                                    >
                                      {field.label}
                                    </label>
                                    <Typography.Text
                                      code
                                      type="secondary"
                                      className="settings-field-key"
                                    >
                                      {field.key}
                                    </Typography.Text>
                                    {query && isAdvancedField(field) && (
                                      <Tag className="settings-field-tag" style={{ margin: 0 }}>
                                        高级
                                      </Tag>
                                    )}
                                    {pending && (
                                      <Tag
                                        color="blue"
                                        className="settings-field-tag"
                                        style={{ margin: 0 }}
                                      >
                                        待保存
                                      </Tag>
                                    )}
                                  </div>
                                  <Typography.Text
                                    id={`${controlId}-desc`}
                                    type="secondary"
                                    className="settings-field-desc"
                                  >
                                    {field.description}
                                  </Typography.Text>
                                  {!isPricing && invalidField?.key === field.key && (
                                    <Typography.Text
                                      id={`${controlId}-error`}
                                      type="danger"
                                      className="ui-text-meta settings-field-error"
                                    >
                                      {invalidField.message}
                                    </Typography.Text>
                                  )}
                                  {hasMeta && (
                                    <div className="settings-field-meta-row">
                                      <div className="settings-field-meta-list">
                                        {(field.envVars?.length ?? 0) > 0 && (
                                          <Typography.Text
                                            type="secondary"
                                            className="settings-field-meta"
                                          >
                                            环境变量：{(field.envVars ?? []).join(' / ')}
                                          </Typography.Text>
                                        )}
                                        {field.defaultValue != null && !isPricing && (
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
                                      </div>
                                    </div>
                                  )}
                                </div>
                                {!isPricing && (
                                  <div className="settings-field-control">
                                    <div className="settings-field-control-col">
                                      <SettingsFieldControl
                                        field={field}
                                        current={currentValue}
                                        dirty={field.key in draft}
                                        models={models}
                                        modelsLoading={modelsLoading}
                                        modelsError={modelsError}
                                        restartLocked={restartLocked}
                                        invalid={invalidField?.key === field.key}
                                        pendingClear={clearSecrets.includes(field.key)}
                                        onChange={setFieldValue}
                                        onRefreshModels={() => void refreshModels(true, true)}
                                        onClearSecret={(key) => {
                                          if (restartAction !== null) return;
                                          setDraft((prev) => {
                                            const next = { ...prev };
                                            delete next[key];
                                            return next;
                                          });
                                          setClearSecrets((prev) =>
                                            prev.includes(key) ? prev : [...prev, key],
                                          );
                                        }}
                                        onCancelClearSecret={(key) => {
                                          if (restartAction !== null) return;
                                          setClearSecrets((prev) =>
                                            prev.filter((item) => item !== key),
                                          );
                                        }}
                                      />
                                      {defaultResettable && (
                                        <div className="settings-control-subrow">
                                          <Button
                                            type="link"
                                            size="small"
                                            className="settings-reset-btn"
                                            disabled={restartLocked}
                                            onClick={() => resetToDefault(field)}
                                          >
                                            恢复默认
                                          </Button>
                                        </div>
                                      )}
                                      {field.envOverridden && (
                                        <div className="settings-field-env-hint">
                                          环境变量{' '}
                                          {field.envVars?.length
                                            ? field.envVars.join('、')
                                            : '环境变量'}{' '}
                                          当前优先生效；修改此处需移除环境变量并重启后生效
                                        </div>
                                      )}
                                    </div>
                                  </div>
                                )}
                              </div>
                              {isPricing && pricingDraft && (
                                <div
                                  className="settings-pricing-editor"
                                  data-settings-field={pricingInvalid?.key ?? field.key}
                                >
                                  <Flex vertical gap={8}>
                                    <PricingEditor
                                      entries={pricingDraft}
                                      suggestions={pricingSuggestions}
                                      disabled={restartLocked}
                                      invalid={
                                        Boolean(pricingInvalid) ||
                                        Boolean(pricingDirty && pricingIssue)
                                      }
                                      errorId={`${controlId}-error`}
                                      onChange={(entries) => {
                                        if (restartAction !== null) return;
                                        clearFieldFeedback();
                                        setPricingDraft(entries);
                                      }}
                                    />
                                    {pricingInvalid ? (
                                      <Typography.Text
                                        id={`${controlId}-error`}
                                        type="danger"
                                        className="ui-text-meta settings-field-error"
                                      >
                                        {pricingInvalid.message}
                                      </Typography.Text>
                                    ) : pricingDirty && pricingIssue ? (
                                      <Typography.Text
                                        id={`${controlId}-error`}
                                        type="danger"
                                        className="ui-text-meta settings-field-error"
                                      >
                                        {pricingIssue}
                                      </Typography.Text>
                                    ) : null}
                                  </Flex>
                                </div>
                              )}
                            </div>
                          );
                        })}
                      </div>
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
      {settings && (
        <div className="settings-savebar">
          <span className="settings-savebar-status">
            {pendingCount > 0 ? `${pendingCount} 项待保存` : '所有更改已保存'}
            {hiddenPending > 0 && pendingCount > 0 ? `（含其他范围 ${hiddenPending} 项）` : ''}
          </span>
          <Space size={6}>
            <Button
              icon={<RollbackOutlined />}
              disabled={pendingCount === 0 || saving || restartLocked}
              onClick={requestResetDraft}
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
        </div>
      )}
      </div>
    </MotionFlex>
  );
}
