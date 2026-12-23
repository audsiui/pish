import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Alert,
  App as AntdApp,
  Button,
  Dropdown,
  Flex,
  Input,
  Segmented,
  Space,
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
  SearchOutlined,
  ThunderboltOutlined,
  WarningOutlined,
} from '@ant-design/icons';
import { AnimatePresence, motion, useReducedMotion } from 'motion/react';
import type { GatewayBackend } from './gatewayBackend';
import { formatBytes, formatDateTime, formatRelativeTime } from './format';
import { Markdown } from './Markdown';
import { EASE_OUT, FADE_IN_TRANSITION, MotionFlex } from './motionUi';
import { UiCardsSkeleton, UiEmptyState, UiSkeleton } from './UiState';
import { useUnsavedChangesGuard } from './unsavedGuard';
import { describeError } from './utils/errors';
import { validateSkillName } from './utils/validation';
import type {
  SkillCatalogEntry,
  SkillDetail,
  SkillFileContent,
  SkillUsageInfo,
} from './types';

const SKILL_MD_CHAR_LIMIT = 100_000;
const MAX_SKILL_BYTES = 1_048_576;
const DEFAULT_MD_PREVIEW = '';

function charCount(text: string): number {
  return Array.from(text).length;
}

function categoryLabel(category: string): string {
  return category === 'general' ? '通用' : category;
}

function isMarkdownPath(path: string): boolean {
  return /\.md$/i.test(path);
}

function fileLanguage(path: string): string {
  const extension = path.split('.').pop()?.toLowerCase() ?? '';
  const map: Record<string, string> = {
    py: 'python',
    js: 'javascript',
    ts: 'typescript',
    sh: 'bash',
    bash: 'bash',
    rb: 'ruby',
    yml: 'yaml',
    json: 'json',
    yaml: 'yaml',
    tex: 'tex',
  };
  return map[extension] ?? (extension || 'text');
}

function usageSummary(usage: SkillUsageInfo): string {
  const parts: string[] = [];
  if (usage.useCount > 0) parts.push(`用过 ${usage.useCount} 次`);
  if (usage.viewCount > 0 && usage.useCount === 0) parts.push(`查看 ${usage.viewCount} 次`);
  if (usage.createdBy === 'agent') parts.push('agent 创建');
  return parts.length > 0 ? parts.join(' · ') : '尚未使用';
}

/** Mirror the list grouping order so the first entry is the first visible row. */
function orderCatalog(entries: SkillCatalogEntry[]): SkillCatalogEntry[] {
  return [...entries].sort((left, right) => {
    if (left.category === 'general' && right.category !== 'general') return -1;
    if (right.category === 'general' && left.category !== 'general') return 1;
    return (
      left.category.localeCompare(right.category) ||
      left.name.localeCompare(right.name) ||
      left.key.localeCompare(right.key)
    );
  });
}

function splitFrontmatter(content: string): { front: string; body: string } {
  const text = content.startsWith('\uFEFF') ? content.slice(1) : content;
  const lines = text.split('\n');
  if (lines[0]?.trim() !== '---') return { front: '', body: content };
  for (let index = 1; index < lines.length; index += 1) {
    if (lines[index].trim() === '---') {
      return {
        front: lines.slice(1, index).join('\n'),
        body: lines
          .slice(index + 1)
          .join('\n')
          .replace(/^\n+/, ''),
      };
    }
  }
  return { front: '', body: content };
}

function composeSkillMd(name: string, description: string, body: string): string {
  const safeName = JSON.stringify(name.trim());
  const safeDescription = JSON.stringify(description.trim().replace(/\s+/g, ' '));
  return `---\nname: ${safeName}\ndescription: ${safeDescription}\n---\n\n${body.trim()}\n`;
}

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

interface EditState {
  filePath: string;
  draft: string;
  baseline: string;
  tab: 'edit' | 'preview';
}

