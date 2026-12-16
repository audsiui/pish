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
import { UiEmptyState, UiLoadingState } from './UiState';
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
  const [tab, setTab] = useState<MemoryTargetKey | 'refs'>('memory');
  const [drafts, setDrafts] = useState<Partial<Record<MemoryTargetKey, string[]>>>({});
  const [savingTarget, setSavingTarget] = useState<MemoryTargetKey | null>(null);
  const [refEditor, setRefEditor] = useState<{ mode: 'create' } | { mode: 'edit'; name: string } | null>(
    null,
  );
  const [refDraft, setRefDraft] = useState({ name: '', description: '', content: '' });
  const [refLoading, setRefLoading] = useState(false);
  const [refSaving, setRefSaving] = useState(false);
  const [refError, setRefError] = useState<string | null>(null);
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

  const openCreateRef = () => {
    setRefEditor({ mode: 'create' });
    setRefDraft({ name: '', description: '', content: '' });
    setRefError(null);
  };

  const openEditRef = async (name: string) => {
    setRefEditor({ mode: 'edit', name });
    setRefDraft({ name, description: '', content: '' });
    setRefError(null);
    setRefLoading(true);
    try {
      const detail = await backend.getMemoryRef(name);
      if (disposedRef.current) return;
      setRefDraft({ name: detail.name, description: detail.description, content: detail.content });
    } catch (err) {
      if (!disposedRef.current) setRefError(describeError(err));
    } finally {
      if (!disposedRef.current) setRefLoading(false);
    }
  };

  const handleSaveRef = async () => {
    if (!refEditor || refSaving) return;
    const name = refDraft.name.trim();
    if (!name || !refDraft.description.trim() || !refDraft.content.trim()) {
      setRefError('名称、描述和正文都不能为空');
      return;
    }
    setRefSaving(true);
    setRefError(null);
    try {
      const next = await backend.saveMemoryRef({
        name,
        description: refDraft.description.trim(),
        content: refDraft.content,
      });
      if (disposedRef.current) return;
      setSnapshot(next);
      setRefEditor(null);
      message.success('记忆引用已保存');
    } catch (err) {
      if (!disposedRef.current) setRefError(describeError(err));
    } finally {
      if (!disposedRef.current) setRefSaving(false);
    }
  };

  const handleDeleteRef = (name: string) => {
    modal.confirm({
      title: `删除记忆引用 ${name}？`,
      content: '删除后引用文件会从 refs 目录移除，确定继续？',
      okText: '删除',
      cancelText: '取消',
      centered: true,
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          const next = await backend.deleteMemoryRef(name);
          if (disposedRef.current) return;
          setSnapshot(next);
          message.success('记忆引用已删除');
        } catch (err) {
          message.error(`删除失败：${describeError(err)}`);
        }
      },
    });
  };

  const entriesFor = (target: MemoryTargetKey) =>
    drafts[target] ?? snapshot?.[target].entries ?? [];

  const refsPanel = snapshot ? (
    <Flex vertical gap={12}>
      <Flex align="center" justify="space-between" gap={10} wrap="wrap">
        <Flex vertical gap={2} style={{ minWidth: 0 }}>
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            引用资料按需加载，不占用核心记忆字符预算；单文件上限{' '}
            {snapshot.maxRefBytes} 字节。
          </Typography.Text>
          <Typography.Text code copyable style={{ fontSize: 11, wordBreak: 'break-all' }}>
            {snapshot.refsDir}
          </Typography.Text>
        </Flex>
        <Button type="primary" icon={<PlusOutlined />} onClick={openCreateRef}>
          新建引用
        </Button>
      </Flex>
      {snapshot.refs.length === 0 ? (
        <UiEmptyState
          compact
          icon={<FileTextOutlined />}
          title="暂无记忆引用"
          description="把需要按需查阅的详细资料写成引用，模型会在相关时用 memory_view 读取。"
          actions={
            <Button icon={<PlusOutlined />} onClick={openCreateRef}>
              新建引用
            </Button>
          }
        />
      ) : (
        <Flex vertical gap={8}>
          {snapshot.refs.map((ref) => (
            <Card
              key={ref.name}
              size="small"
              className="memory-ref-card"
              styles={{ body: { padding: '10px 12px' } }}
            >
              <Flex align="flex-start" justify="space-between" gap={12} wrap="wrap">
                <Flex vertical gap={3} style={{ minWidth: 0, flex: '1 1 240px' }}>
                  <Typography.Text strong>{ref.name}</Typography.Text>
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                    {ref.description || '（无描述）'}
                  </Typography.Text>
                  <Typography.Text type="secondary" style={{ fontSize: 11.5 }}>
                    {ref.bytes < 1024 ? `${ref.bytes} B` : `${(ref.bytes / 1024).toFixed(1)} KB`}
                  </Typography.Text>
                </Flex>
                <Space size={6}>
                  <Button
                    size="small"
                    icon={<EditOutlined />}
                    onClick={() => void openEditRef(ref.name)}
                  >
                    编辑
                  </Button>
                  <Button
                    size="small"
                    danger
                    icon={<DeleteOutlined />}
                    onClick={() => handleDeleteRef(ref.name)}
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

  return (
    <Flex vertical gap={14} className="settings-view">
      <div className="settings-view-header">
        <div>
          <Typography.Title level={4} className="settings-view-title">
            记忆管理
          </Typography.Title>
          <Typography.Text type="secondary">
            查看和编辑核心记忆 MEMORY.md、用户画像 USER.md，以及按需加载的记忆引用资料。
          </Typography.Text>
        </div>
        <Button
          icon={<ReloadOutlined />}
          loading={loading}
          onClick={() => void load()}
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
        <Flex align="center" justify="center" style={{ minHeight: 220 }}>
          <UiLoadingState title="正在读取记忆…" description="MEMORY.md、USER.md 与引用资料" />
        </Flex>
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
            onChange={(key) => setTab(key === 'refs' ? 'refs' : (key as MemoryTargetKey))}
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
                key: 'refs',
                label: `引用资料${snapshot.refs.length > 0 ? ` (${snapshot.refs.length})` : ''}`,
                children: refsPanel,
              },
            ]}
          />
        </>
      ) : null}

      <Drawer
        open={refEditor !== null}
        onClose={() => setRefEditor(null)}
        placement="right"
        size="min(94vw, 560px)"
        rootClassName="memory-ref-drawer"
        title={refEditor?.mode === 'edit' ? `编辑引用：${refEditor.name}` : '新建记忆引用'}
        extra={
          <Space size={8}>
            <Button onClick={() => setRefEditor(null)}>取消</Button>
            <Button
              type="primary"
              loading={refSaving}
              disabled={refLoading}
              onClick={() => void handleSaveRef()}
            >
              保存
            </Button>
          </Space>
        }
        styles={{ body: { padding: '14px 18px 24px' } }}
      >
        <Flex vertical gap={12}>
          {refError && (
            <Alert
              type="error"
              showIcon
              closable
              onClose={() => setRefError(null)}
              title="保存失败"
              description={refError}
            />
          )}
          <Flex vertical gap={4}>
            <Typography.Text strong>名称</Typography.Text>
            <Input
              value={refDraft.name}
              disabled={refEditor?.mode === 'edit'}
              placeholder="例如 deploy-prod"
              onChange={(event) =>
                setRefDraft((prev) => ({ ...prev, name: event.target.value }))
              }
            />
            <Typography.Text type="secondary" style={{ fontSize: 11.5 }}>
              小写字母或数字开头，只含小写字母、数字、. _ -，最长 64 字符。
            </Typography.Text>
          </Flex>
          <Flex vertical gap={4}>
            <Typography.Text strong>描述</Typography.Text>
            <Input
              value={refDraft.description}
              placeholder="一句话说明这个引用里有什么"
              maxLength={200}
              showCount
              onChange={(event) =>
                setRefDraft((prev) => ({ ...prev, description: event.target.value }))
              }
            />
          </Flex>
          <Flex vertical gap={4}>
            <Typography.Text strong>正文</Typography.Text>
            <Input.TextArea
              value={refDraft.content}
              disabled={refLoading}
              autoSize={{ minRows: 12, maxRows: 24 }}
              placeholder="引用正文（Markdown）；frontmatter 由系统自动生成"
              onChange={(event) =>
                setRefDraft((prev) => ({ ...prev, content: event.target.value }))
              }
            />
          </Flex>
        </Flex>
      </Drawer>
    </Flex>
  );
}
