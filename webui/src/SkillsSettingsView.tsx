import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { Alert, App as AntdApp, Button, Flex, Space, Typography } from 'antd';
import {
  CloseCircleOutlined,
  PlusOutlined,
  ReloadOutlined,
} from '@ant-design/icons';
import { useReducedMotion } from 'motion/react';
import { LOCALE } from './messages';
import type { GatewayBackend } from './gatewayBackend';
import { FADE_IN_TRANSITION } from './motionUi';
import { MotionFlex } from './MotionFlex';
import { UiCardsSkeleton, UiEmptyState } from './UiPrimitives';
import { SkillEditorPanel } from './SkillEditorPanel';
import { SkillsCatalog } from './SkillsCatalog';
import { useResource } from './hooks/useResource';
import { useMediaQuery } from './hooks/useMediaQuery';
import { useUnsavedChangesGuard } from './unsavedGuard';
import { subscribeSettingsChanged } from './settingsEvents';
import { describeError, prefixedError } from './utils/errors';
import { focusWhenReady } from './utils/focus';
import { validateSkillName } from './utils/validation';
import {
  INITIAL_FILE_STATE,
  MAX_SKILL_BYTES,
  SKILL_MD_CHAR_LIMIT,
  buildCategoryGroups,
  categoryLabel,
  charCount,
  composeSkillMd,
  createFormDirty,
  orderCatalog,
  type CreateState,
  type EditState,
  type FileEditState,
} from './skillsModel';
import type { SkillCatalogEntry, SkillDetail } from './types';

