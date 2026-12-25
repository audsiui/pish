import { useState, type RefObject } from 'react';
import {
  Alert,
  App as AntdApp,
  Button,
  Dropdown,
  Flex,
  Input,
  Segmented,
  Space,
  Spin,
  Switch,
  Tag,
  Tooltip,
  Typography,
} from 'antd';
import {
  ArrowLeftOutlined,
  CheckOutlined,
  CloseCircleOutlined,
  CodeOutlined,
  CopyOutlined,
  DeleteOutlined,
  EditOutlined,
  ExperimentOutlined,
  FileTextOutlined,
  MoreOutlined,
  PlusOutlined,
  ReloadOutlined,
  SaveOutlined,
} from '@ant-design/icons';
import { LOCALE } from './messages';
import { formatBytes, formatDateTime, formatRelativeTime } from './format';
import { Markdown } from './Markdown';
import { UiCardsSkeleton, UiEmptyState, UiSkeleton } from './UiPrimitives';
import { validateSkillName } from './utils/validation';
import {
  DEFAULT_MD_PREVIEW,
  SKILL_MD_CHAR_LIMIT,
  charCount,
  composeSkillMd,
  fileLanguage,
  isMarkdownPath,
  splitFrontmatter,
  type CreateState,
  type EditState,
} from './skillsModel';
import type {
  SkillCatalogEntry,
  SkillDetail,
  SkillFileContent,
} from './types';

function CodeBlockView({ text, lang }: { text: string; lang: string }) {
  const { message } = AntdApp.useApp();
  const [copied, setCopied] = useState(false);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      message.error('复制失败，请手动选择内容复制');
    }
  };
  return (
    <div className="md skill-code-md">
      <div className="md-code">
        <div className="md-code-head">
          <span className="md-code-lang">{lang || 'text'}</span>
          <Button
            type="text"
            size="small"
            className="md-copy-btn"
            icon={copied ? <CheckOutlined /> : <CopyOutlined />}
            onClick={() => void copy()}
            aria-label="复制文件内容"
          >
            {copied ? '已复制' : '复制'}
          </Button>
        </div>
        <pre>
          <code>{text}</code>
        </pre>
      </div>
    </div>
  );
}

interface SkillEditorPanelProps {
  panelRef: RefObject<HTMLElement | null>;
  catalogEmpty: boolean;
  creating: CreateState | null;
  selectedKey: string | null;
  detail: SkillDetail | null;
  detailLoading: boolean;
  detailError: string | null;
  fileSelection: string;
  activeFile: SkillFileContent | null;
  currentFileLoading: boolean;
  currentFileError: string | null;
  currentFileContent: string;
  editDisabledReason: string | undefined;
  editing: EditState | null;
  editDirty: boolean;
  savingEdit: boolean;
  editError: string | null;
  autoLoadSaving: boolean;
  creatingSaving: boolean;
  createError: string | null;
  createErrorKind: 'validation' | 'save';
  onBackToList: () => void;
  onOpenCreate: () => void;
  onRetryDetail: () => void;
  onRetryFile: () => void;
  onSelectFile: (path: string) => void;
  onBeginEdit: () => void;
  onCancelEdit: () => void;
  onSaveEdit: () => void;
  onEditingChange: (updater: (previous: EditState | null) => EditState | null) => void;
  onEditErrorChange: (message: string | null) => void;
  onToggleAutoLoad: (entry: SkillDetail | SkillCatalogEntry, checked: boolean) => void;
  onDelete: () => void;
  onCancelCreate: () => void;
  onSaveCreate: () => void;
  onCreatingChange: (updater: (previous: CreateState | null) => CreateState | null) => void;
  onCreateErrorChange: (message: string | null) => void;
  onCreateErrorKindChange: (kind: 'validation' | 'save') => void;
}

