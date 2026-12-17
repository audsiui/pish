import { useEffect, useRef, useState } from 'react';
import {
  Alert,
  App as AntdApp,
  Button,
  Card,
  Drawer,
  Flex,
  Input,
  Progress,
  Space,
  Tabs,
  Tag,
  Typography,
} from 'antd';
import {
  CloseCircleOutlined,
  DeleteOutlined,
  EditOutlined,
  FileTextOutlined,
  PlusOutlined,
  ReloadOutlined,
  RollbackOutlined,
  SaveOutlined,
} from '@ant-design/icons';
import type { GatewayBackend } from './gatewayBackend';
import { FADE_IN_TRANSITION, MotionFlex } from './motionUi';
import { UiCardsSkeleton, UiEmptyState } from './UiState';
import { useUnsavedChangesGuard } from './unsavedGuard';
import type { MemoryFileInfo, MemorySnapshot } from './types';

type MemoryTargetKey = 'memory' | 'user';

function describeError(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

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

function MemoryEntriesPanel({
  file,
  entries,
  onChange,
  onReset,
  onSave,
  saving,
}: {
  file: MemoryFileInfo;
  entries: string[];
  onChange: (entries: string[]) => void;
  onReset: () => void;
  onSave: () => void;
  saving: boolean;
}) {
  const chars = draftChars(entries);
  const overBudget = chars > file.limit;
  const hasEmpty = entries.some((entry) => entry.trim() === '');
  const dirty = normalizeEntries(entries).join('\n§\n') !== file.entries.join('\n§\n');
  const percent = file.limit > 0 ? Math.min(100, (chars / file.limit) * 100) : 0;

  return (
    <Flex vertical gap={12}>
      <Card size="small" className="memory-budget-card">
        <Flex vertical gap={8}>
          <Flex align="center" justify="space-between" gap={12} wrap="wrap">
            <Flex vertical gap={2} style={{ minWidth: 0 }}>
              <Typography.Text strong>{file.filename}</Typography.Text>
              <Typography.Text code copyable style={{ fontSize: 11, wordBreak: 'break-all' }}>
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

      {entries.length === 0 ? (
        <UiEmptyState
          compact
          icon={<FileTextOutlined />}
          title="暂无条目"
          description="点击“添加条目”写入第一条记忆；保存后模型在后续会话中会看到它。"
        />
      ) : (
        <Flex vertical gap={8}>
          {entries.map((entry, index) => (
            <Card
              key={index}
              size="small"
              className="memory-entry-card"
              styles={{ body: { padding: '10px 12px' } }}
            >
              <Flex vertical gap={6}>
                <Flex align="center" justify="space-between" gap={8}>
                  <Typography.Text type="secondary" style={{ fontSize: 11.5 }}>
                    条目 {index + 1}
                  </Typography.Text>
                  <Button
                    type="text"
                    size="small"
                    danger
                    icon={<DeleteOutlined />}
                    aria-label={`删除条目 ${index + 1}`}
                    onClick={() => onChange(entries.filter((_, current) => current !== index))}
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
          ))}
        </Flex>
      )}

      <Flex align="center" justify="space-between" gap={10} wrap="wrap">
        <Button icon={<PlusOutlined />} onClick={() => onChange([...entries, ''])}>
          添加条目
        </Button>
        <Space size={8} wrap>
          {hasEmpty && (
            <Typography.Text type="danger" style={{ fontSize: 12 }}>
              存在空白条目，请填写或删除
            </Typography.Text>
          )}
          <Tag color={dirty ? 'blue' : 'default'} style={{ margin: 0 }}>
            {dirty ? '有未保存更改' : '无更改'}
          </Tag>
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
      </Flex>
    </Flex>
  );
}

export function MemorySettingsView({ backend }: { backend: GatewayBackend }) {
  const { message, modal } = AntdApp.useApp();
  const [snapshot, setSnapshot] = useState<MemorySnapshot | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [tab, setTab] = useState<MemoryTargetKey | 'entries'>('memory');
  const [drafts, setDrafts] = useState<Partial<Record<MemoryTargetKey, string[]>>>({});
  const [savingTarget, setSavingTarget] = useState<MemoryTargetKey | null>(null);
  const [entryEditor, setEntryEditor] = useState<
    { mode: 'create' } | { mode: 'edit'; name: string } | null
  >(null);
  const [entryDraft, setEntryDraft] = useState({ name: '', description: '', content: '' });
  const [entryBaseline, setEntryBaseline] = useState<{
    name: string;
    description: string;
    content: string;
  } | null>(null);
  const [entryLoading, setEntryLoading] = useState(false);
  const [entrySaving, setEntrySaving] = useState(false);
  const [entryError, setEntryError] = useState<string | null>(null);
  const disposedRef = useRef(false);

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

  const openCreateEntry = () => {
    const empty = { name: '', description: '', content: '' };
    setEntryEditor({ mode: 'create' });
    setEntryDraft(empty);
    setEntryBaseline(empty);
    setEntryError(null);
  };

  const openEditEntry = async (name: string) => {
    setEntryEditor({ mode: 'edit', name });
    setEntryDraft({ name, description: '', content: '' });
    setEntryBaseline(null);
    setEntryError(null);
    setEntryLoading(true);
    try {
      const detail = await backend.getMemoryEntry(name);
      if (disposedRef.current) return;
      const loaded = {
        name: detail.name,
        description: detail.description,
        content: detail.content,
      };
      setEntryDraft(loaded);
      setEntryBaseline(loaded);
    } catch (err) {
      if (!disposedRef.current) setEntryError(describeError(err));
    } finally {
      if (!disposedRef.current) setEntryLoading(false);
    }
  };

  const handleSaveEntry = async () => {
    if (!entryEditor || entrySaving) return;
    const name = entryDraft.name.trim();
    if (!name || !entryDraft.description.trim() || !entryDraft.content.trim()) {
      setEntryError('名称、描述和正文都不能为空');
      return;
    }
    setEntrySaving(true);
    setEntryError(null);
    try {
      const next = await backend.saveMemoryEntry({
        name,
        description: entryDraft.description.trim(),
        content: entryDraft.content,
      });
      if (disposedRef.current) return;
      setSnapshot(next);
      setEntryEditor(null);
      setEntryBaseline(null);
      message.success('记忆条目已保存');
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
      onOk: async () => {
        try {
          const next = await backend.deleteMemoryEntry(name);
          if (disposedRef.current) return;
          setSnapshot(next);
          message.success('记忆条目已删除');
        } catch (err) {
          message.error(`删除失败：${describeError(err)}`);
        }
      },
    });
  };

  const entriesFor = (target: MemoryTargetKey) =>
    drafts[target] ?? snapshot?.[target].entries ?? [];

  const entriesPanel = snapshot ? (
    <Flex vertical gap={12}>
      <Flex align="center" justify="space-between" gap={10} wrap="wrap">
        <Flex vertical gap={2} style={{ minWidth: 0 }}>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            记忆条目存于本地 SQLite，可用 memory_search / memory_view 按需检索；
            {snapshot.embeddingEnabled
              ? '已配置 embedding，关键词与语义检索已启用。'
              : '未配置 embedding，当前仅关键词检索。'}
          </Typography.Text>
          <Typography.Text code copyable style={{ fontSize: 11, wordBreak: 'break-all' }}>
            {snapshot.dbPath}
          </Typography.Text>
        </Flex>
        <Button type="primary" icon={<PlusOutlined />} onClick={openCreateEntry}>
          新建条目
        </Button>
      </Flex>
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
      ) : (
        <Flex vertical gap={8}>
          {snapshot.entries.map((entry) => (
            <Card
              key={entry.name}
              size="small"
              className="memory-entry-card"
              styles={{ body: { padding: '10px 12px' } }}
            >
              <Flex align="flex-start" justify="space-between" gap={12} wrap="wrap">
                <Flex vertical gap={3} style={{ minWidth: 0, flex: '1 1 240px' }}>
                  <Typography.Text strong>{entry.name}</Typography.Text>
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                    {entry.description || '（无描述）'}
                  </Typography.Text>
                  <Typography.Text type="secondary" style={{ fontSize: 11.5 }}>
                    {entry.bytes < 1024
                      ? `${entry.bytes} B`
                      : `${(entry.bytes / 1024).toFixed(1)} KB`}
                  </Typography.Text>
                </Flex>
                <Space size={6}>
                  <Button
                    size="small"
                    icon={<EditOutlined />}
                    onClick={() => void openEditEntry(entry.name)}
                  >
                    编辑
                  </Button>
                  <Button
                    size="small"
                    danger
                    icon={<DeleteOutlined />}
                    onClick={() => handleDeleteEntry(entry.name)}
                  >
                    删除
                  </Button>
                </Space>
              </Flex>
            </Card>
          ))}
        </Flex>
      )}
    </Flex>
  ) : null;

  const renderFilePanel = (target: MemoryTargetKey) => {
    if (!snapshot) return null;
    return (
      <MemoryEntriesPanel
        file={snapshot[target]}
        entries={entriesFor(target)}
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
    entryEditor !== null &&
    !entryLoading &&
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

  const requestCloseEntryEditor = () => {
    if (entrySaving) return;
    if (!entryDirty) {
      setEntryEditor(null);
      setEntryBaseline(null);
      return;
    }
    modal.confirm({
      title: '放弃未保存的记忆条目？',
      content: '当前条目的修改尚未保存，关闭后将丢失。',
      okText: '放弃修改',
      cancelText: '继续编辑',
      okButtonProps: { danger: true },
      centered: true,
      zIndex: 1200,
      onOk: () => {
        setEntryEditor(null);
        setEntryBaseline(null);
      },
    });
  };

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
          <Typography.Title level={4} className="settings-view-title">
            记忆管理
          </Typography.Title>
          <Typography.Text type="secondary">
            查看和编辑核心记忆 MEMORY.md、用户画像 USER.md，以及记忆库条目。
          </Typography.Text>
        </div>
        <Button
          icon={<ReloadOutlined />}
          loading={loading}
          onClick={requestReloadMemory}
        >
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
                children: entriesPanel,
              },
            ]}
          />
        </>
      ) : null}

      <Drawer
        open={entryEditor !== null}
        onClose={requestCloseEntryEditor}
        placement="right"
        size="min(94vw, 560px)"
        rootClassName="memory-entry-drawer"
        title={entryEditor?.mode === 'edit' ? `编辑条目：${entryEditor.name}` : '新建记忆条目'}
        extra={
          <Space size={8}>
            <Button onClick={requestCloseEntryEditor}>取消</Button>
            <Button
              type="primary"
              loading={entrySaving}
              disabled={entryLoading}
              onClick={() => void handleSaveEntry()}
            >
              保存
            </Button>
          </Space>
        }
        styles={{ body: { padding: '14px 18px 24px' } }}
      >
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
              disabled={entryEditor?.mode === 'edit'}
              placeholder="例如 deploy-prod"
              onChange={(event) =>
                setEntryDraft((prev) => ({ ...prev, name: event.target.value }))
              }
            />
            <Typography.Text type="secondary" style={{ fontSize: 11.5 }}>
              小写字母或数字开头，只含小写字母、数字、. _ -，最长 64 字符。
            </Typography.Text>
          </Flex>
          <Flex vertical gap={4}>
            <Typography.Text strong>描述</Typography.Text>
            <Input
              value={entryDraft.description}
              placeholder="一句话说明这个条目里有什么"
              maxLength={200}
              showCount
              onChange={(event) =>
                setEntryDraft((prev) => ({ ...prev, description: event.target.value }))
              }
            />
          </Flex>
          <Flex vertical gap={4}>
            <Typography.Text strong>正文</Typography.Text>
            <Input.TextArea
              value={entryDraft.content}
              disabled={entryLoading}
              autoSize={{ minRows: 12, maxRows: 24 }}
              placeholder="条目正文（Markdown）"
              onChange={(event) =>
                setEntryDraft((prev) => ({ ...prev, content: event.target.value }))
              }
            />
          </Flex>
        </Flex>
      </Drawer>
    </MotionFlex>
  );
}
