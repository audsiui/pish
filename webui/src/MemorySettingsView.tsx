import { useEffect, useRef, useState } from 'react';
import {
  Alert,
  App as AntdApp,
  Button,
  Card,
  Drawer,
  Dropdown,
  Flex,
  Input,
  Progress,
  Segmented,
  Space,
  Tabs,
  Tag,
  Typography,
} from 'antd';
import {
  ArrowRightOutlined,
  CloseCircleOutlined,
  DeleteOutlined,
  EditOutlined,
  FileTextOutlined,
  MoreOutlined,
  PlusOutlined,
  ReloadOutlined,
  RollbackOutlined,
  SaveOutlined,
  SearchOutlined,
} from '@ant-design/icons';
import { AnimatePresence, motion, useReducedMotion } from 'motion/react';
import type { GatewayBackend } from './gatewayBackend';
import { formatBytes, formatDateTime, formatRelativeTime } from './format';
import { Markdown } from './Markdown';
import { EASE_OUT, FADE_IN_TRANSITION, MotionFlex } from './motionUi';
import { UiCardsSkeleton, UiEmptyState } from './UiState';
import { useUnsavedChangesGuard } from './unsavedGuard';
import { describeError } from './utils/errors';
import { validateSkillName } from './utils/validation';
import type { MemoryEntryDetail, MemoryFileInfo, MemorySnapshot } from './types';

type MemoryTargetKey = 'memory' | 'user';
type FileMode = 'view' | 'edit';
type EntryBodyTab = 'edit' | 'preview';

interface EntryDraft {
  name: string;
  description: string;
  content: string;
}

type EntryDrawerState =
  | null
  | { mode: 'create' }
  | { mode: 'view'; name: string }
  | { mode: 'edit'; name: string; fromView: boolean };

function normalizeEntries(entries: string[]): string[] {
  const seen = new Set<string>();
  const result: string[] = [];
  for (const raw of entries) {
    const entry = raw.trim();
    if (entry && !seen.has(entry)) {
      seen.add(entry);
      result.push(entry);
    }
  }
  return result;
}

function draftChars(entries: string[]): number {
  return Array.from(normalizeEntries(entries).join('\n§\n')).length;
}

function FileViewEditSwitch({
  mode,
  onChange,
}: {
  mode: FileMode;
  onChange: (mode: FileMode) => void;
}) {
  return (
    <Segmented
      size="small"
      className="memory-mode-switch"
      value={mode}
      aria-label="查看或编辑记忆文件"
      options={[
        { label: '查看', value: 'view' },
        { label: '编辑', value: 'edit' },
      ]}
      onChange={(value) => onChange(value === 'edit' ? 'edit' : 'view')}
    />
  );
}