export function SkillEditorPanel({
  panelRef,
  catalogEmpty,
  creating,
  selectedKey,
  detail,
  detailLoading,
  detailError,
  fileSelection,
  activeFile,
  currentFileLoading,
  currentFileError,
  currentFileContent,
  editDisabledReason,
  editing,
  editDirty,
  savingEdit,
  editError,
  autoLoadSaving,
  creatingSaving,
  createError,
  createErrorKind,
  onBackToList,
  onOpenCreate,
  onRetryDetail,
  onRetryFile,
  onSelectFile,
  onBeginEdit,
  onCancelEdit,
  onSaveEdit,
  onEditingChange,
  onEditErrorChange,
  onToggleAutoLoad,
  onDelete,
  onCancelCreate,
  onSaveCreate,
  onCreatingChange,
  onCreateErrorChange,
  onCreateErrorKindChange,
}: SkillEditorPanelProps) {
  const overLimitForDetail = editing ? charCount(editing.draft) > SKILL_MD_CHAR_LIMIT : false;
  const createBodyOverLimit = creating ? charCount(creating.body) > SKILL_MD_CHAR_LIMIT : false;
  // Keep the previously rendered file visible while another file loads so
  // switching tabs never collapses page height and resets the outer scroll.
  // Adjusting state during render converges immediately once the snapshot
  // matches the currently displayed file (no effect-driven extra render).
  const [lastShownFile, setLastShownFile] = useState<{
    skillKey: string;
    path: string;
    content: string;
    binary: boolean;
  } | null>(null);
  const shownBinary = Boolean(activeFile?.binary);
  if (
    detail &&
    !detailLoading &&
    !detailError &&
    !editing &&
    !currentFileLoading &&
    !currentFileError &&
    (lastShownFile === null ||
      lastShownFile.skillKey !== detail.key ||
      lastShownFile.path !== fileSelection ||
      lastShownFile.content !== currentFileContent ||
      lastShownFile.binary !== shownBinary)
  ) {
    setLastShownFile({
      skillKey: detail.key,
      path: fileSelection,
      content: currentFileContent,
      binary: shownBinary,
    });
  }
  const renderFileContent = (content: string, path: string, skillMd: boolean) => {
    if (isMarkdownPath(path)) {
      if (skillMd) {
        const { front, body } = splitFrontmatter(content);
        return (
          <div className="memory-reader skill-reader">
            {front && <pre className="skill-frontmatter">{front}</pre>}
            {body.trim() ? (
              <Markdown text={body} />
            ) : (
              <Typography.Text type="secondary">（无正文）</Typography.Text>
            )}
          </div>
        );
      }
      return (
        <div className="memory-reader skill-reader">
          <Markdown text={content || '（空文件）'} />
        </div>
      );
    }
    return <CodeBlockView text={content} lang={fileLanguage(path)} />;
  };

  const renderEditBody = () => {
    if (!editing) return null;
    const countNumber = charCount(editing.draft);
    const count = countNumber.toLocaleString(LOCALE);
    const overLimit = countNumber > SKILL_MD_CHAR_LIMIT;
    return (
      <div className="skill-edit-area">
        <div className="skill-edit-toolbar">
          <Segmented
            size="small"
            value={editing.tab}
            aria-label="编辑或预览"
            options={[
              { label: '编辑', value: 'edit' },
              { label: '预览', value: 'preview' },
            ]}
            onChange={(value) =>
              onEditingChange((prev) =>
                prev ? { ...prev, tab: value === 'preview' ? 'preview' : 'edit' } : prev,
              )
            }
          />
          <Typography.Text type={overLimit ? 'danger' : 'secondary'} className="ui-text-meta">
            {editing.filePath === 'SKILL.md'
              ? `${count} / 100,000 字符 · frontmatter 的 name 必须等于技能名，description 不能为空`
              : `${count} 字符`}
          </Typography.Text>
        </div>
        {editError && (
          <Alert
            type="error"
            showIcon
            closable
            onClose={() => onEditErrorChange(null)}
            title="保存失败"
            description={editError}
          />
        )}
        {editing.tab === 'edit' ? (
          <div className="skill-edit-pane">
            <Input.TextArea
              className="skill-editor"
              value={editing.draft}
              spellCheck={false}
              autoSize={{ minRows: 16, maxRows: 40 }}
              aria-label={`编辑 ${editing.filePath}`}
              onChange={(event) =>
                onEditingChange((prev) =>
                  prev ? { ...prev, draft: event.target.value } : prev,
                )
              }
            />
          </div>
        ) : (
          <div className="skill-edit-pane">
            <div className="skill-preview-frame">
              {editing.draft.trim() ? (
                renderFileContent(
                  editing.draft,
                  editing.filePath,
                  editing.filePath === 'SKILL.md',
                )
              ) : (
                <Typography.Text type="secondary">（内容为空）</Typography.Text>
              )}
            </div>
          </div>
        )}
      </div>
    );
  };

  const renderDetailBody = () => {
    if (!detail) return null;
    const loadingPrevious =
      currentFileLoading &&
      lastShownFile &&
      lastShownFile.skillKey === detail.key &&
      lastShownFile.path !== fileSelection
        ? lastShownFile
        : null;
    return (
      <>
        <div className="skill-detail-head">
          <Flex align="flex-start" justify="space-between" gap={10} wrap="wrap">
            <Flex vertical gap={3} style={{ minWidth: 0, flex: '1 1 240px' }}>
              <Flex align="center" gap={8} wrap="wrap">
                <Button
                  type="text"
                  size="small"
                  className="skills-detail-back"
                  icon={<ArrowLeftOutlined />}
                  aria-label="返回技能列表"
                  onClick={onBackToList}
                />
                <Typography.Title level={5} className="skill-detail-name">
                  {detail.name}
                </Typography.Title>
                <Tag style={{ margin: 0 }}>{detail.category === 'general' ? '通用' : detail.category}</Tag>
                {!detail.available && (
                  <Tag color="warning" style={{ margin: 0 }}>
                    不可用
                  </Tag>
                )}
                {detail.autoLoad && (
                  <Tag color="processing" style={{ margin: 0 }}>
                    自动加载
                  </Tag>
                )}
              </Flex>
              <Typography.Text type="secondary" style={{ fontSize: 13, lineHeight: 1.5 }}>
                {detail.description || '（无描述）'}
              </Typography.Text>
              <Typography.Text
                code
                copyable
                style={{ fontSize: 12, wordBreak: 'break-all', alignSelf: 'flex-start' }}
              >
                {detail.path}
              </Typography.Text>
            </Flex>
            {editing ? (
              <Space size={8} wrap>
                {editDirty && (
                  <Tag color="blue" style={{ margin: 0 }}>
                    有未保存更改
                  </Tag>
                )}
                <Button onClick={onCancelEdit} disabled={savingEdit}>
                  取消
                </Button>
                <Button
                  type="primary"
                  icon={<SaveOutlined />}
                  loading={savingEdit}
                  disabled={!editDirty || overLimitForDetail}
                  onClick={onSaveEdit}
                >
                  保存
                </Button>
              </Space>
            ) : (
              <Space size={8} wrap align="center">
                <Flex align="center" gap={6}>
                  <Typography.Text type="secondary" className="ui-text-meta">
                    自动加载
                  </Typography.Text>
                  <Tooltip title="启用 skills 工具集的会话启动时全文注入该技能；修改后需重启 daemon 生效。">
                    <Switch
                      size="small"
                      checked={detail.autoLoad}
                      loading={autoLoadSaving}
                      aria-label="自动加载技能"
                      onChange={(checked) => onToggleAutoLoad(detail, checked)}
                    />
                  </Tooltip>
                </Flex>
                <Tooltip title={editDisabledReason}>
                  <span>
                    <Button
                      icon={<EditOutlined />}
                      disabled={Boolean(editDisabledReason)}
                      onClick={onBeginEdit}
                    >
                      编辑
                    </Button>
                  </span>
                </Tooltip>
                <Dropdown
                  trigger={['click']}
                  menu={{
                    items: [
                      {
                        key: 'delete',
                        label: '删除技能',
                        icon: <DeleteOutlined />,
                        danger: true,
                      },
                    ],
                    onClick: ({ key }) => {
                      if (key === 'delete') onDelete();
                    },
                  }}
                >
                  <Button type="text" icon={<MoreOutlined />} aria-label="更多技能操作" />
                </Dropdown>
              </Space>
            )}
          </Flex>
          <Flex wrap gap={6} align="center" className="skill-meta-row">
            <Tag style={{ margin: 0 }}>查看 {detail.usage.viewCount} 次</Tag>
            <Tag style={{ margin: 0 }}>使用 {detail.usage.useCount} 次</Tag>
            {detail.usage.createdBy === 'agent' && <Tag style={{ margin: 0 }}>agent 创建</Tag>}
            {detail.usage.lastUsedAt && (
              <Typography.Text
                type="secondary"
                className="ui-text-meta"
                title={formatDateTime(detail.usage.lastUsedAt)}
              >
                最近使用 {formatRelativeTime(detail.usage.lastUsedAt)}
              </Typography.Text>
            )}
            {detail.platforms.length > 0 && (
              <Tag style={{ margin: 0 }}>平台：{detail.platforms.join(' / ')}</Tag>
            )}
            {detail.requiresToolsets.length > 0 && (
              <Tag color="processing" style={{ margin: 0 }}>
                需要工具集：{detail.requiresToolsets.join('、')}
              </Tag>
            )}
            {detail.requiresTools.length > 0 && (
              <Tag color="processing" style={{ margin: 0 }}>
                需要工具：{detail.requiresTools.join('、')}
              </Tag>
            )}
            {detail.fallbackForToolsets.length > 0 && (
              <Tag color="warning" style={{ margin: 0 }}>
                回退工具集：{detail.fallbackForToolsets.join('、')}
              </Tag>
            )}
            {detail.fallbackForTools.length > 0 && (
              <Tag color="warning" style={{ margin: 0 }}>
                回退工具：{detail.fallbackForTools.join('、')}
              </Tag>
            )}
          </Flex>
          {!detail.available && (
            <Alert
              type="warning"
              showIcon
              title="当前不可用"
              description={detail.unavailableReason ?? '当前平台或工具集条件不满足。'}
            />
          )}
        </div>
        <div className="skill-file-tabs" role="group" aria-label="技能文件">
          <button
            type="button"
            aria-pressed={fileSelection === 'SKILL.md'}
            className={`skill-file-tab${fileSelection === 'SKILL.md' ? ' is-active' : ''}`}
            onClick={() => onSelectFile('SKILL.md')}
          >
            <FileTextOutlined aria-hidden="true" />
            <span>SKILL.md</span>
          </button>
          {detail.files.map((file) => (
            <button
              key={file.path}
              type="button"
              aria-pressed={fileSelection === file.path}
              className={`skill-file-tab${fileSelection === file.path ? ' is-active' : ''}`}
              title={`${file.path} · ${formatBytes(file.bytes)}`}
              onClick={() => onSelectFile(file.path)}
            >
              {isMarkdownPath(file.path) ? (
                <FileTextOutlined aria-hidden="true" />
              ) : (
                <CodeOutlined aria-hidden="true" />
              )}
              <span>{file.path}</span>
            </button>
          ))}
        </div>
        {editing ? (
          renderEditBody()
        ) : (
          <div
            key={detail.key}
            className="skill-file-body"
            role="region"
            aria-label={`技能文件内容：${fileSelection}`}
          >
              {currentFileLoading ? (
                loadingPrevious ? (
                  <div className="skill-file-loading-preserve" aria-busy="true">
                    <div className="skill-file-loading-note" role="status">
                      <Spin size="small" />
                      <span>正在加载 {fileSelection}…</span>
                    </div>
                    <div className="skill-file-previous" aria-hidden="true" inert>
                      {loadingPrevious.binary ? (
                        <Typography.Text type="secondary">
                          （上一个文件为二进制预览）
                        </Typography.Text>
                      ) : (
                        renderFileContent(
                          loadingPrevious.content,
                          loadingPrevious.path,
                          loadingPrevious.path === 'SKILL.md',
                        )
                      )}
                    </div>
                  </div>
                ) : (
                  <div className="skill-file-skeleton" aria-hidden="true">
                    <UiSkeleton width="32%" height={16} />
                    <UiSkeleton width="88%" height={12} />
                    <UiSkeleton width="76%" height={12} />
                    <UiSkeleton width="58%" height={12} />
                  </div>
                )
              ) : currentFileError ? (
                <UiEmptyState
                  compact
                  tone="danger"
                  icon={<CloseCircleOutlined />}
                  title="读取文件失败"
                  description={currentFileError}
                  actions={
                    <Button size="small" icon={<ReloadOutlined />} onClick={onRetryFile}>
                      重试
                    </Button>
                  }
                />
              ) : activeFile?.binary ? (
                <UiEmptyState
                  compact
                  icon={<FileTextOutlined />}
                  title="二进制文件"
                  description={`${fileSelection}（${formatBytes(activeFile.bytes)}）不支持预览，可在本地打开。`}
                />
              ) : (
                <>
                  {activeFile?.truncated && (
                    <Alert
                      type="warning"
                      showIcon
                      title="文件过大，仅显示前 100,000 字符"
                      description="为避免卡顿，当前文件只读展示，编辑请在本地进行。"
                      style={{ marginBottom: 12 }}
                    />
                  )}
                  {renderFileContent(
                    currentFileContent,
                    fileSelection,
                    fileSelection === 'SKILL.md',
                  )}
                </>
              )}
          </div>
        )}
      </>
    );
  };

  const renderCreateBody = () => {
    if (!creating) return null;
    const previewContent = composeSkillMd(
      creating.name.trim() || 'my-skill',
      creating.description.trim() || '一句话说明技能',
      creating.body || DEFAULT_MD_PREVIEW,
    );
    const front = splitFrontmatter(previewContent).front;
    return (
      <>
        <div className="skill-detail-head">
          <Flex align="center" justify="space-between" gap={10} wrap="wrap">
            <Flex align="center" gap={8}>
              <Button
                type="text"
                size="small"
                className="skills-detail-back"
                icon={<ArrowLeftOutlined />}
                aria-label="返回技能列表"
                onClick={onBackToList}
              />
              <Typography.Title level={5} className="skill-detail-name">
                新建技能
              </Typography.Title>
            </Flex>
            <Space size={8} wrap>
              <Button onClick={onCancelCreate} disabled={creatingSaving}>
                取消
              </Button>
              <Button
                type="primary"
                icon={<SaveOutlined />}
                loading={creatingSaving}
                disabled={createBodyOverLimit}
                onClick={onSaveCreate}
              >
                创建技能
              </Button>
            </Space>
          </Flex>
        </div>
        {createError && (
          <Alert
            type="error"
            showIcon
            closable
            onClose={() => onCreateErrorChange(null)}
            title={createErrorKind === 'validation' ? '校验失败' : '创建失败'}
            description={createError}
          />
        )}
        <Flex vertical gap={12} className="skill-form">
          <Flex gap={10} wrap="wrap">
            <label className="skill-field" style={{ flex: '1 1 190px' }}>
              <Typography.Text strong>名称</Typography.Text>
              <Input
                value={creating.name}
                aria-label="技能名称"
                placeholder="例如 code-review"
                maxLength={64}
                autoFocus
                onChange={(event) =>
                  onCreatingChange((prev) =>
                    prev ? { ...prev, name: event.target.value } : prev,
                  )
                }
                onBlur={() => {
                  if (!creating.name.trim()) return;
                  const error = validateSkillName(creating.name);
                  onCreateErrorKindChange('validation');
                  onCreateErrorChange(error);
                }}
              />
              <Typography.Text type="secondary" className="ui-text-meta">
                小写字母或数字开头，只含小写字母、数字、. _ -，最长 64 字符。
              </Typography.Text>
            </label>
            <label className="skill-field" style={{ flex: '1 1 190px' }}>
              <Typography.Text strong>分类（可选）</Typography.Text>
              <Input
                value={creating.category}
                aria-label="技能分类"
                placeholder="例如 devops 或 devops/ci"
                onChange={(event) =>
                  onCreatingChange((prev) =>
                    prev ? { ...prev, category: event.target.value } : prev,
                  )
                }
              />
              <Typography.Text type="secondary" className="ui-text-meta">
                最多 2 段，决定技能在列表中的分组。
              </Typography.Text>
            </label>
          </Flex>
          <label className="skill-field">
            <Typography.Text strong>描述</Typography.Text>
            <Input
              value={creating.description}
              aria-label="技能描述"
              placeholder="一句话说明何时使用这个技能"
              maxLength={1024}
              showCount
              onChange={(event) =>
                onCreatingChange((prev) =>
                  prev ? { ...prev, description: event.target.value } : prev,
                )
              }
            />
          </label>
          <div className="skill-edit-toolbar">
            <Segmented
              size="small"
              value={creating.tab}
              aria-label="编辑或预览"
              options={[
                { label: '编辑正文', value: 'edit' },
                { label: '预览', value: 'preview' },
              ]}
              onChange={(value) =>
                onCreatingChange((prev) =>
                  prev ? { ...prev, tab: value === 'preview' ? 'preview' : 'edit' } : prev,
                )
              }
            />
            <Typography.Text
              type={createBodyOverLimit ? 'danger' : 'secondary'}
              className="ui-text-meta"
            >
              {charCount(creating.body).toLocaleString(LOCALE)} / 100,000 字符
            </Typography.Text>
          </div>
          {creating.tab === 'edit' ? (
            <div className="skill-edit-pane">
              <Input.TextArea
                className="skill-editor"
                value={creating.body}
                spellCheck={false}
                autoSize={{ minRows: 12, maxRows: 30 }}
                placeholder="支持 Markdown，例如使用步骤、检查清单与示例。"
                aria-label="技能正文"
                onChange={(event) =>
                  onCreatingChange((prev) =>
                    prev ? { ...prev, body: event.target.value } : prev,
                  )
                }
              />
              <Typography.Text type="secondary" className="ui-text-meta">
                创建后可在编辑模式修改完整 SKILL.md（平台与工具集条件等 frontmatter）。
              </Typography.Text>
            </div>
          ) : (
            <div className="skill-edit-pane">
              <div className="skill-preview-frame">
                <pre className="skill-frontmatter">{front}</pre>
                <div className="memory-reader skill-reader">
                  {creating.body.trim() ? (
                    <Markdown text={creating.body} />
                  ) : (
                    <Typography.Text type="secondary">（正文为空）</Typography.Text>
                  )}
                </div>
              </div>
            </div>
          )}
        </Flex>
      </>
    );
  };

  return (
    <section className="skills-detail-panel" aria-label="技能详情" ref={panelRef}>
      {creating ? (
        renderCreateBody()
      ) : !selectedKey ? (
        <div className="skills-detail-empty">
          <UiEmptyState
            compact
            icon={<ExperimentOutlined />}
            title={catalogEmpty ? '技能库为空' : '选择一个技能'}
            description={
              catalogEmpty
                ? '新建一个技能，或让 agent 在会话中用 skill_manage 创建。'
                : '从左侧列表选择一个技能，查看 SKILL.md 与引用文件。'
            }
            actions={
              catalogEmpty ? (
                <Button type="primary" icon={<PlusOutlined />} onClick={onOpenCreate}>
                  新建技能
                </Button>
              ) : undefined
            }
          />
        </div>
      ) : detailLoading ? (
        <div className="skill-detail-loading">
          <Button
            type="text"
            size="small"
            className="skills-detail-back"
            icon={<ArrowLeftOutlined />}
            aria-label="返回技能列表"
            onClick={onBackToList}
          />
          <UiCardsSkeleton cards={1} rows={5} />
        </div>
      ) : detailError ? (
        <div className="skill-detail-loading">
          <Button
            type="text"
            size="small"
            className="skills-detail-back"
            icon={<ArrowLeftOutlined />}
            aria-label="返回技能列表"
            onClick={onBackToList}
          />
          <UiEmptyState
            compact
            tone="danger"
            icon={<CloseCircleOutlined />}
            title="读取技能失败"
            description={detailError}
            actions={
              <Button
                size="small"
                icon={<ReloadOutlined />}
                onClick={onRetryDetail}
              >
                重试
              </Button>
            }
          />
        </div>
      ) : detail ? (
        renderDetailBody()
      ) : null}
    </section>
  );
}
