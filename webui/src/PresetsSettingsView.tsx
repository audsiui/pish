import { useEffect, useRef, useState } from 'react';
import {
  Alert,
  App as AntdApp,
  Button,
  Card,
  Drawer,
  Flex,
  Input,
  Space,
  Tag,
  Tooltip,
  Typography,
} from 'antd';
import {
  CloseCircleOutlined,
  DeleteOutlined,
  EditOutlined,
  IdcardOutlined,
  PlusOutlined,
  ReloadOutlined,
  UploadOutlined,
} from '@ant-design/icons';
import type { GatewayBackend } from './gatewayBackend';
import { FADE_IN_TRANSITION, scrollBehavior } from './motionUi';
import { MotionFlex } from './MotionFlex';
import { UiCardsSkeleton, UiEmptyState } from './UiPrimitives';
import { useResource } from './hooks/useResource';
import { useUnsavedChangesGuard } from './unsavedGuard';
import { notifySettingsChanged, subscribeSettingsChanged } from './settingsEvents';
import { describeError, prefixedError } from './utils/errors';
import { parsePresetJson, presetNameFromFileName } from './utils/presetImport';
import { validatePresetName } from './utils/validation';
import type { PresetMessageInfo, PresetsListResult } from './types';

interface PairDraft {
  user: string;
  assistant: string;
  reasoning: string;
}

function pairsFromMessages(messages: PresetMessageInfo[]): PairDraft[] {
  const pairs: PairDraft[] = [];
  for (let index = 0; index < messages.length; index += 2) {
    pairs.push({
      user: messages[index]?.content ?? '',
      assistant: messages[index + 1]?.content ?? '',
      reasoning: messages[index + 1]?.reasoning ?? '',
    });
  }
  return pairs.length > 0 ? pairs : [{ user: '', assistant: '', reasoning: '' }];
}

function pairsSignature(pairs: PairDraft[]): string {
  return pairs
    .map((pair) => `${pair.user}\u0000${pair.assistant}\u0000${pair.reasoning}`)
    .join('\u0001');
}

function messagesFromPairs(pairs: PairDraft[]): PresetMessageInfo[] {
  const messages: PresetMessageInfo[] = [];
  for (const pair of pairs) {
    messages.push({ role: 'user', content: pair.user });
    messages.push({
      role: 'assistant',
      content: pair.assistant,
      ...(pair.reasoning.trim() ? { reasoning: pair.reasoning } : {}),
    });
  }
  return messages;
}