function MemoryEntriesPanel({
  file,
  entries,
  savedEntries,
  mode,
  onModeChange,
  onChange,
  onReset,
  onSave,
  saving,
}: {
  file: MemoryFileInfo;
  entries: string[];
  savedEntries: string[];
  mode: FileMode;
  onModeChange: (mode: FileMode) => void;
  onChange: (entries: string[]) => void;
  onReset: () => void;
  onSave: () => void;
  saving: boolean;
}) {
  const chars = draftChars(entries);
  const overBudget = chars > file.limit;
  const hasEmpty = entries.some((entry) => entry.trim() === '');
  const normalized = normalizeEntries(entries);
  const dirty = normalized.join('\n§\n') !== savedEntries.join('\n§\n');
  const percent = file.limit > 0 ? Math.min(100, (chars / file.limit) * 100) : 0;
  const reduceMotion = useReducedMotion();

  const addEntry = () => {
    onModeChange('edit');
    if (entries.length === 0) onChange(['']);
  };

  return (
    <Flex vertical gap={12}>
      <Card size="small" className="memory-budget-card">
        <Flex vertical gap={8}>
          <Flex align="center" justify="space-between" gap={12} wrap="wrap">
            <Flex vertical gap={2} style={{ minWidth: 0 }}>
              <Typography.Text strong>{file.filename}</Typography.Text>
              <Typography.Text code copyable style={{ fontSize: 12, wordBreak: 'break-all' }}>
                {file.path}
              </Typography.Text>
            </Flex>
            <Typography.Text type={overBudget ? 'danger' : 'secondary'} style={{ fontSize: 12 }}>
              {chars} / {file.limit} 字符
            </Typography.Text>
          </Flex>
          <Progress
            percent={Number(percent.toFixed(1))}
            showInfo={false}
            status={overBudget ? 'exception' : 'normal'}
            size="small"
            style={{ margin: 0 }}
          />
          {overBudget && (
            <Typography.Text type="danger" style={{ fontSize: 12 }}>
              已超出 {chars - file.limit} 字符，保存会被拒绝；请精简或删除条目。
            </Typography.Text>
          )}
        </Flex>
      </Card>

      <Flex align="center" justify="space-between" gap={10} wrap="wrap" className="memory-file-toolbar">
        <Flex align="center" gap={8} wrap="wrap">
          <FileViewEditSwitch mode={mode} onChange={onModeChange} />
          {dirty && (
            <Tag color="blue" style={{ margin: 0 }}>
              {mode === 'view' ? '未保存草稿预览' : '有未保存更改'}
            </Tag>
          )}
        </Flex>
        {(mode === 'edit' || dirty) && (
          <Space size={8} wrap>
            <Button
              icon={<RollbackOutlined />}
              disabled={!dirty || saving}
              onClick={onReset}
            >
              放弃更改
            </Button>
            <Button
              type="primary"
              icon={<SaveOutlined />}
              loading={saving}
              disabled={!dirty || hasEmpty || overBudget}
              onClick={onSave}
            >
              保存
            </Button>
          </Space>
        )}
      </Flex>

      <AnimatePresence mode="wait" initial={false}>
        {mode === 'view' ? (
          <motion.div
            key="memory-view"
            className="memory-read-list"
            initial={reduceMotion ? false : { opacity: 0, y: 4 }}
            animate={{ opacity: 1, y: 0 }}
            exit={reduceMotion ? undefined : { opacity: 0, y: -3 }}
            transition={{ duration: 0.16, ease: EASE_OUT }}
          >
            {normalized.length === 0 ? (
              <UiEmptyState
                compact
                icon={<FileTextOutlined />}
                title="暂无条目"
                description="点击“添加条目”写入第一条记忆；保存后模型在后续会话中会看到它。"
                actions={
                  <Button icon={<PlusOutlined />} onClick={addEntry}>
                    添加条目
                  </Button>
                }
              />
            ) : (
              normalized.map((entry, index) => (
                <article key={`${index}-${entry}`} className="memory-read-card">
                  <div className="memory-reader">
                    <Markdown text={entry} />
                  </div>
                </article>
              ))
            )}
          </motion.div>
        ) : (
          <motion.div
            key="memory-edit"
            className="memory-edit-list"
            initial={reduceMotion ? false : { opacity: 0, y: 4 }}
            animate={{ opacity: 1, y: 0 }}
            exit={reduceMotion ? undefined : { opacity: 0, y: -3 }}
            transition={{ duration: 0.16, ease: EASE_OUT }}
          >
            <Flex vertical gap={8}>
              {entries.length === 0 ? (
                <UiEmptyState
                  compact
                  icon={<FileTextOutlined />}
                  title="暂无条目"
                  description="点击“添加条目”写入第一条记忆；保存后模型在后续会话中会看到它。"
                />
              ) : (
                entries.map((entry, index) => (
                  <Card
                    key={index}
                    size="small"
                    className="memory-entry-card"
                    styles={{ body: { padding: '10px 12px' } }}
                  >
                    <Flex vertical gap={6}>
                      <Flex align="center" justify="space-between" gap={8}>
                        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                          条目 {index + 1}
                        </Typography.Text>
                        <Button
                          type="text"
                          size="small"
                          danger
                          icon={<DeleteOutlined />}
                          aria-label={`删除条目 ${index + 1}`}
                          onClick={() =>
                            onChange(entries.filter((_, current) => current !== index))
                          }
                        />
                      </Flex>
                      <Input.TextArea
                        value={entry}
                        autoSize={{ minRows: 2, maxRows: 8 }}
                        placeholder="输入一条记忆…"
                        status={entry.trim() === '' ? 'error' : undefined}
                        onChange={(event) =>
                          onChange(
                            entries.map((current, position) =>
                              position === index ? event.target.value : current,
                            ),
                          )
                        }
                      />
                    </Flex>
                  </Card>
                ))
              )}
              <Flex align="center" justify="space-between" gap={10} wrap="wrap">
                <Button icon={<PlusOutlined />} onClick={() => onChange([...entries, ''])}>
                  添加条目
                </Button>
                {hasEmpty && (
                  <Typography.Text type="danger" style={{ fontSize: 12 }}>
                    存在空白条目，请填写或删除
                  </Typography.Text>
                )}
              </Flex>
            </Flex>
          </motion.div>
        )}
      </AnimatePresence>
    </Flex>
  );
}