interface CreateState {
  name: string;
  category: string;
  description: string;
  body: string;
  tab: 'edit' | 'preview';
}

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
  const narrowRef = useRef(
    typeof window !== 'undefined' && window.matchMedia('(max-width: 900px)').matches,
  );
  const [catalog, setCatalog] = useState<SkillCatalogEntry[] | null>(null);
  const [loadingCatalog, setLoadingCatalog] = useState(true);
  const [catalogError, setCatalogError] = useState<string | null>(null);
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [query, setQuery] = useState('');
  const [categoryFilter, setCategoryFilter] = useState('all');
  const [detail, setDetail] = useState<SkillDetail | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [detailError, setDetailError] = useState<string | null>(null);
  const [fileSelection, setFileSelection] = useState('SKILL.md');
  const [fileCache, setFileCache] = useState<Record<string, SkillFileContent>>({});
  const [fileLoading, setFileLoading] = useState(false);
  const [fileError, setFileError] = useState<string | null>(null);
  const [editing, setEditing] = useState<EditState | null>(null);
  const [savingEdit, setSavingEdit] = useState(false);
  const [editError, setEditError] = useState<string | null>(null);
  const [creating, setCreating] = useState<CreateState | null>(null);
  const [creatingSaving, setCreatingSaving] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);
  const [autoLoadSaving, setAutoLoadSaving] = useState(false);
  const [restartRequired, setRestartRequired] = useState(false);
  const disposedRef = useRef(false);
  const detailSeqRef = useRef(0);
  const fileSeqRef = useRef(0);
  const rootRef = useRef<HTMLDivElement | null>(null);
  const detailPanelRef = useRef<HTMLElement | null>(null);
  const creatingOpen = creating !== null;

  useEffect(() => {
    if (detailPanelRef.current) detailPanelRef.current.scrollTop = 0;
    if (narrowRef.current) {
      const main = rootRef.current?.closest('.settings-main');
      if (main) main.scrollTop = 0;
    }
  }, [selectedKey, creatingOpen, fileSelection]);

  useEffect(() => {
    const media = window.matchMedia('(max-width: 900px)');
    const update = () => {
      narrowRef.current = media.matches;
    };
    media.addEventListener('change', update);
    return () => media.removeEventListener('change', update);
  }, []);

  const loadDetail = async (key: string) => {
    const seq = ++detailSeqRef.current;
    setDetail(null);
    setDetailLoading(true);
    setDetailError(null);
    setEditing(null);
    setEditError(null);
    setFileSelection('SKILL.md');
    setFileCache({});
    setFileLoading(false);
    setFileError(null);
    try {
      const next = await backend.getSkill(key);
      if (disposedRef.current || seq !== detailSeqRef.current) return;
      setDetail(next);
    } catch (error) {
      if (disposedRef.current || seq !== detailSeqRef.current) return;
      setDetailError(describeError(error));
    } finally {
      if (!disposedRef.current && seq === detailSeqRef.current) setDetailLoading(false);
    }
  };

  const loadCatalog = async (showLoading = true) => {
    if (showLoading) {
      setLoadingCatalog(true);
      setCatalogError(null);
    }
    try {
      const entries = orderCatalog(await backend.listSkillCatalog());
      if (disposedRef.current) return;
      setCatalog(entries);
      setCategoryFilter((current) =>
        current === 'all' || entries.some((entry) => entry.category === current) ? current : 'all',
      );
      setSelectedKey((current) => {
        if (current && entries.some((entry) => entry.key === current)) return current;
        if (narrowRef.current) return null;
        return entries[0]?.key ?? null;
      });
    } catch (error) {
      if (!disposedRef.current) setCatalogError(describeError(error));
    } finally {
      if (!disposedRef.current) setLoadingCatalog(false);
    }
  };

  const refreshCatalogOnly = async () => {
    try {
      const entries = orderCatalog(await backend.listSkillCatalog());
      if (disposedRef.current) return;
      setCatalog(entries);
    } catch {
      // Keep the current catalog; the active operation already reported success.
    }
  };

  useEffect(() => {
    disposedRef.current = false;
    // Initial load already starts with loadingCatalog = true, so no sync state update here.
    // eslint-disable-next-line react/set-state-in-effect
    void loadCatalog(false);
    return () => {
      disposedRef.current = true;
    };
    // loadCatalog only touches stable setters and the backend instance
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [backend]);

  useEffect(() => {
    if (!selectedKey) {
      // eslint-disable-next-line react/set-state-in-effect
      setDetail(null);
      // eslint-disable-next-line react/set-state-in-effect
      setDetailError(null);
      // eslint-disable-next-line react/set-state-in-effect
      setDetailLoading(false);
      // eslint-disable-next-line react/set-state-in-effect
      setEditing(null);
      // eslint-disable-next-line react/set-state-in-effect
      setFileSelection('SKILL.md');
      // eslint-disable-next-line react/set-state-in-effect
      setFileCache({});
      return;
    }
    // eslint-disable-next-line react/set-state-in-effect
    void loadDetail(selectedKey);
    // loadDetail is recreated per render but only depends on backend + sequence ref
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selectedKey, backend]);

  const reloadAll = async () => {
    setLoadingCatalog(true);
    setCatalogError(null);
    setEditing(null);
    setEditError(null);
    try {
      const entries = orderCatalog(await backend.listSkillCatalog());
      if (disposedRef.current) return;
      setCatalog(entries);
      setCategoryFilter((current) =>
        current === 'all' || entries.some((entry) => entry.category === current) ? current : 'all',
      );
      const keep =
        selectedKey && entries.some((entry) => entry.key === selectedKey)
          ? selectedKey
          : narrowRef.current
            ? null
            : (entries[0]?.key ?? null);
      if (keep !== selectedKey) {
        setSelectedKey(keep);
      } else if (keep) {
        void loadDetail(keep);
      } else {
        setDetail(null);
      }
    } catch (error) {
      if (!disposedRef.current) setCatalogError(describeError(error));
    } finally {
      if (!disposedRef.current) setLoadingCatalog(false);
    }
  };

  const editDirty = editing !== null && editing.draft !== editing.baseline;
  const createDirty =
    creating !== null &&
    (creating.name !== '' ||
      creating.category !== '' ||
      creating.description !== '' ||
      creating.body !== '');

  useUnsavedChangesGuard(editDirty || createDirty);

  const discardEditing = (action: () => void, contentText = '当前文件的修改尚未保存，确定放弃？') => {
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
        setEditing(null);
        setEditError(null);
        action();
      },
    });
  };

  const discardCreate = (action: () => void, contentText = '正在新建的技能尚未保存，确定放弃？') => {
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

  const selectSkill = (key: string) => {
    if (creating) {
      discardCreate(
        () => {
          if (key !== selectedKey) setSelectedKey(key);
        },
        '切换到技能会丢弃正在新建的内容。',
      );
      return;
    }
    if (editing) {
      discardEditing(
        () => {
          if (key !== selectedKey) setSelectedKey(key);
        },
        '切换到其他技能会丢弃未保存的修改。',
      );
      return;
    }
    if (key !== selectedKey) setSelectedKey(key);
  };

  const loadFile = async (path: string, key: string) => {
    const seq = ++fileSeqRef.current;
    setFileLoading(true);
    setFileError(null);
    try {
      const content = await backend.getSkillFile(key, path);
      if (disposedRef.current || seq !== fileSeqRef.current) return;
      setFileCache((prev) => ({ ...prev, [path]: content }));
    } catch (error) {
      if (disposedRef.current || seq !== fileSeqRef.current) return;
      setFileError(describeError(error));
    } finally {
      if (!disposedRef.current && seq === fileSeqRef.current) setFileLoading(false);
    }
  };

  const selectFile = (path: string) => {
    if (path === fileSelection && !editing) return;
    const apply = () => {
      setEditing(null);
      setEditError(null);
      setFileError(null);
      setFileSelection(path);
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
    setEditError(null);
    setEditing({
      filePath: fileSelection,
      draft: content,
      baseline: content,
      tab: 'edit',
    });
  };

  const requestCancelEdit = () => {
    if (savingEdit) return;
    discardEditing(() => {
      setEditing(null);
    });
  };

  const handleSaveEdit = async () => {
    if (!detail || !editing || savingEdit || !editDirty) return;
    const targetPath = editing.filePath;
    const draft = editing.draft;
    setSavingEdit(true);
    setEditError(null);
    try {
      const saved = await backend.saveSkill({
        name: detail.key,
        filePath: targetPath === 'SKILL.md' ? undefined : targetPath,
        content: draft,
      });
      if (disposedRef.current) return;
      setDetail(saved);
      if (targetPath !== 'SKILL.md') {
        setFileCache((prev) => {
          const copy = { ...prev };
          delete copy[targetPath];
          return copy;
        });
        void loadFile(targetPath, saved.key);
      }
      setEditing(null);
      message.success(`已保存 ${targetPath}`);
      void refreshCatalogOnly();
      onSkillsChanged?.();
    } catch (error) {
      if (!disposedRef.current) setEditError(describeError(error));
    } finally {
      if (!disposedRef.current) setSavingEdit(false);
    }
  };

  const openCreate = () => {
    if (editing) {
      discardEditing(() => {
        setEditing(null);
        setCreateError(null);
        setCreating({
          name: '',
          category: categoryFilter !== 'all' ? categoryFilter : '',
          description: '',
          body: '',
          tab: 'edit',
        });
      }, '开始新建技能会丢弃当前尚未保存的修改。');
      return;
    }
    if (creating) {
      discardCreate(
        () => {
          setCreateError(null);
          setCreating({
            name: '',
            category: categoryFilter !== 'all' ? categoryFilter : '',
            description: '',
            body: '',
            tab: 'edit',
          });
        },
        '重新开始会清空当前填写的内容。',
      );
      return;
    }
    setCreateError(null);
    setCreating({
      name: '',
      category: categoryFilter !== 'all' ? categoryFilter : '',
      description: '',
      body: '',
      tab: 'edit',
    });
  };

  const cancelCreate = () => {
    if (creatingSaving) return;
    discardCreate(() => {
      setCreating(null);
      setCreateError(null);
    });
  };

  const handleCreateSave = async () => {
    if (!creating || creatingSaving) return;
    const name = creating.name.trim();
    const category = creating.category.trim();
    const description = creating.description.trim();
    const nameError = validateSkillName(name);
    if (nameError) {
      setCreateError(nameError);
      return;
    }
    if (!description) {
      setCreateError('请填写技能描述');
      return;
    }
    if (!creating.body.trim()) {
      setCreateError('请填写技能正文');
      return;
    }
    setCreatingSaving(true);
    setCreateError(null);
    try {
      const content = composeSkillMd(name, description, creating.body);
      const created = await backend.createSkill({
        name,
        category: category || undefined,
        content,
      });
      if (disposedRef.current) return;
      setCreating(null);
      const entries = orderCatalog(await backend.listSkillCatalog());
      if (disposedRef.current) return;
      setCatalog(entries);
      setCategoryFilter((current) =>
        current === 'all' || entries.some((entry) => entry.category === current) ? current : 'all',
      );
      setSelectedKey(created.key);
      message.success(`技能 ${created.name} 已创建`);
      onSkillsChanged?.();
    } catch (error) {
      if (!disposedRef.current) setCreateError(describeError(error));
    } finally {
      if (!disposedRef.current) setCreatingSaving(false);
    }
  };

  const toggleAutoLoad = async (entry: SkillDetail | SkillCatalogEntry, checked: boolean) => {
    if (!catalog || autoLoadSaving) return;
    const names = catalog.filter((item) => item.autoLoad).map((item) => item.name);
    const next = checked
      ? Array.from(new Set([...names, entry.name]))
      : names.filter((name) => name !== entry.name);
    setAutoLoadSaving(true);
    try {
      const snapshot = await backend.updateSettings({ 'skills.auto_load': next });
      if (disposedRef.current) return;
      const applied = new Set(next);
      setCatalog((prev) =>
        prev ? prev.map((item) => ({ ...item, autoLoad: applied.has(item.name) })) : prev,
      );
      setDetail((prev) => (prev && prev.name === entry.name ? { ...prev, autoLoad: checked } : prev));
      setRestartRequired(snapshot.restartRequired);
      message.success(
        snapshot.restartRequired ? '已更新自动加载配置；重启 daemon 后生效' : '已更新自动加载配置',
      );
      onAutoLoadChanged?.();
    } catch (error) {
      message.error(`更新自动加载失败：${describeError(error)}`);
    } finally {
      if (!disposedRef.current) setAutoLoadSaving(false);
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
          <Typography.Text code style={{ fontSize: 12, wordBreak: 'break-all' }}>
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
          if (disposedRef.current) return;
          setDetail(null);
          setEditing(null);
          setFileSelection('SKILL.md');
          setFileCache({});
          const entries = orderCatalog(await backend.listSkillCatalog());
          if (disposedRef.current) return;
          setCatalog(entries);
          setCategoryFilter((current) =>
            current === 'all' || entries.some((entry) => entry.category === current)
              ? current
              : 'all',
          );
          const prefer =
            neighbor && entries.some((entry) => entry.key === neighbor)
              ? neighbor
              : narrowRef.current
                ? null
                : (entries[0]?.key ?? null);
          setSelectedKey(prefer);
          message.success(`已删除技能 ${target.name}`);
          if (wasAutoLoad) onAutoLoadChanged?.();
          onSkillsChanged?.();
        } catch (error) {
          message.error(`删除失败：${describeError(error)}`);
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
          setEditing(null);
          setCreating(null);
          setEditError(null);
          setCreateError(null);
          void reloadAll();
        },
      });
      return;
    }
    void reloadAll();
  };

  const backToList = () => {
    if (creating) {
      cancelCreate();
      return;
    }
    if (editing) {
      discardEditing(() => {
        if (narrowRef.current) setSelectedKey(null);
      });
      return;
    }
    if (narrowRef.current) setSelectedKey(null);
  };

  const categories = useMemo(() => {
    const counts = new Map<string, number>();
    for (const item of catalog ?? []) {
      counts.set(item.category, (counts.get(item.category) ?? 0) + 1);
    }
    return Array.from(counts.entries())
      .map(([key, count]) => ({ key, count, label: categoryLabel(key) }))
      .sort((left, right) => {
        if (left.key === 'general') return -1;
        if (right.key === 'general') return 1;
        return left.key.localeCompare(right.key);
      });
  }, [catalog]);

  const normalizedQuery = query.trim().toLowerCase();
  const visibleSkills = useMemo(() => {
    return (catalog ?? []).filter((item) => {
      if (categoryFilter !== 'all' && item.category !== categoryFilter) return false;
      if (!normalizedQuery) return true;
      return (
        item.name.toLowerCase().includes(normalizedQuery) ||
        item.description.toLowerCase().includes(normalizedQuery) ||
        item.category.toLowerCase().includes(normalizedQuery) ||
        item.key.toLowerCase().includes(normalizedQuery)
      );
    });
  }, [catalog, categoryFilter, normalizedQuery]);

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

  const activeFile = fileSelection === 'SKILL.md' ? null : (fileCache[fileSelection] ?? null);
  const currentFileLoading = fileSelection !== 'SKILL.md' && !activeFile && fileLoading;
  const currentFileError = fileSelection !== 'SKILL.md' && !activeFile ? fileError : null;
  const currentFileContent =
    fileSelection === 'SKILL.md' ? (detail?.content ?? '') : (activeFile?.content ?? '');

  let editDisabledReason: string | undefined;
  if (!detail) {
    editDisabledReason = '技能尚未加载';
  } else if (fileSelection === 'SKILL.md') {
    if (detail.chars > SKILL_MD_CHAR_LIMIT) {
      editDisabledReason = `SKILL.md 超过 ${SKILL_MD_CHAR_LIMIT.toLocaleString()} 字符，请在本地编辑。`;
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
    const count = charCount(editing.draft).toLocaleString();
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
              setEditing((prev) =>
                prev ? { ...prev, tab: value === 'preview' ? 'preview' : 'edit' } : prev,
              )
            }
          />
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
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
            onClose={() => setEditError(null)}
            title="保存失败"
            description={editError}
          />
        )}
        <AnimatePresence mode="wait" initial={false}>
          {editing.tab === 'edit' ? (
            <motion.div
              key="skill-edit-pane"
              className="skill-edit-pane"
              initial={reduceMotion ? false : { opacity: 0, y: 4 }}
              animate={{ opacity: 1, y: 0 }}
              exit={reduceMotion ? undefined : { opacity: 0, y: -3 }}
              transition={{ duration: 0.16, ease: EASE_OUT }}
            >
              <Input.TextArea
                className="skill-editor"
                value={editing.draft}
                spellCheck={false}
                autoSize={{ minRows: 16, maxRows: 40 }}
                aria-label={`编辑 ${editing.filePath}`}
                onChange={(event) =>
                  setEditing((prev) =>
                    prev ? { ...prev, draft: event.target.value } : prev,
                  )
                }
              />
            </motion.div>
          ) : (
            <motion.div
              key="skill-preview-pane"
              className="skill-edit-pane"
              initial={reduceMotion ? false : { opacity: 0, y: 4 }}
              animate={{ opacity: 1, y: 0 }}
              exit={reduceMotion ? undefined : { opacity: 0, y: -3 }}
              transition={{ duration: 0.16, ease: EASE_OUT }}
            >
              <div className="skill-preview-frame">
                {editing.draft.trim()
                  ? renderFileContent(editing.draft, editing.filePath, editing.filePath === 'SKILL.md')
                  : (
                    <Typography.Text type="secondary">（内容为空）</Typography.Text>
                  )}
              </div>
            </motion.div>
          )}
        </AnimatePresence>
      </div>
    );
  };

  const renderDetailBody = () => {
    if (!detail) return null;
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
                  onClick={backToList}
                />
                <Typography.Title level={5} className="skill-detail-name">
                  {detail.name}
                </Typography.Title>
                <Tag style={{ margin: 0 }}>{categoryLabel(detail.category)}</Tag>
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
              <Typography.Text type="secondary" style={{ fontSize: 12.5, lineHeight: 1.5 }}>
                {detail.description || '（无描述）'}
              </Typography.Text>
              <Typography.Text
                code
                copyable
                style={{ fontSize: 11.5, wordBreak: 'break-all', alignSelf: 'flex-start' }}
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
                <Button onClick={requestCancelEdit} disabled={savingEdit}>
                  取消
                </Button>
                <Button
                  type="primary"
                  icon={<SaveOutlined />}
                  loading={savingEdit}
                  disabled={!editDirty}
                  onClick={() => void handleSaveEdit()}
                >
                  保存
                </Button>
              </Space>
            ) : (
              <Space size={8} wrap align="center">
                <Flex align="center" gap={6}>
                  <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                    自动加载
                  </Typography.Text>
                  <Tooltip title="启用 skills 工具集的会话启动时全文注入该技能；修改后需重启 daemon 生效。">
                    <Switch
                      size="small"
                      checked={detail.autoLoad}
                      loading={autoLoadSaving}
                      aria-label="自动加载技能"
                      onChange={(checked) => void toggleAutoLoad(detail, checked)}
                    />
                  </Tooltip>
                </Flex>
                <Tooltip title={editDisabledReason}>
                  <span>
                    <Button
                      icon={<EditOutlined />}
                      disabled={Boolean(editDisabledReason)}
                      onClick={beginEdit}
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
                      if (key === 'delete') handleDelete();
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
                style={{ fontSize: 12 }}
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
        <div className="skill-file-tabs" role="tablist" aria-label="技能文件">
          <button
            type="button"
            role="tab"
            aria-selected={fileSelection === 'SKILL.md'}
            className={`skill-file-tab${fileSelection === 'SKILL.md' ? ' is-active' : ''}`}
            onClick={() => selectFile('SKILL.md')}
          >
            <FileTextOutlined />
            <span>SKILL.md</span>
          </button>
          {detail.files.map((file) => (
            <button
              key={file.path}
              type="button"
              role="tab"
              aria-selected={fileSelection === file.path}
              className={`skill-file-tab${fileSelection === file.path ? ' is-active' : ''}`}
              title={`${file.path} · ${formatBytes(file.bytes)}`}
              onClick={() => selectFile(file.path)}
            >
              {isMarkdownPath(file.path) ? <FileTextOutlined /> : <CodeOutlined />}
              <span>{file.path}</span>
            </button>
          ))}
        </div>
        {editing ? (
          renderEditBody()
        ) : (
          <AnimatePresence mode="wait" initial={false}>
            <motion.div
              key={`${detail.key}:${fileSelection}`}
              className="skill-file-body"
              initial={reduceMotion ? false : { opacity: 0, y: 4 }}
              animate={{ opacity: 1, y: 0 }}
              exit={reduceMotion ? undefined : { opacity: 0, y: -3 }}
              transition={{ duration: 0.16, ease: EASE_OUT }}
            >
              {currentFileLoading ? (
                <div className="skill-file-skeleton" aria-hidden="true">
                  <UiSkeleton width="32%" height={16} />
                  <UiSkeleton width="88%" height={12} />
                  <UiSkeleton width="76%" height={12} />
                  <UiSkeleton width="58%" height={12} />
                </div>
              ) : currentFileError ? (
                <UiEmptyState
                  compact
                  tone="danger"
                  icon={<CloseCircleOutlined />}
                  title="读取文件失败"
                  description={currentFileError}
                  actions={
                    <Button
                      size="small"
                      icon={<ReloadOutlined />}
                      onClick={() => detail && void loadFile(fileSelection, detail.key)}
                    >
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
            </motion.div>
          </AnimatePresence>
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
                onClick={backToList}
              />
              <Typography.Title level={5} className="skill-detail-name">
                新建技能
              </Typography.Title>
            </Flex>
            <Space size={8} wrap>
              <Button onClick={cancelCreate} disabled={creatingSaving}>
                取消
              </Button>
              <Button
                type="primary"
                icon={<SaveOutlined />}
                loading={creatingSaving}
                onClick={() => void handleCreateSave()}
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
            onClose={() => setCreateError(null)}
            title="创建失败"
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
                  setCreating((prev) =>
                    prev ? { ...prev, name: event.target.value } : prev,
                  )
                }
                onBlur={() => {
                  if (!creating.name.trim()) return;
                  setCreateError(validateSkillName(creating.name));
                }}
              />
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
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
                  setCreating((prev) =>
                    prev ? { ...prev, category: event.target.value } : prev,
                  )
                }
              />
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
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
                setCreating((prev) =>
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
                setCreating((prev) =>
                  prev ? { ...prev, tab: value === 'preview' ? 'preview' : 'edit' } : prev,
                )
              }
            />
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              {charCount(creating.body).toLocaleString()} 字符
            </Typography.Text>
          </div>
          <AnimatePresence mode="wait" initial={false}>
            {creating.tab === 'edit' ? (
              <motion.div
                key="skill-create-edit"
                className="skill-edit-pane"
                initial={reduceMotion ? false : { opacity: 0, y: 4 }}
                animate={{ opacity: 1, y: 0 }}
                exit={reduceMotion ? undefined : { opacity: 0, y: -3 }}
                transition={{ duration: 0.16, ease: EASE_OUT }}
              >
                <Input.TextArea
                  className="skill-editor"
                  value={creating.body}
                  spellCheck={false}
                  autoSize={{ minRows: 12, maxRows: 30 }}
                  placeholder="支持 Markdown，例如使用步骤、检查清单与示例。"
                  aria-label="技能正文"
                  onChange={(event) =>
                    setCreating((prev) =>
                      prev ? { ...prev, body: event.target.value } : prev,
                    )
                  }
                />
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                  创建后可在编辑模式修改完整 SKILL.md（平台与工具集条件等 frontmatter）。
                </Typography.Text>
              </motion.div>
            ) : (
              <motion.div
                key="skill-create-preview"
                className="skill-edit-pane"
                initial={reduceMotion ? false : { opacity: 0, y: 4 }}
                animate={{ opacity: 1, y: 0 }}
                exit={reduceMotion ? undefined : { opacity: 0, y: -3 }}
                transition={{ duration: 0.16, ease: EASE_OUT }}
              >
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
              </motion.div>
            )}
          </AnimatePresence>
        </Flex>
      </>
    );
  };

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
      key={catalog ? 'ready' : 'loading'}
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
          <Typography.Text type="secondary">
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
              onClick={() => void loadCatalog()}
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
                <Button size="small" onClick={() => void reloadAll()}>
                  重试
                </Button>
              }
            />
          )}
          <div className={`skills-workbench${hasDetail ? ' has-detail' : ''}`}>
            <aside className="skills-list-panel" aria-label="技能列表">
              <div className="skills-list-top">
                <Input
                  allowClear
                  prefix={<SearchOutlined />}
                  placeholder="搜索名称、描述、分类"
                  aria-label="搜索技能"
                  value={query}
                  onChange={(event) => setQuery(event.target.value)}
                />
                <div className="settings-group-chips skills-category-chips" role="group" aria-label="按分类筛选">
                  <button
                    type="button"
                    className={`settings-group-chip${categoryFilter === 'all' ? ' is-active' : ''}`}
                    aria-pressed={categoryFilter === 'all'}
                    onClick={() => setCategoryFilter('all')}
                  >
                    全部
                    <span className="skills-chip-count">{catalog.length}</span>
                  </button>
                  {categories.map((category) => (
                    <button
                      key={category.key}
                      type="button"
                      className={`settings-group-chip${categoryFilter === category.key ? ' is-active' : ''}`}
                      aria-pressed={categoryFilter === category.key}
                      onClick={() => setCategoryFilter(category.key)}
                    >
                      {category.label}
                      <span className="skills-chip-count">{category.count}</span>
                    </button>
                  ))}
                </div>
              </div>
              <div className="skills-list-scroll">
                {catalog.length === 0 ? (
                  <UiEmptyState
                    compact
                    icon={<ExperimentOutlined />}
                    title="技能库为空"
                    description="新建一个技能，或让 agent 在会话中用 skill_manage 创建。"
                  />
                ) : visibleSkills.length === 0 ? (
                  <UiEmptyState
                    compact
                    icon={<SearchOutlined />}
                    title="没有匹配的技能"
                    description="换个关键词或清除筛选试试。"
                    actions={
                      <Button size="small" onClick={clearFilters}>
                        清除筛选
                      </Button>
                    }
                  />
                ) : (
                  groupedSkills.map((group) => (
                    <div key={group.category} className="skills-group">
                      <div className="skills-group-title">
                        <span>{group.label}</span>
                        <span>{group.items.length}</span>
                      </div>
                      <Flex vertical gap={4}>
                        {group.items.map((item) => {
                          const selected = item.key === selectedKey;
                          return (
                            <motion.button
                              key={item.key}
                              type="button"
                              className={`skill-list-item${selected ? ' is-active' : ''}`}
                              aria-pressed={selected}
                              onClick={() => selectSkill(item.key)}
                              whileTap={reduceMotion ? undefined : { scale: 0.988 }}
                              transition={{ duration: 0.12, ease: EASE_OUT }}
                            >
                              {selected && (
                                <motion.span
                                  layoutId="skill-active-pill"
                                  className="skill-active-pill"
                                  aria-hidden="true"
                                  transition={
                                    reduceMotion
                                      ? { duration: 0 }
                                      : { duration: 0.18, ease: EASE_OUT }
                                  }
                                />
                              )}
                              <span className="skill-list-content">
                                <span className="skill-list-row">
                                  <span className="skill-list-name">{item.name}</span>
                                  <span className="skill-list-badges">
                                    {item.autoLoad && (
                                      <Tooltip title="自动全文加载">
                                        <ThunderboltOutlined
                                          className="skill-autoload-icon"
                                          aria-label="自动加载"
                                        />
                                      </Tooltip>
                                    )}
                                    {!item.available && (
                                      <Tooltip title={item.unavailableReason ?? '当前不可用'}>
                                        <WarningOutlined
                                          className="skill-warn-icon"
                                          aria-label="当前不可用"
                                        />
                                      </Tooltip>
                                    )}
                                  </span>
                                </span>
                                <span className="skill-list-desc">
                                  {item.description || '（无描述）'}
                                </span>
                                <span className="skill-list-meta">
                                  {usageSummary(item.usage)}
                                </span>
                              </span>
                            </motion.button>
                          );
                        })}
                      </Flex>
                    </div>
                  ))
                )}
              </div>
            </aside>

            <section className="skills-detail-panel" aria-label="技能详情" ref={detailPanelRef}>
              {creating ? (
                renderCreateBody()
              ) : !selectedKey ? (
                <div className="skills-detail-empty">
                  <UiEmptyState
                    compact
                    icon={<ExperimentOutlined />}
                    title={catalog.length === 0 ? '技能库为空' : '选择一个技能'}
                    description={
                      catalog.length === 0
                        ? '新建一个技能，或让 agent 在会话中用 skill_manage 创建。'
                        : '从左侧列表选择一个技能，查看 SKILL.md 与引用文件。'
                    }
                    actions={
                      catalog.length === 0 ? (
                        <Button type="primary" icon={<PlusOutlined />} onClick={openCreate}>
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
                    onClick={backToList}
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
                    onClick={backToList}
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
                        onClick={() => void loadDetail(selectedKey)}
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
          </div>
        </>
      ) : null}
    </MotionFlex>
  );
}