export function SkillsSettingsView({
  backend,
  onOpenRuntime,
  onSkillsChanged,
  onAutoLoadChanged,
}: {
  backend: GatewayBackend;
  onOpenRuntime: () => void;
  onSkillsChanged?: () => void;
  onAutoLoadChanged?: () => void;
}) {
  const { message, modal } = AntdApp.useApp();
  const reduceMotion = useReducedMotion();
  const isNarrow = useMediaQuery('(max-width: 899.98px)');
  const skipNextSettingsEventRef = useRef(false);
  const {
    data: catalog,
    setData: setCatalog,
    loading: loadingCatalog,
    error: catalogError,
    reload: reloadCatalog,
    isDisposed,
  } = useResource<SkillCatalogEntry[]>(
    async () => orderCatalog(await backend.listSkillCatalog()),
    'skills-catalog',
  );
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [categoryFilter, setCategoryFilter] = useState('all');
  const {
    data: detail,
    setData: setDetail,
    loading: detailLoading,
    error: detailError,
    reload: reloadDetail,
  } = useResource<SkillDetail>(
    () => backend.getSkill(selectedKey ?? ''),
    selectedKey ?? '',
    {
      enabled: selectedKey !== null,
      initialLoading: false,
      resetOnReload: true,
      clearWhenDisabled: true,
    },
  );
  const [fileState, setFileState] = useState<FileEditState>(INITIAL_FILE_STATE);
  const {
    selection: fileSelection,
    cache: fileCache,
    loading: fileLoading,
    error: fileError,
    editing,
    editError,
  } = fileState;
  const [creating, setCreating] = useState<CreateState | null>(null);
  const [creatingSaving, setCreatingSaving] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);
  const [createErrorKind, setCreateErrorKind] = useState<'validation' | 'save'>('save');
  const [autoLoadSaving, setAutoLoadSaving] = useState(false);
  const [restartRequired, setRestartRequired] = useState(false);
  const fileSeqRef = useRef(0);
  const fileScrollRestoreRef = useRef<{ main: HTMLElement; top: number } | null>(null);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const detailPanelRef = useRef<HTMLElement | null>(null);
  const creatingOpen = creating !== null;

  useEffect(() => {
    setFileState(INITIAL_FILE_STATE);
    fileSeqRef.current += 1;
  }, [selectedKey]);

  useEffect(() => {
    if (!catalog) return;
    setCategoryFilter((current) =>
      current === 'all' || catalog.some((entry) => entry.category === current) ? current : 'all',
    );
    setSelectedKey((current) => {
      if (current && catalog.some((entry) => entry.key === current)) return current;
      if (isNarrow || creatingOpen) return null;
      return catalog[0]?.key ?? null;
    });
  }, [catalog, isNarrow, creatingOpen]);

  // Switching files must not jump the outer settings page back to the top;
  // only switching skills or entering/leaving create mode resets scroll.
  useEffect(() => {
    if (detailPanelRef.current) detailPanelRef.current.scrollTop = 0;
    if (isNarrow) {
      const main = rootRef.current?.closest('.settings-main');
      if (main) main.scrollTop = 0;
    }
  }, [selectedKey, creatingOpen, isNarrow]);

  // Fallback anchor restore after a file switch finishes loading: browsers
  // clamp scrollTop to 0 if the loading state momentarily shrinks the page.
  useLayoutEffect(() => {
    if (fileLoading) return;
    const pending = fileScrollRestoreRef.current;
    if (!pending) return;
    const frame = window.requestAnimationFrame(() => {
      if (fileScrollRestoreRef.current === pending) {
        fileScrollRestoreRef.current = null;
      }
      if (!pending.main.isConnected) return;
      const maxScroll = Math.max(0, pending.main.scrollHeight - pending.main.clientHeight);
      pending.main.scrollTop = Math.min(pending.top, maxScroll);
    });
    return () => window.cancelAnimationFrame(frame);
  }, [fileLoading, fileSelection]);

  useEffect(
    () =>
      subscribeSettingsChanged(() => {
        if (skipNextSettingsEventRef.current) {
          skipNextSettingsEventRef.current = false;
          return;
        }
        // Silent refresh keeps local editing/file draft state intact.
        void reloadCatalog({ quiet: true });
        if (selectedKey !== null) void reloadDetail({ quiet: true });
      }),
    [reloadCatalog, reloadDetail, selectedKey],
  );

  // The loading skeleton has its own back button; when the real detail view
  // replaces it, the focused button is removed. On narrow screens restore
  // focus to the back button if it fell back to <body>.
  useEffect(() => {
    if (!isNarrow || detailLoading) return;
    if (selectedKey === null && creating === null) return;
    const active = document.activeElement;
    if (active === document.body || active === null) {
      focusWhenReady('.skills-detail-panel .skills-detail-back');
    }
  }, [selectedKey, creating, detailLoading, detail, isNarrow]);

  const loadFile = async (path: string, key: string) => {
    const seq = ++fileSeqRef.current;
    setFileState((prev) => ({ ...prev, loading: true, error: null }));
    try {
      const content = await backend.getSkillFile(key, path);
      if (isDisposed() || seq !== fileSeqRef.current) return;
      setFileState((prev) => ({ ...prev, cache: { ...prev.cache, [path]: content } }));
    } catch (error) {
      if (isDisposed() || seq !== fileSeqRef.current) return;
      setFileState((prev) => ({ ...prev, error: describeError(error) }));
    } finally {
      if (!isDisposed() && seq === fileSeqRef.current) {
        setFileState((prev) => ({ ...prev, loading: false }));
      }
    }
  };

  const setEditing = (updater: (previous: EditState | null) => EditState | null) => {
    setFileState((prev) => ({ ...prev, editing: updater(prev.editing) }));
  };

  const setEditError = (nextError: string | null) => {
    setFileState((prev) => ({ ...prev, editError: nextError }));
  };

  const resetFileStateAndReloadDetail = () => {
    setFileState(INITIAL_FILE_STATE);
    fileSeqRef.current += 1;
    void reloadDetail();
  };

  const reloadSkillList = async () => {
    setFileState((prev) => ({ ...prev, editing: null, editError: null }));
    const result = await reloadCatalog();
    if (result.status !== 'ok') return null;
    const entries = result.data;
    if (selectedKey && entries.some((entry) => entry.key === selectedKey)) {
      resetFileStateAndReloadDetail();
    }
    return entries;
  };

  const editDirty = editing !== null && editing.draft !== editing.baseline;
  const createDirty = createFormDirty(creating);

  useUnsavedChangesGuard(editDirty || createDirty);

  const discardEditing = (
    action: () => void,
    contentText = '当前文件的修改尚未保存，确定放弃？',
  ) => {
    if (!editDirty) {
      action();
      return;
    }
    modal.confirm({
      title: '放弃未保存的修改？',
      content: contentText,
      okText: '放弃修改',
      cancelText: '继续编辑',
      okButtonProps: { danger: true },
      centered: true,
      zIndex: 1300,
      onOk: () => {
        setFileState((prev) => ({ ...prev, editing: null, editError: null }));
        action();
      },
    });
  };

  const discardCreate = (
    action: () => void,
    contentText = '正在新建的技能尚未保存，确定放弃？',
  ) => {
    if (!createDirty) {
      action();
      return;
    }
    modal.confirm({
      title: '放弃新建技能？',
      content: contentText,
      okText: '放弃',
      cancelText: '继续编辑',
      okButtonProps: { danger: true },
      centered: true,
      zIndex: 1300,
      onOk: () => {
        setCreating(null);
        setCreateError(null);
        action();
      },
    });
  };

  const applySelectSkill = (key: string) => {
    if (key !== selectedKey) setSelectedKey(key);
    if (isNarrow) {
      // The tapped list item is hidden after switching; land focus on the
      // detail panel's back button so keyboard users are not dropped to <body>.
      focusWhenReady('.skills-detail-panel .skills-detail-back');
    }
  };

  const focusSkillList = (key?: string | null) => {
    if (!isNarrow) return;
    focusWhenReady(
      key
        ? `.skill-list-item[data-skill-key="${CSS.escape(key)}"]`
        : '.skill-list-item',
    );
  };

  const selectSkill = (key: string) => {
    if (creating) {
      discardCreate(
        () => applySelectSkill(key),
        '切换到技能会丢弃正在新建的内容。',
      );
      return;
    }
    if (editing) {
      discardEditing(
        () => applySelectSkill(key),
        '切换到其他技能会丢弃未保存的修改。',
      );
      return;
    }
    applySelectSkill(key);
  };

  const selectFile = (path: string) => {
    if (path === fileSelection && !editing) return;
    const apply = () => {
      const main = rootRef.current?.closest<HTMLElement>('.settings-main');
      if (main) {
        fileScrollRestoreRef.current = { main, top: main.scrollTop };
      }
      setFileState((prev) => ({
        ...prev,
        editing: null,
        editError: null,
        error: null,
        selection: path,
      }));
      if (path !== 'SKILL.md' && detail && !fileCache[path]) {
        void loadFile(path, detail.key);
      }
    };
    if (editing) {
      discardEditing(apply, `切换到 ${path} 会丢弃未保存的修改。`);
      return;
    }
    apply();
  };

  const beginEdit = () => {
    if (!detail) return;
    const content =
      fileSelection === 'SKILL.md'
        ? detail.content
        : (fileCache[fileSelection]?.content ?? null);
    if (content == null) return;
    setFileState((prev) => ({
      ...prev,
      editError: null,
      editing: {
        filePath: fileSelection,
        draft: content,
        baseline: content,
        tab: 'edit',
      },
    }));
  };

  const [savingEditState, setSavingEdit] = useState(false);

  const requestCancelEdit = () => {
    if (savingEditState) return;
    discardEditing(() => {
      setFileState((prev) => ({ ...prev, editing: null }));
    });
  };

  const handleSaveEdit = async () => {
    if (!detail || !editing || savingEditState || !editDirty) return;
    const targetPath = editing.filePath;
    const draft = editing.draft;
    if (charCount(draft) > SKILL_MD_CHAR_LIMIT) {
      setEditError(`内容超过 ${SKILL_MD_CHAR_LIMIT.toLocaleString(LOCALE)} 字符上限`);
      return;
    }
    setSavingEdit(true);
    setEditError(null);
    try {
      const saved = await backend.saveSkill({
        name: detail.key,
        filePath: targetPath === 'SKILL.md' ? undefined : targetPath,
        content: draft,
      });
      if (isDisposed()) return;
      setDetail(saved);
      setFileState((prev) => {
        const copy = { ...prev, editing: null };
        if (targetPath !== 'SKILL.md') {
          const cache = { ...prev.cache };
          delete cache[targetPath];
          copy.cache = cache;
        }
        return copy;
      });
      if (targetPath !== 'SKILL.md') {
        void loadFile(targetPath, saved.key);
      }
      message.success(`已保存 ${targetPath}`);
      onSkillsChanged?.();
      void refreshCatalogOnly();
    } catch (error) {
      if (!isDisposed()) setEditError(describeError(error));
    } finally {
      if (!isDisposed()) setSavingEdit(false);
    }
  };

  const refreshCatalogOnly = async () => {
    const result = await reloadCatalog({ quiet: true });
    if (result.status === 'error' && !isDisposed()) {
      message.warning('已保存，但刷新技能列表失败，请点击刷新重试');
    }
  };

  const openCreate = () => {
    const fresh: CreateState = {
      name: '',
      category: categoryFilter !== 'all' ? categoryFilter : '',
      description: '',
      body: '',
      tab: 'edit',
    };
    const startCreate = () => {
      setCreateError(null);
      setCreating(fresh);
      if (isNarrow) {
        focusWhenReady('.skills-detail-panel .skills-detail-back');
      }
    };
    if (editing) {
      discardEditing(() => {
        setFileState((prev) => ({ ...prev, editing: null }));
        startCreate();
      }, '开始新建技能会丢弃当前尚未保存的修改。');
      return;
    }
    if (creating) {
      discardCreate(startCreate, '重新开始会清空当前填写的内容。');
      return;
    }
    startCreate();
  };

  const cancelCreate = () => {
    if (creatingSaving) return;
    discardCreate(() => {
      setCreating(null);
      setCreateError(null);
      if (isNarrow) focusWhenReady('.skill-list-item');
    });
  };

  const focusCreateField = (field: 'name' | 'description' | 'body') => {
    const label =
      field === 'name' ? '技能名称' : field === 'description' ? '技能描述' : '技能正文';
    window.requestAnimationFrame(() => {
      window.requestAnimationFrame(() => {
        const element = document.querySelector<HTMLElement>(`[aria-label="${label}"]`);
        if (!element) return;
        element.scrollIntoView({
          behavior: reduceMotion ? 'auto' : 'smooth',
          block: 'center',
        });
        element.focus({ preventScroll: true });
      });
    });
  };

  const handleCreateSave = async () => {
    if (!creating || creatingSaving) return;
    const name = creating.name.trim();
    const category = creating.category.trim();
    const description = creating.description.trim();
    const nameError = validateSkillName(name);
    if (nameError) {
      setCreateErrorKind('validation');
      setCreateError(nameError);
      focusCreateField('name');
      return;
    }
    if (!description) {
      setCreateErrorKind('validation');
      setCreateError('请填写技能描述');
      focusCreateField('description');
      return;
    }
    if (charCount(creating.body) > SKILL_MD_CHAR_LIMIT) {
      setCreateErrorKind('validation');
      setCreateError(`技能正文不能超过 ${SKILL_MD_CHAR_LIMIT.toLocaleString(LOCALE)} 字符`);
      focusCreateField('body');
      return;
    }
    if (!creating.body.trim()) {
      setCreateErrorKind('validation');
      setCreateError('请填写技能正文');
      if (creating.tab !== 'edit') {
        setCreating((prev) => (prev ? { ...prev, tab: 'edit' } : prev));
      }
      focusCreateField('body');
      return;
    }
    setCreatingSaving(true);
    setCreateError(null);
    let created: SkillDetail | null = null;
    try {
      const content = composeSkillMd(name, description, creating.body);
      created = await backend.createSkill({
        name,
        category: category || undefined,
        content,
      });
    } catch (error) {
      if (!isDisposed()) {
        setCreateErrorKind('save');
        setCreateError(describeError(error));
      }
    } finally {
      if (!isDisposed()) setCreatingSaving(false);
    }
    if (!created || isDisposed()) return;
    setCreating(null);
    setCreateError(null);
    setSelectedKey(created.key);
    message.success(`技能 ${created.name} 已创建`);
    onSkillsChanged?.();
    const result = await reloadCatalog();
    if (result.status === 'error' && !isDisposed()) {
      message.warning('技能已创建，但刷新技能列表失败，请点击刷新重试');
    }
  };

  const toggleAutoLoad = async (
    entry: SkillDetail | SkillCatalogEntry,
    checked: boolean,
  ) => {
    if (!catalog || autoLoadSaving) return;
    const names = catalog.filter((item) => item.autoLoad).map((item) => item.name);
    const next = checked
      ? Array.from(new Set([...names, entry.name]))
      : names.filter((name) => name !== entry.name);
    setAutoLoadSaving(true);
    try {
      const snapshot = await backend.updateSettings({ 'skills.auto_load': next });
      if (isDisposed()) return;
      const applied = new Set(next);
      setCatalog((prev) =>
        prev ? prev.map((item) => ({ ...item, autoLoad: applied.has(item.name) })) : prev,
      );
      setDetail((prev) =>
        prev && prev.name === entry.name ? { ...prev, autoLoad: checked } : prev,
      );
      setRestartRequired(snapshot.restartRequired);
      message.success(
        snapshot.restartRequired ? '已更新自动加载配置；重启 daemon 后生效' : '已更新自动加载配置',
      );
      skipNextSettingsEventRef.current = true;
      onAutoLoadChanged?.();
      skipNextSettingsEventRef.current = false;
    } catch (error) {
      message.error(prefixedError('更新自动加载失败', error));
    } finally {
      if (!isDisposed()) setAutoLoadSaving(false);
    }
  };

  const handleDelete = () => {
    if (!detail) return;
    const target = detail;
    const wasAutoLoad = target.autoLoad;
    const currentEntries = catalog ?? [];
    const index = currentEntries.findIndex((item) => item.key === target.key);
    const remaining = currentEntries.filter((item) => item.key !== target.key);
    const neighbor = remaining[Math.min(Math.max(index, 0), remaining.length - 1)]?.key ?? null;
    modal.confirm({
      title: `删除技能 ${target.name}？`,
      content: (
        <Flex vertical gap={6}>
          <Typography.Text>
            将删除整个技能目录（含 references、scripts 等文件），无法撤销。
          </Typography.Text>
          <Typography.Text code className="ui-text-meta" style={{ wordBreak: 'break-all' }}>
            {target.path}
          </Typography.Text>
        </Flex>
      ),
      okText: '删除',
      cancelText: '取消',
      centered: true,
      okButtonProps: { danger: true },
      zIndex: 1300,
      onOk: async () => {
        try {
          await backend.deleteSkill(target.key);
        } catch (error) {
          message.error(prefixedError('删除失败', error));
          return;
        }
        if (isDisposed()) return;
        setFileState(INITIAL_FILE_STATE);
        const prefer =
          neighbor && remaining.some((entry) => entry.key === neighbor)
            ? neighbor
            : isNarrow
              ? null
              : (remaining[0]?.key ?? null);
        setSelectedKey(prefer);
        message.success(`已删除技能 ${target.name}`);
        if (wasAutoLoad) {
          skipNextSettingsEventRef.current = true;
          onAutoLoadChanged?.();
          skipNextSettingsEventRef.current = false;
        }
        onSkillsChanged?.();
        const result = await reloadCatalog();
        if (result.status === 'error' && !isDisposed()) {
          message.warning('技能已删除，但刷新技能列表失败，请点击刷新重试');
        }
      },
    });
  };

  const requestRefresh = () => {
    if (editDirty || createDirty) {
      modal.confirm({
        title: '刷新技能库？',
        content: '刷新会放弃尚未保存的修改。',
        okText: '刷新',
        cancelText: '继续编辑',
        centered: true,
        zIndex: 1300,
        onOk: () => {
          setFileState((prev) => ({ ...prev, editing: null, editError: null }));
          setCreating(null);
          setCreateError(null);
          void reloadSkillList();
        },
      });
      return;
    }
    void reloadSkillList();
  };

  const backToList = () => {
    if (creating) {
      cancelCreate();
      return;
    }
    if (editing) {
      discardEditing(() => {
        if (isNarrow) {
          setSelectedKey(null);
          focusSkillList(selectedKey);
        }
      });
      return;
    }
    if (isNarrow) {
      setSelectedKey(null);
      focusSkillList(selectedKey);
    }
  };

  const categories = useMemo(() => buildCategoryGroups(catalog), [catalog]);
  const normalizedQuery = query.trim().toLowerCase();
  const visibleSkills = useMemo(
    () =>
      (catalog ?? []).filter((item) => {
        if (categoryFilter !== 'all' && item.category !== categoryFilter) return false;
        if (!normalizedQuery) return true;
        return (
          item.name.toLowerCase().includes(normalizedQuery) ||
          item.description.toLowerCase().includes(normalizedQuery) ||
          item.category.toLowerCase().includes(normalizedQuery) ||
          item.key.toLowerCase().includes(normalizedQuery)
        );
      }),
    [catalog, categoryFilter, normalizedQuery],
  );
  const groupedSkills = useMemo(() => {
    const map = new Map<string, SkillCatalogEntry[]>();
    for (const item of visibleSkills) {
      const list = map.get(item.category) ?? [];
      list.push(item);
      map.set(item.category, list);
    }
    const order = categories.map((category) => category.key).filter((key) => map.has(key));
    for (const key of map.keys()) {
      if (!order.includes(key)) order.push(key);
    }
    return order.map((category) => ({
      category,
      label: categoryLabel(category),
      items: map.get(category) ?? [],
    }));
  }, [visibleSkills, categories]);

  const activeFile =
    fileSelection === 'SKILL.md' ? null : (fileCache[fileSelection] ?? null);
  const currentFileLoading =
    fileSelection !== 'SKILL.md' && !activeFile && fileLoading;
  const currentFileError =
    fileSelection !== 'SKILL.md' && !activeFile ? fileError : null;
  const currentFileContent =
    fileSelection === 'SKILL.md' ? (detail?.content ?? '') : (activeFile?.content ?? '');

  let editDisabledReason: string | undefined;
  if (!detail) {
    editDisabledReason = '技能尚未加载';
  } else if (fileSelection === 'SKILL.md') {
    if (detail.chars > SKILL_MD_CHAR_LIMIT) {
      editDisabledReason = `SKILL.md 超过 ${SKILL_MD_CHAR_LIMIT.toLocaleString(LOCALE)} 字符，请在本地编辑。`;
    }
  } else if (currentFileLoading) {
    editDisabledReason = '文件正在加载';
  } else if (!activeFile) {
    editDisabledReason = currentFileError ? '文件读取失败，无法编辑' : '文件尚未加载';
  } else if (activeFile.binary) {
    editDisabledReason = '二进制文件不支持编辑';
  } else if (activeFile.truncated) {
    editDisabledReason = '文件超过 100,000 字符，仅支持查看';
  } else if (activeFile.bytes > MAX_SKILL_BYTES) {
    editDisabledReason = '文件超过 1 MB，仅支持查看';
  }

  const hasDetail = creating !== null || selectedKey !== null;
  const clearFilters = () => {
    setQuery('');
    setCategoryFilter('all');
  };

  return (
    <MotionFlex
      vertical
      gap={14}
      className="settings-view skills-view"
      ref={rootRef}
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      transition={FADE_IN_TRANSITION}
    >
      <div className="settings-view-header">
        <div>
          <Typography.Title level={2} className="settings-view-title">
            技能管理
          </Typography.Title>
          <Typography.Text type="secondary" className="settings-view-desc">
            查看技能库、SKILL.md 与引用文件，管理自动加载；编辑仅在点「编辑」后进入。
          </Typography.Text>
        </div>
        <Space size={8} wrap>
          <Button
            icon={<ReloadOutlined />}
            loading={loadingCatalog}
            onClick={requestRefresh}
          >
            刷新
          </Button>
          <Button type="primary" icon={<PlusOutlined />} onClick={openCreate}>
            新建技能
          </Button>
        </Space>
      </div>

      {restartRequired && (
        <Alert
          type="warning"
          showIcon
          title="自动加载配置已修改，重启 daemon 后生效"
          description="启用 skills 工具集的会话在启动时按新配置注入技能；重启不会丢失登录状态。"
          action={
            <Button size="small" onClick={onOpenRuntime}>
              前往运行与维护
            </Button>
          }
        />
      )}

      {!catalog && catalogError ? (
        <UiEmptyState
          tone="danger"
          icon={<CloseCircleOutlined />}
          title="读取技能库失败"
          description={catalogError}
          actions={
            <Button
              icon={<ReloadOutlined />}
              loading={loadingCatalog}
              onClick={requestRefresh}
            >
              重试
            </Button>
          }
        />
      ) : !catalog && loadingCatalog ? (
        <UiCardsSkeleton cards={2} rows={5} />
      ) : catalog ? (
        <>
          {catalogError && (
            <Alert
              type="error"
              showIcon
              title="刷新技能库失败"
              description={catalogError}
              action={
                <Button
                  size="small"
                  loading={loadingCatalog}
                  onClick={requestRefresh}
                >
                  重试
                </Button>
              }
            />
          )}
          <div className={`skills-workbench${hasDetail ? ' has-detail' : ''}`}>
            <SkillsCatalog
              catalog={catalog}
              categories={categories}
              visibleSkills={visibleSkills}
              groupedSkills={groupedSkills}
              query={query}
              categoryFilter={categoryFilter}
              selectedKey={selectedKey}
              onQueryChange={setQuery}
              onCategoryFilterChange={setCategoryFilter}
              onClearFilters={clearFilters}
              onSelect={selectSkill}
            />
            <SkillEditorPanel
              panelRef={detailPanelRef}
              catalogEmpty={catalog.length === 0}
              creating={creating}
              selectedKey={selectedKey}
              detail={detail}
              detailLoading={detailLoading}
              detailError={detailError}
              fileSelection={fileSelection}
              activeFile={activeFile}
              currentFileLoading={currentFileLoading}
              currentFileError={currentFileError}
              currentFileContent={currentFileContent}
              editDisabledReason={editDisabledReason}
              editing={editing}
              editDirty={editDirty}
              savingEdit={savingEditState}
              editError={editError}
              autoLoadSaving={autoLoadSaving}
              creatingSaving={creatingSaving}
              createError={createError}
              createErrorKind={createErrorKind}
              onBackToList={backToList}
              onOpenCreate={openCreate}
              onRetryDetail={resetFileStateAndReloadDetail}
              onRetryFile={() => detail && void loadFile(fileSelection, detail.key)}
              onSelectFile={selectFile}
              onBeginEdit={beginEdit}
              onCancelEdit={requestCancelEdit}
              onSaveEdit={() => void handleSaveEdit()}
              onEditingChange={setEditing}
              onEditErrorChange={setEditError}
              onToggleAutoLoad={(entry, checked) => void toggleAutoLoad(entry, checked)}
              onDelete={handleDelete}
              onCancelCreate={cancelCreate}
              onSaveCreate={() => void handleCreateSave()}
              onCreatingChange={setCreating}
              onCreateErrorChange={setCreateError}
              onCreateErrorKindChange={setCreateErrorKind}
            />
          </div>
        </>
      ) : null}
    </MotionFlex>
  );
}