export function MemorySettingsView({ backend }: { backend: GatewayBackend }) {
  const { message, modal } = AntdApp.useApp();
  const reduceMotion = useReducedMotion();
  const [snapshot, setSnapshot] = useState<MemorySnapshot | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [tab, setTab] = useState<MemoryTargetKey | 'entries'>('memory');
  const [fileModes, setFileModes] = useState<Record<MemoryTargetKey, FileMode>>({
    memory: 'view',
    user: 'view',
  });
  const [drafts, setDrafts] = useState<Partial<Record<MemoryTargetKey, string[]>>>({});
  const [savingTarget, setSavingTarget] = useState<MemoryTargetKey | null>(null);
  const [entryQuery, setEntryQuery] = useState('');
  const [entryDrawer, setEntryDrawer] = useState<EntryDrawerState>(null);
  const [entryDetail, setEntryDetail] = useState<MemoryEntryDetail | null>(null);
  const [entryDetailLoading, setEntryDetailLoading] = useState(false);
  const [entryDetailError, setEntryDetailError] = useState<string | null>(null);
  const [entryDraft, setEntryDraft] = useState<EntryDraft>({
    name: '',
    description: '',
    content: '',
  });
  const [entryBaseline, setEntryBaseline] = useState<EntryDraft | null>(null);
  const [entryBodyTab, setEntryBodyTab] = useState<EntryBodyTab>('edit');
  const [entrySaving, setEntrySaving] = useState(false);
  const [entryError, setEntryError] = useState<string | null>(null);
  const disposedRef = useRef(false);
  const entryDetailSeqRef = useRef(0);

  const fetchMemory = async () => {
    try {
      const next = await backend.getMemory();
      if (disposedRef.current) return;
      setSnapshot(next);
      setError(null);
      setDrafts({});
    } catch (err) {
      if (!disposedRef.current) setError(describeError(err));
    } finally {
      if (!disposedRef.current) setLoading(false);
    }
  };

  const load = async () => {
    setLoading(true);
    await fetchMemory();
  };

  useEffect(() => {
    disposedRef.current = false;
    void (async () => {
      await fetchMemory();
    })();
    return () => {
      disposedRef.current = true;
    };
    // fetchMemory only touches stable setters and the backend instance
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [backend]);

  const commitSave = async (target: MemoryTargetKey, entries: string[]) => {
    setSavingTarget(target);
    try {
      const next = await backend.saveMemory(target, normalizeEntries(entries));
      if (disposedRef.current) return;
      setSnapshot(next);
      setDrafts((prev) => {
        const copy = { ...prev };
        delete copy[target];
        return copy;
      });
      setFileModes((prev) => ({ ...prev, [target]: 'view' }));
      message.success('记忆已保存');
    } catch (err) {
      message.error(`保存失败：${describeError(err)}`);
    } finally {
      if (!disposedRef.current) setSavingTarget(null);
    }
  };

  const handleSaveTarget = (target: MemoryTargetKey, entries: string[]) => {
    if (!snapshot) return;
    const normalized = normalizeEntries(entries);
    if (normalized.length === 0 && snapshot[target].entries.length > 0) {
      modal.confirm({
        title: `清空 ${snapshot[target].filename}？`,
        content: '清空后旧内容会备份到 memories 目录，确定继续？',
        okText: '清空',
        cancelText: '取消',
        centered: true,
        okButtonProps: { danger: true },
        onOk: () => commitSave(target, normalized),
      });
      return;
    }
    void commitSave(target, normalized);
  };

  const resetDrawer = () => {
    entryDetailSeqRef.current += 1;
    setEntryDrawer(null);
    setEntryDetail(null);
    setEntryDetailError(null);
    setEntryDetailLoading(false);
    setEntryBaseline(null);
    setEntryError(null);
  };

  const loadEntryForDrawer = async (name: string, mode: 'view' | 'edit') => {
    const seq = ++entryDetailSeqRef.current;
    setEntryDetail(null);
    setEntryDetailError(null);
    setEntryDetailLoading(true);
    setEntryError(null);
    if (mode === 'edit') setEntryBaseline(null);
    try {
      const detail = await backend.getMemoryEntry(name);
      if (disposedRef.current || seq !== entryDetailSeqRef.current) return;
      setEntryDetail(detail);
      if (mode === 'edit') {
        const loaded = {
          name: detail.name,
          description: detail.description,
          content: detail.content,
        };
        setEntryDraft(loaded);
        setEntryBaseline(loaded);
        setEntryBodyTab('edit');
      }
    } catch (err) {
      if (disposedRef.current || seq !== entryDetailSeqRef.current) return;
      setEntryDetailError(describeError(err));
    } finally {
      if (!disposedRef.current && seq === entryDetailSeqRef.current) {
        setEntryDetailLoading(false);
      }
    }
  };

  const openViewEntry = (name: string) => {
    setEntryDrawer({ mode: 'view', name });
    setEntryBodyTab('edit');
    void loadEntryForDrawer(name, 'view');
  };

  const beginEditEntry = (name: string) => {
    setEntryDrawer({ mode: 'edit', name, fromView: false });
    setEntryBodyTab('edit');
    void loadEntryForDrawer(name, 'edit');
  };

  const beginEditFromView = () => {
    if (!entryDetail) return;
    const loaded = {
      name: entryDetail.name,
      description: entryDetail.description,
      content: entryDetail.content,
    };
    setEntryDraft(loaded);
    setEntryBaseline(loaded);
    setEntryError(null);
    setEntryBodyTab('edit');
    setEntryDrawer({ mode: 'edit', name: entryDetail.name, fromView: true });
  };

  const openCreateEntry = () => {
    const empty = { name: '', description: '', content: '' };
    entryDetailSeqRef.current += 1;
    setEntryDrawer({ mode: 'create' });
    setEntryDraft(empty);
    setEntryBaseline(empty);
    setEntryDetail(null);
    setEntryDetailError(null);
    setEntryDetailLoading(false);
    setEntryError(null);
    setEntryBodyTab('edit');
  };

  const retryLoadEntry = () => {
    if (!entryDrawer || entryDrawer.mode === 'create') return;
    void loadEntryForDrawer(entryDrawer.name, entryDrawer.mode);
  };

  const handleSaveEntry = async () => {
    if (!entryDrawer || entryDrawer.mode === 'view' || entrySaving) return;
    if (entryDetailLoading) return;
    const name = entryDraft.name.trim();
    const description = entryDraft.description.trim();
    const content = entryDraft.content;
    const nameError = validateSkillName(name);
    if (nameError) {
      setEntryError(nameError);
      return;
    }
    if (!description || !content.trim()) {
      setEntryError('描述和正文都不能为空');
      return;
    }
    if (Array.from(content).length > 20_000) {
      setEntryError('正文不能超过 20,000 字符');
      return;
    }
    setEntrySaving(true);
    setEntryError(null);
    try {
      const next = await backend.saveMemoryEntry({ name, description, content });
      if (disposedRef.current) return;
      setSnapshot(next);
      const info = next.entries.find((entry) => entry.name === name);
      const savedDetail: MemoryEntryDetail = {
        name,
        description,
        content,
        updatedAt: info?.updatedAt ?? '',
      };
      setEntryDetail(savedDetail);
      const savedDraft = { name, description, content };
      setEntryDraft(savedDraft);
      setEntryBaseline(savedDraft);
      if (entryDrawer.mode === 'create') {
        resetDrawer();
        message.success('记忆条目已创建');
      } else {
        setEntryDrawer({ mode: 'view', name });
        setEntryBodyTab('edit');
        message.success('记忆条目已保存');
      }
    } catch (err) {
      if (!disposedRef.current) setEntryError(describeError(err));
    } finally {
      if (!disposedRef.current) setEntrySaving(false);
    }
  };

  const handleDeleteEntry = (name: string) => {
    modal.confirm({
      title: `删除记忆条目 ${name}？`,
      content: '删除后该条目会从记忆库（SQLite）移除，确定继续？',
      okText: '删除',
      cancelText: '取消',
      centered: true,
      okButtonProps: { danger: true },
      zIndex: 1300,
      onOk: async () => {
        try {
          const next = await backend.deleteMemoryEntry(name);
          if (disposedRef.current) return;
          setSnapshot(next);
          if (
            entryDrawer &&
            entryDrawer.mode !== 'create' &&
            entryDrawer.name === name
          ) {
            resetDrawer();
          }
          message.success('记忆条目已删除');
        } catch (err) {
          message.error(`删除失败：${describeError(err)}`);
        }
      },
    });
  };

  const entriesFor = (target: MemoryTargetKey) =>
    drafts[target] ?? snapshot?.[target].entries ?? [];

  const fileDraftsDirty = snapshot
    ? (['memory', 'user'] as const).some((target) => {
        const pendingEntries = drafts[target];
        if (!pendingEntries) return false;
        return (
          normalizeEntries(pendingEntries).join('\n§\n') !==
          snapshot[target].entries.join('\n§\n')
        );
      })
    : false;
  const entryDirty =
    entryDrawer !== null &&
    (entryDrawer.mode === 'edit' || entryDrawer.mode === 'create') &&
    !entryDetailLoading &&
    entryBaseline !== null &&
    (entryDraft.name !== entryBaseline.name ||
      entryDraft.description !== entryBaseline.description ||
      entryDraft.content !== entryBaseline.content);

  useUnsavedChangesGuard(fileDraftsDirty || entryDirty);

  const requestReloadMemory = () => {
    if (fileDraftsDirty) {
      modal.confirm({
        title: '重新加载记忆？',
        content: '刷新会放弃尚未保存的记忆修改。',
        okText: '重新加载',
        cancelText: '继续编辑',
        centered: true,
        zIndex: 1200,
        onOk: () => void load(),
      });
      return;
    }
    void load();
  };

  const requestCloseDrawer = () => {
    if (entrySaving) return;
    if (!entryDirty) {
      resetDrawer();
      return;
    }
    modal.confirm({
      title: '放弃未保存的记忆条目？',
      content: '当前条目的修改尚未保存，关闭后将丢失。',
      okText: '放弃修改',
      cancelText: '继续编辑',
      okButtonProps: { danger: true },
      centered: true,
      zIndex: 1300,
      onOk: () => resetDrawer(),
    });
  };

  const handleCancelDrawerAction = () => {
    if (entrySaving) return;
    if (entryDrawer?.mode === 'edit' && entryDetail) {
      const returnToView = () => {
        const loaded = {
          name: entryDetail.name,
          description: entryDetail.description,
          content: entryDetail.content,
        };
        setEntryDraft(loaded);
        setEntryBaseline(loaded);
        setEntryError(null);
        setEntryDrawer({ mode: 'view', name: entryDetail.name });
      };
      if (!entryDirty) {
        returnToView();
        return;
      }
      modal.confirm({
        title: '放弃未保存的修改？',
        content: '当前条目的修改尚未保存，将返回查看态。',
        okText: '放弃修改',
        cancelText: '继续编辑',
        okButtonProps: { danger: true },
        centered: true,
        zIndex: 1300,
        onOk: returnToView,
      });
      return;
    }
    requestCloseDrawer();
  };

  const renderFilePanel = (target: MemoryTargetKey) => {
    if (!snapshot) return null;
    return (
      <MemoryEntriesPanel
        file={snapshot[target]}
        entries={entriesFor(target)}
        savedEntries={snapshot[target].entries}
        mode={fileModes[target]}
        onModeChange={(mode) => setFileModes((prev) => ({ ...prev, [target]: mode }))}
        saving={savingTarget === target}
        onChange={(entries) => setDrafts((prev) => ({ ...prev, [target]: entries }))}
        onReset={() =>
          setDrafts((prev) => {
            const copy = { ...prev };
            delete copy[target];
            return copy;
          })
        }
        onSave={() => handleSaveTarget(target, entriesFor(target))}
      />
    );
  };

  const renderEntriesPanel = () => {
    if (!snapshot) return null;
    const normalizedQuery = entryQuery.trim().toLowerCase();
    const sorted = [...snapshot.entries].sort((left, right) => {
      const leftTime = left.updatedAt ? new Date(left.updatedAt).getTime() : 0;
      const rightTime = right.updatedAt ? new Date(right.updatedAt).getTime() : 0;
      return rightTime - leftTime || left.name.localeCompare(right.name);
    });
    const visible = normalizedQuery
      ? sorted.filter(
          (entry) =>
            entry.name.toLowerCase().includes(normalizedQuery) ||
            entry.description.toLowerCase().includes(normalizedQuery),
        )
      : sorted;
    return (
      <Flex vertical gap={12}>
        <Flex align="flex-start" justify="space-between" gap={10} wrap="wrap">
          <Flex vertical gap={2} style={{ minWidth: 0 }}>
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              记忆条目存于本地 SQLite，可用 memory_search / memory_view 按需检索；
              {snapshot.embeddingEnabled
                ? '已配置 embedding，关键词与语义检索已启用。'
                : '未配置 embedding，当前仅关键词检索。'}
            </Typography.Text>
            <Typography.Text code copyable style={{ fontSize: 12, wordBreak: 'break-all' }}>
              {snapshot.dbPath}
            </Typography.Text>
          </Flex>
          <Button type="primary" icon={<PlusOutlined />} onClick={openCreateEntry}>
            新建条目
          </Button>
        </Flex>
        {snapshot.entries.length > 0 && (
          <Flex align="center" justify="space-between" gap={10} wrap="wrap">
            <Input
              allowClear
              prefix={<SearchOutlined />}
              placeholder="搜索条目名称或描述"
              aria-label="搜索记忆条目"
              value={entryQuery}
              onChange={(event) => setEntryQuery(event.target.value)}
              style={{ flex: '1 1 220px', maxWidth: 340 }}
            />
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {normalizedQuery
                ? `匹配 ${visible.length} / ${snapshot.entries.length} 条`
                : `共 ${snapshot.entries.length} 条`}
            </Typography.Text>
          </Flex>
        )}
        {snapshot.entries.length === 0 ? (
          <UiEmptyState
            compact
            icon={<FileTextOutlined />}
            title="暂无记忆条目"
            description="把需要按需查阅的详细资料写成条目，模型会在会话中按需用 memory_search 检索；开启自动召回后也会自动注入相关条目。"
            actions={
              <Button icon={<PlusOutlined />} onClick={openCreateEntry}>
                新建条目
              </Button>
            }
          />
        ) : visible.length === 0 ? (
          <UiEmptyState
            compact
            icon={<SearchOutlined />}
            title="没有匹配的记忆条目"
            description={`没有找到与“${entryQuery.trim()}”匹配的条目。`}
            actions={
              <Button size="small" onClick={() => setEntryQuery('')}>
                清空搜索
              </Button>
            }
          />
        ) : (
          <Flex vertical gap={8}>
            <AnimatePresence initial={false}>
              {visible.map((entry) => (
                <motion.div
                  key={entry.name}
                  layout={!reduceMotion}
                  initial={reduceMotion ? false : { opacity: 0, y: 4 }}
                  animate={{ opacity: 1, y: 0 }}
                  exit={reduceMotion ? undefined : { opacity: 0 }}
                  transition={{ duration: 0.16, ease: EASE_OUT }}
                >
                  <Card size="small" className="memory-entry-card memory-entry-list-card">
                    <Flex align="center" justify="space-between" gap={10}>
                      <button
                        type="button"
                        className="memory-entry-open-btn"
                        onClick={() => openViewEntry(entry.name)}
                      >
                        <span className="memory-entry-open-main">
                          <span className="memory-entry-open-title">
                            <span className="memory-entry-name">{entry.name}</span>
                            {entry.updatedAt && (
                              <span
                                className="memory-entry-time"
                                title={formatDateTime(entry.updatedAt)}
                              >
                                {formatRelativeTime(entry.updatedAt)}
                              </span>
                            )}
                          </span>
                          <span className="memory-entry-desc">
                            {entry.description || '（无描述）'}
                          </span>
                          <span className="memory-entry-size">{formatBytes(entry.bytes)}</span>
                        </span>
                        <span className="memory-entry-hint">
                          查看 <ArrowRightOutlined />
                        </span>
                      </button>
                      <Dropdown
                        trigger={['click']}
                        menu={{
                          items: [
                            { key: 'edit', label: '编辑', icon: <EditOutlined /> },
                            {
                              key: 'delete',
                              label: '删除',
                              icon: <DeleteOutlined />,
                              danger: true,
                            },
                          ],
                          onClick: ({ key }) => {
                            if (key === 'edit') beginEditEntry(entry.name);
                            else if (key === 'delete') handleDeleteEntry(entry.name);
                          },
                        }}
                      >
                        <Button
                          type="text"
                          size="small"
                          icon={<MoreOutlined />}
                          aria-label={`更多操作：${entry.name}`}
                        />
                      </Dropdown>
                    </Flex>
                  </Card>
                </motion.div>
              ))}
            </AnimatePresence>
          </Flex>
        )}
      </Flex>
    );
  };

  const renderEntryView = (detail: MemoryEntryDetail) => {
    const bytes = new TextEncoder().encode(detail.content).length;
    const chars = Array.from(detail.content).length;
    return (
      <Flex vertical gap={12}>
        <Flex vertical gap={4}>
          <Typography.Text style={{ fontSize: 13.5, lineHeight: 1.6 }}>
            {detail.description || '（无描述）'}
          </Typography.Text>
          <Flex wrap gap={6} align="center">
            <Tag style={{ margin: 0 }}>{formatBytes(bytes)}</Tag>
            <Tag style={{ margin: 0 }}>{chars.toLocaleString()} 字符</Tag>
            {detail.updatedAt && (
              <Typography.Text
                type="secondary"
                style={{ fontSize: 12 }}
                title={formatDateTime(detail.updatedAt)}
              >
                更新于 {formatRelativeTime(detail.updatedAt)}
              </Typography.Text>
            )}
          </Flex>
        </Flex>
        <div className="memory-drawer-divider" />
        {detail.content.trim() ? (
          <div className="memory-reader">
            <Markdown text={detail.content} />
          </div>
        ) : (
          <Typography.Text type="secondary">（空内容）</Typography.Text>
        )}
      </Flex>
    );
  };

  const renderEntryEditor = () => {
    if (!entryDrawer || entryDrawer.mode === 'view') return null;
    const isEdit = entryDrawer.mode === 'edit';
    const contentChars = Array.from(entryDraft.content).length;
    const overContent = contentChars > 20_000;
    return (
      <Flex vertical gap={12}>
        {entryError && (
          <Alert
            type="error"
            showIcon
            closable
            onClose={() => setEntryError(null)}
            title="保存失败"
            description={entryError}
          />
        )}
        <Flex vertical gap={4}>
          <Typography.Text strong>名称</Typography.Text>
          <Input
            value={entryDraft.name}
            aria-label="记忆条目名称"
            disabled={isEdit}
            maxLength={64}
            placeholder="例如 deploy-prod"
            onChange={(event) =>
              setEntryDraft((prev) => ({ ...prev, name: event.target.value }))
            }
            onBlur={() => {
              if (isEdit || !entryDraft.name.trim()) return;
              setEntryError(validateSkillName(entryDraft.name));
            }}
          />
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            小写字母或数字开头，只含小写字母、数字、. _ -，最长 64 字符。
          </Typography.Text>
        </Flex>
        <Flex vertical gap={4}>
          <Typography.Text strong>描述</Typography.Text>
          <Input
            value={entryDraft.description}
            aria-label="记忆条目描述"
            placeholder="一句话说明这个条目里有什么"
            maxLength={200}
            showCount
            onChange={(event) =>
              setEntryDraft((prev) => ({ ...prev, description: event.target.value }))
            }
          />
        </Flex>
        <Flex vertical gap={6}>
          <Flex align="center" justify="space-between" gap={8} wrap="wrap">
            <Typography.Text strong>正文</Typography.Text>
            <Segmented
              size="small"
              value={entryBodyTab}
              aria-label="编辑或预览正文"
              options={[
                { label: '编辑', value: 'edit' },
                { label: '预览', value: 'preview' },
              ]}
              onChange={(value) =>
                setEntryBodyTab(value === 'preview' ? 'preview' : 'edit')
              }
            />
          </Flex>
          <AnimatePresence mode="wait" initial={false}>
            {entryBodyTab === 'edit' ? (
              <motion.div
                key="entry-body-edit"
                className="memory-drawer-pane"
                initial={reduceMotion ? false : { opacity: 0, y: 4 }}
                animate={{ opacity: 1, y: 0 }}
                exit={reduceMotion ? undefined : { opacity: 0, y: -3 }}
                transition={{ duration: 0.16, ease: EASE_OUT }}
              >
                <Flex vertical gap={4}>
                  <Input.TextArea
                    value={entryDraft.content}
                    aria-label="记忆条目正文"
                    disabled={entryDetailLoading}
                    autoSize={{ minRows: 14, maxRows: 28 }}
                    placeholder="条目正文（Markdown）"
                    onChange={(event) =>
                      setEntryDraft((prev) => ({ ...prev, content: event.target.value }))
                    }
                  />
                  <Typography.Text
                    type={overContent ? 'danger' : 'secondary'}
                    style={{ fontSize: 12 }}
                  >
                    {contentChars.toLocaleString()} / 20,000 字符
                  </Typography.Text>
                </Flex>
              </motion.div>
            ) : (
              <motion.div
                key="entry-body-preview"
                className="memory-drawer-pane"
                initial={reduceMotion ? false : { opacity: 0, y: 4 }}
                animate={{ opacity: 1, y: 0 }}
                exit={reduceMotion ? undefined : { opacity: 0, y: -3 }}
                transition={{ duration: 0.16, ease: EASE_OUT }}
              >
                <div className="memory-preview-frame memory-reader">
                  {entryDraft.content.trim() ? (
                    <Markdown text={entryDraft.content} />
                  ) : (
                    <Typography.Text type="secondary">（正文为空）</Typography.Text>
                  )}
                </div>
              </motion.div>
            )}
          </AnimatePresence>
        </Flex>
      </Flex>
    );
  };

  const drawerTitle =
    entryDrawer?.mode === 'view' && entryDetail ? (
      <Flex vertical gap={1}>
        <Typography.Text
          type="secondary"
          style={{ fontSize: 11.5, lineHeight: 1.3, fontWeight: 400 }}
        >
          记忆库条目
        </Typography.Text>
        <Typography.Text strong style={{ fontSize: 15.5, lineHeight: 1.35 }} ellipsis>
          {entryDetail.name}
        </Typography.Text>
      </Flex>
    ) : entryDrawer?.mode === 'edit' ? (
      `编辑条目：${entryDrawer.name}`
    ) : entryDrawer?.mode === 'create' ? (
      '新建记忆条目'
    ) : (
      (entryDrawer?.mode === 'view' ? entryDrawer.name : '') ?? ''
    );

  const entryOverContent = Array.from(entryDraft.content).length > 20_000;

  return (
    <MotionFlex
      vertical
      gap={14}
      className="settings-view"
      key={snapshot ? 'ready' : 'loading'}
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      transition={FADE_IN_TRANSITION}
    >
      <div className="settings-view-header">
        <div>
          <Typography.Title level={2} className="settings-view-title">
            记忆管理
          </Typography.Title>
          <Typography.Text type="secondary">
            查看和编辑核心记忆 MEMORY.md、用户画像 USER.md，以及记忆库条目；默认只读渲染，点「编辑」进入修改。
          </Typography.Text>
        </div>
        <Button icon={<ReloadOutlined />} loading={loading} onClick={requestReloadMemory}>
          刷新
        </Button>
      </div>

      {!snapshot && error ? (
        <UiEmptyState
          tone="danger"
          icon={<CloseCircleOutlined />}
          title="读取记忆失败"
          description={error}
          actions={
            <Button icon={<ReloadOutlined />} loading={loading} onClick={() => void load()}>
              重试
            </Button>
          }
        />
      ) : !snapshot && loading ? (
        <UiCardsSkeleton cards={2} rows={5} />
      ) : snapshot ? (
        <>
          {error && (
            <Alert
              type="error"
              showIcon
              title="刷新记忆失败"
              description={error}
              action={
                <Button size="small" onClick={() => void load()}>
                  重试
                </Button>
              }
            />
          )}
          <Tabs
            activeKey={tab}
            onChange={(key) => setTab(key === 'entries' ? 'entries' : (key as MemoryTargetKey))}
            items={[
              {
                key: 'memory',
                label: '核心记忆',
                children: renderFilePanel('memory'),
              },
              {
                key: 'user',
                label: '用户画像',
                children: renderFilePanel('user'),
              },
              {
                key: 'entries',
                label: `记忆库${snapshot.entries.length > 0 ? ` (${snapshot.entries.length})` : ''}`,
                children: renderEntriesPanel(),
              },
            ]}
          />
        </>
      ) : null}

      <Drawer
        open={entryDrawer !== null}
        onClose={requestCloseDrawer}
        placement="right"
        size="min(94vw, 720px)"
        rootClassName="memory-entry-drawer"
        title={drawerTitle}
        extra={
          entryDrawer?.mode === 'view' ? (
            <Space size={8}>
              <Button
                icon={<EditOutlined />}
                disabled={!entryDetail || entryDetailLoading}
                onClick={beginEditFromView}
              >
                编辑
              </Button>
              <Button
                danger
                icon={<DeleteOutlined />}
                onClick={() => handleDeleteEntry(entryDrawer.name)}
              >
                删除
              </Button>
            </Space>
          ) : entryDrawer ? (
            <Space size={8}>
              <Button onClick={handleCancelDrawerAction} disabled={entrySaving}>
                取消
              </Button>
              <Button
                type="primary"
                icon={<SaveOutlined />}
                loading={entrySaving}
                disabled={entryDetailLoading || !entryDirty || entryOverContent}
                onClick={() => void handleSaveEntry()}
              >
                保存
              </Button>
            </Space>
          ) : null
        }
        styles={{ body: { padding: '16px 20px 28px' } }}
      >
        {entryDrawer && entryDetailLoading ? (
          <UiCardsSkeleton cards={1} rows={5} />
        ) : entryDrawer && entryDetailError ? (
          <UiEmptyState
            compact
            tone="danger"
            icon={<CloseCircleOutlined />}
            title="读取记忆条目失败"
            description={entryDetailError}
            actions={
              <Button size="small" icon={<ReloadOutlined />} onClick={retryLoadEntry}>
                重试
              </Button>
            }
          />
        ) : entryDrawer?.mode === 'view' ? (
          <AnimatePresence mode="wait" initial={false}>
            <motion.div
              key={`entry-view-${entryDetail?.name ?? entryDrawer.name}`}
              className="memory-drawer-pane"
              initial={reduceMotion ? false : { opacity: 0, y: 4 }}
              animate={{ opacity: 1, y: 0 }}
              exit={reduceMotion ? undefined : { opacity: 0, y: -3 }}
              transition={{ duration: 0.16, ease: EASE_OUT }}
            >
              {entryDetail ? renderEntryView(entryDetail) : null}
            </motion.div>
          </AnimatePresence>
        ) : entryDrawer ? (
          <AnimatePresence mode="wait" initial={false}>
            <motion.div
              key={`entry-edit-${entryDrawer.mode}`}
              className="memory-drawer-pane"
              initial={reduceMotion ? false : { opacity: 0, y: 4 }}
              animate={{ opacity: 1, y: 0 }}
              exit={reduceMotion ? undefined : { opacity: 0, y: -3 }}
              transition={{ duration: 0.16, ease: EASE_OUT }}
            >
              {renderEntryEditor()}
            </motion.div>
          </AnimatePresence>
        ) : null}
      </Drawer>
    </MotionFlex>
  );
}