export function PresetsSettingsView({
  backend,
  onOpenRuntime,
}: {
  backend: GatewayBackend;
  onOpenRuntime: () => void;
}) {
  const { message, modal } = AntdApp.useApp();
  const {
    data,
    setData,
    loading,
    error,
    reload: loadPresets,
    isDisposed,
  } = useResource<PresetsListResult>(() => backend.listPresets(), 'presets');
  const [editor, setEditor] = useState<{ mode: 'create' } | { mode: 'edit'; name: string } | null>(
    null,
  );
  const [nameDraft, setNameDraft] = useState('');
  const [pairs, setPairs] = useState<PairDraft[]>([]);
  const [editorBaseline, setEditorBaseline] = useState<{
    name: string;
    pairs: string;
  } | null>(null);
  const [editorLoading, setEditorLoading] = useState(false);
  const [editorSaving, setEditorSaving] = useState(false);
  const [activatingTarget, setActivatingTarget] = useState<string | null>(null);
  const [importing, setImporting] = useState(false);
  const [editorError, setEditorError] = useState<{
    kind: 'validation' | 'load' | 'save' | 'import';
    message: string;
  } | null>(null);
  const editorRequestRef = useRef(0);
  const activatingRef = useRef(false);
  const skipNextSettingsEventRef = useRef(false);
  const editorTargetRef = useRef<string | null>(null);
  const importInputRef = useRef<HTMLInputElement | null>(null);

  const invalidateEditorRequest = () => {
    editorRequestRef.current += 1;
    editorTargetRef.current = null;
  };

  const closeEditor = () => {
    invalidateEditorRequest();
    setEditor(null);
    setEditorBaseline(null);
    setEditorLoading(false);
    setImporting(false);
    setEditorError(null);
  };

  const handleImportFile = async (file: File | undefined) => {
    if (!file) return;
    const requestId = editorRequestRef.current;
    setImporting(true);
    setEditorError(null);
    try {
      const raw = await file.text();
      const importedPairs = pairsFromMessages(parsePresetJson(raw));
      const inferredName = presetNameFromFileName(file.name);
      if (isDisposed() || requestId !== editorRequestRef.current) return;
      setPairs(importedPairs);
      if (inferredName) {
        setNameDraft((prev) => (prev.trim() ? prev : inferredName));
      }
      message.success('已解析 JSON，请确认内容后点击“保存”提交');
    } catch (err) {
      if (!isDisposed() && requestId === editorRequestRef.current) {
        setEditorError({ kind: 'import', message: describeError(err) });
      }
    } finally {
      if (!isDisposed() && requestId === editorRequestRef.current) {
        setImporting(false);
      }
    }
  };

  const load = async () => {
    await loadPresets();
  };

  const openCreate = () => {
    const initialPairs = [{ user: '', assistant: '', reasoning: '' }];
    invalidateEditorRequest();
    setEditor({ mode: 'create' });
    setNameDraft('');
    setPairs(initialPairs);
    setEditorBaseline({ name: '', pairs: pairsSignature(initialPairs) });
    setEditorError(null);
    setEditorLoading(false);
  };

  const openEdit = async (name: string) => {
    const requestId = ++editorRequestRef.current;
    editorTargetRef.current = name;
    setEditor({ mode: 'edit', name });
    setNameDraft(name);
    setPairs([]);
    setEditorBaseline(null);
    setEditorError(null);
    setEditorLoading(true);
    try {
      const detail = await backend.getPreset(name);
      if (
        isDisposed() ||
        requestId !== editorRequestRef.current ||
        editorTargetRef.current !== name
      ) {
        return;
      }
      const loadedPairs = pairsFromMessages(detail.messages);
      setPairs(loadedPairs);
      setEditorBaseline({ name, pairs: pairsSignature(loadedPairs) });
    } catch (err) {
      if (
        !isDisposed() &&
        requestId === editorRequestRef.current &&
        editorTargetRef.current === name
      ) {
        setEditorError({ kind: 'load', message: describeError(err) });
      }
    } finally {
      if (
        !isDisposed() &&
        requestId === editorRequestRef.current &&
        editorTargetRef.current === name
      ) {
        setEditorLoading(false);
      }
    }
  };

  const focusEditorField = (label: string) => {
    window.requestAnimationFrame(() => {
      const element = document.querySelector<HTMLElement>(`[aria-label="${label}"]`);
      if (!element) return;
      element.scrollIntoView({ behavior: scrollBehavior(), block: 'center' });
      element.focus({ preventScroll: true });
    });
  };

  const handleSaveEditor = async () => {
    if (!editor || editorSaving) return;
    const name = nameDraft.trim();
    const nameError = validatePresetName(name);
    if (nameError) {
      setEditorError({ kind: 'validation', message: nameError });
      focusEditorField('预设名');
      return;
    }
    if (pairs.length === 0) {
      setEditorError({ kind: 'validation', message: '至少需要一轮对话' });
      return;
    }
    const invalidPairIndex = pairs.findIndex(
      (pair) => !pair.user.trim() || !pair.assistant.trim(),
    );
    if (invalidPairIndex >= 0) {
      setEditorError({
        kind: 'validation',
        message: '每一轮的用户消息和助手消息都不能为空',
      });
      const pair = pairs[invalidPairIndex];
      const label = pair && !pair.user.trim()
        ? `第 ${invalidPairIndex + 1} 轮用户消息`
        : `第 ${invalidPairIndex + 1} 轮助手回复`;
      focusEditorField(label);
      return;
    }
    setEditorSaving(true);
    setEditorError(null);
    try {
      const next = await backend.savePreset(name, messagesFromPairs(pairs));
      if (isDisposed()) return;
      setData(next);
      closeEditor();
      skipNextSettingsEventRef.current = true;
      notifySettingsChanged();
      message.success('预设已保存');
    } catch (err) {
      if (!isDisposed()) {
        setEditorError({ kind: 'save', message: describeError(err) });
      }
    } finally {
      if (!isDisposed()) setEditorSaving(false);
    }
  };

  const handleActivate = async (name: string) => {
    if (activatingRef.current || activatingTarget !== null) return;
    activatingRef.current = true;
    setActivatingTarget(name || '__deactivate__');
    try {
      const next = await backend.activatePreset(name);
      if (isDisposed()) return;
      setData(next);
      skipNextSettingsEventRef.current = true;
      notifySettingsChanged();
      const label = name ? `已设为当前预设：${name}` : '已停用预设';
      message.success(next.restartRequired ? `${label}；重启 daemon 后生效` : label);
    } catch (err) {
      message.error(prefixedError('切换预设失败', err));
    } finally {
      activatingRef.current = false;
      if (!isDisposed()) setActivatingTarget(null);
    }
  };

  const handleDelete = (name: string) => {
    modal.confirm({
      title: `删除预设 ${name}？`,
      content: '删除后对应 presets/<name>.json 会被移除，确定继续？',
      okText: '删除',
      cancelText: '取消',
      centered: true,
      okButtonProps: { danger: true },
      onOk: async () => {
        try {
          const next = await backend.deletePreset(name);
          if (isDisposed()) return;
          setData(next);
          skipNextSettingsEventRef.current = true;
          notifySettingsChanged();
          message.success('预设已删除');
        } catch (err) {
          message.error(prefixedError('删除失败', err));
        }
      },
    });
  };

  const updatePair = (index: number, patch: Partial<PairDraft>) => {
    setPairs((prev) =>
      prev.map((pair, current) => (current === index ? { ...pair, ...patch } : pair)),
    );
  };

  const editorDirty =
    editor !== null &&
    !editorLoading &&
    editorBaseline !== null &&
    (nameDraft !== editorBaseline.name || pairsSignature(pairs) !== editorBaseline.pairs);

  useUnsavedChangesGuard(editorDirty);

  const editorDirtyRef = useRef(editorDirty);
  useEffect(() => {
    editorDirtyRef.current = editorDirty;
  }, [editorDirty]);

  useEffect(
    () =>
      subscribeSettingsChanged(() => {
        if (skipNextSettingsEventRef.current) {
          skipNextSettingsEventRef.current = false;
          return;
        }
        // Silently refresh the preset list on external changes; useResource reload
        // never touches editor draft state, but stay conservative while dirty.
        if (!editorDirtyRef.current && !isDisposed()) {
          void loadPresets({ quiet: true });
        }
      }),
    [isDisposed, loadPresets],
  );

  const confirmReplaceEditor = (proceed: () => void) => {
    if (editorSaving) return;
    if (!editorDirty) {
      proceed();
      return;
    }
    modal.confirm({
      title: '放弃未保存的人格预设？',
      content: '当前人格预设的修改尚未保存，继续操作将丢失这些修改。',
      okText: '放弃修改',
      cancelText: '继续编辑',
      okButtonProps: { danger: true },
      centered: true,
      zIndex: 1200,
      onOk: proceed,
    });
  };

  const requestCloseEditor = () => confirmReplaceEditor(closeEditor);

  return (
    <MotionFlex
      vertical
      gap={14}
      className="settings-view"
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      transition={FADE_IN_TRANSITION}
    >
      <div className="settings-view-header">
        <div>
          <Typography.Title level={2} className="settings-view-title">
            人格预设
          </Typography.Title>
          <Typography.Text type="secondary" className="settings-view-desc">
            预设是注入到新会话开头的示例对话，决定人格与说话方式；新建会话时生效。
          </Typography.Text>
        </div>
        <Space size={8} wrap>
          <Button icon={<ReloadOutlined />} loading={loading} onClick={() => void load()}>
            刷新
          </Button>
          <Button
            icon={<UploadOutlined />}
            onClick={() =>
              confirmReplaceEditor(() => {
                openCreate();
                importInputRef.current?.click();
              })
            }
          >
            导入 JSON
          </Button>
          <Button
            type="primary"
            icon={<PlusOutlined />}
            onClick={() => confirmReplaceEditor(openCreate)}
          >
            新建预设
          </Button>
        </Space>
      </div>

      <input
        ref={importInputRef}
        type="file"
        accept=".json,application/json"
        aria-label="选择预设 JSON 文件"
        style={{ display: 'none' }}
        onChange={(event) => {
          const file = event.target.files?.[0];
          event.target.value = '';
          void handleImportFile(file);
        }}
      />

      {data?.restartRequired && (
        <Alert
          type="warning"
          showIcon
          title="预设配置已修改，重启 daemon 后生效"
          description="切换当前启用的预设需要重启 daemon；编辑预设内容则对之后新建的会话立即生效。"
          action={
            <Button size="small" onClick={onOpenRuntime}>
              前往运行与维护
            </Button>
          }
        />
      )}

      {!data && error ? (
        <UiEmptyState
          tone="danger"
          icon={<CloseCircleOutlined />}
          title="读取预设失败"
          description={error}
          actions={
            <Button icon={<ReloadOutlined />} loading={loading} onClick={() => void load()}>
              重试
            </Button>
          }
        />
      ) : !data && loading ? (
        <UiCardsSkeleton cards={2} rows={4} />
      ) : data ? (
        <>
          {error && (
            <Alert
              type="error"
              showIcon
              title="刷新预设失败"
              description={error}
              action={
                <Button size="small" onClick={() => void load()}>
                  重试
                </Button>
              }
            />
          )}
          <Card size="small" className="preset-active-card">
            <Flex align="center" justify="space-between" gap={10} wrap="wrap">
              <Flex align="center" gap={8} wrap="wrap">
                <Typography.Text strong>当前启用的预设</Typography.Text>
                {data.active ? (
                  <Tag
                    variant="filled"
                    style={{
                      margin: 0,
                      background: 'var(--accent-soft)',
                      color: 'var(--accent-text)',
                      borderColor: 'transparent',
                    }}
                  >
                    {data.active}
                  </Tag>
                ) : (
                  <Tag style={{ margin: 0 }}>未启用</Tag>
                )}
                <Typography.Text type="secondary" className="ui-text-meta">
                  新会话创建时注入开场对话
                </Typography.Text>
              </Flex>
              {data.active && (
                <Button
                  size="small"
                  loading={activatingTarget === '__deactivate__'}
                  disabled={activatingTarget !== null}
                  onClick={() => void handleActivate('')}
                >
                  停用预设
                </Button>
              )}
            </Flex>
          </Card>

          {data.presets.length === 0 ? (
            <UiEmptyState
              compact
              icon={<IdcardOutlined />}
              title="暂无预设"
              description="新建一个预设，用几轮示例对话定义助手的人格与说话方式。"
              actions={
                <Button
                  icon={<PlusOutlined />}
                  onClick={() => confirmReplaceEditor(openCreate)}
                >
                  新建预设
                </Button>
              }
            />
          ) : (
            <Flex vertical gap={10}>
              {data.presets.map((preset) => (
                <Card
                  key={preset.name}
                  size="small"
                  className="preset-card"
                  styles={{ body: { padding: '10px 12px' } }}
                >
                  <Flex align="flex-start" justify="space-between" gap={12} wrap="wrap">
                    <Flex vertical gap={4} style={{ minWidth: 0, flex: '1 1 260px' }}>
                      <Flex align="center" gap={8} wrap="wrap">
                        <Typography.Text strong>{preset.name}</Typography.Text>
                        {preset.active && (
                          <Tag
                            variant="filled"
                            style={{
                              margin: 0,
                              background: 'var(--accent-soft)',
                              color: 'var(--accent-text)',
                              borderColor: 'transparent',
                            }}
                          >
                            当前
                          </Tag>
                        )}
                        {preset.error && (
                          <Tag color="error" style={{ margin: 0 }}>
                            格式错误
                          </Tag>
                        )}
                      </Flex>
                      {preset.error ? (
                        <Typography.Text type="danger" className="ui-text-meta">
                          {preset.error}
                        </Typography.Text>
                      ) : (
                        <Typography.Text type="secondary" className="ui-text-meta">
                          {preset.messageCount} 条消息 · {preset.chars} 字符
                        </Typography.Text>
                      )}
                    </Flex>
                    <Space size={6} wrap>
                      {!preset.active && !preset.error && (
                        <Button
                          size="small"
                          type="primary"
                          ghost
                          loading={activatingTarget === preset.name}
                          disabled={activatingTarget !== null}
                          onClick={() => void handleActivate(preset.name)}
                        >
                          设为当前
                        </Button>
                      )}
                      {!preset.error && (
                        <Button
                          size="small"
                          icon={<EditOutlined />}
                          onClick={() =>
                            confirmReplaceEditor(() => void openEdit(preset.name))
                          }
                        >
                          编辑
                        </Button>
                      )}
                      <Tooltip title={preset.active ? '当前启用的预设不能删除' : undefined}>
                        <Button
                          size="small"
                          danger
                          icon={<DeleteOutlined />}
                          disabled={preset.active}
                          onClick={() => handleDelete(preset.name)}
                        >
                          删除
                        </Button>
                      </Tooltip>
                    </Space>
                  </Flex>
                </Card>
              ))}
            </Flex>
          )}
        </>
      ) : null}

      <Drawer
        open={editor !== null}
        onClose={requestCloseEditor}
        placement="right"
        size="min(94vw, 680px)"
        rootClassName="preset-editor-drawer"
        title={editor?.mode === 'edit' ? `编辑预设：${editor.name}` : '新建人格预设'}
        footer={
          <Flex justify="flex-end" gap={8} className="drawer-action-footer">
            <Button onClick={requestCloseEditor}>取消</Button>
            <Button
              type="primary"
              loading={editorSaving}
              disabled={editorLoading || importing || !editorDirty}
              onClick={() => void handleSaveEditor()}
            >
              保存
            </Button>
          </Flex>
        }
        styles={{ body: { padding: '14px 18px 24px' } }}
      >
        <Flex vertical gap={12}>
          {editorError && (
            <Alert
              type="error"
              showIcon
              closable
              onClose={() => setEditorError(null)}
              title={
                editorError.kind === 'validation'
                  ? '预设校验失败'
                  : editorError.kind === 'load'
                    ? '加载预设失败'
                    : editorError.kind === 'import'
                      ? '导入 JSON 失败'
                      : '保存失败'
              }
              description={editorError.message}
            />
          )}
          <Flex vertical gap={4}>
            <Typography.Text strong>预设名</Typography.Text>
            <Input
              value={nameDraft}
              aria-label="预设名"
              disabled={editor?.mode === 'edit'}
              placeholder="例如 default 或 concise"
              onChange={(event) => setNameDraft(event.target.value)}
              onBlur={() => {
                if (!nameDraft.trim()) return;
                const nameError = validatePresetName(nameDraft);
                setEditorError(
                  nameError ? { kind: 'validation', message: nameError } : null,
                );
              }}
            />
            <Typography.Text type="secondary" className="ui-text-meta">
              只能包含 ASCII 字母、数字、- 和 _，最长 64 字符；对应 presets/&lt;name&gt;.json。
              可导入顶层为消息数组的 JSON 文件，解析后点击“保存”提交。
            </Typography.Text>
          </Flex>

          {editorLoading ? (
            <UiCardsSkeleton cards={1} rows={5} />
          ) : (
            <Flex vertical gap={10}>
              {pairs.map((pair, index) => (
                <Card
                  key={index}
                  size="small"
                  className="preset-pair-card"
                  title={`第 ${index + 1} 轮对话`}
                  extra={
                    <Button
                      type="text"
                      size="small"
                      danger
                      icon={<DeleteOutlined />}
                      disabled={pairs.length === 1}
                      aria-label={`删除第 ${index + 1} 轮对话`}
                      onClick={() =>
                        setPairs((prev) => prev.filter((_, current) => current !== index))
                      }
                    />
                  }
                  styles={{ body: { padding: '10px 12px' } }}
                >
                  <Flex vertical gap={8}>
                    <Flex vertical gap={4}>
                      <Typography.Text type="secondary" className="ui-text-meta">
                        用户消息
                      </Typography.Text>
                      <Input.TextArea
                        value={pair.user}
                        aria-label={`第 ${index + 1} 轮用户消息`}
                        autoSize={{ minRows: 2, maxRows: 6 }}
                        placeholder="示例用户会说什么？"
                        onChange={(event) => updatePair(index, { user: event.target.value })}
                      />
                    </Flex>
                    <Flex vertical gap={4}>
                      <Typography.Text type="secondary" className="ui-text-meta">
                        助手回复
                      </Typography.Text>
                      <Input.TextArea
                        value={pair.assistant}
                        aria-label={`第 ${index + 1} 轮助手回复`}
                        autoSize={{ minRows: 2, maxRows: 6 }}
                        placeholder="助手应该如何回应？"
                        onChange={(event) => updatePair(index, { assistant: event.target.value })}
                      />
                    </Flex>
                    <Flex vertical gap={4}>
                      <Typography.Text type="secondary" className="ui-text-meta">
                        思考过程（可选，仅 assistant）
                      </Typography.Text>
                      <Input.TextArea
                        value={pair.reasoning}
                        aria-label={`第 ${index + 1} 轮思考过程`}
                        autoSize={{ minRows: 1, maxRows: 6 }}
                        placeholder="可留空；写入示例回复的 reasoning"
                        onChange={(event) => updatePair(index, { reasoning: event.target.value })}
                      />
                    </Flex>
                  </Flex>
                </Card>
              ))}
              <Flex gap={8} wrap="wrap">
                <Button
                  icon={<PlusOutlined />}
                  onClick={() =>
                    setPairs((prev) => [...prev, { user: '', assistant: '', reasoning: '' }])
                  }
                >
                  添加一轮对话
                </Button>
                <Button
                  icon={<UploadOutlined />}
                  loading={importing}
                  onClick={() => importInputRef.current?.click()}
                >
                  导入 JSON
                </Button>
              </Flex>
            </Flex>
          )}
        </Flex>
      </Drawer>
    </MotionFlex>
  );
}
