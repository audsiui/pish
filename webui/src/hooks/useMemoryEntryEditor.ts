import { useCallback, useRef, useState } from 'react';
import type { MemoryEntryDetail, MemorySnapshot } from '../types';
import type { GatewayBackend } from '../gatewayBackend';
import { describeError } from '../utils/errors';
import { validateSkillName } from '../utils/validation';
import { scrollBehavior } from '../motionUi';

export type EntryBodyTab = 'edit' | 'preview';

export interface EntryDraft {
  name: string;
  description: string;
  content: string;
}

export type EntryDrawerState =
  | null
  | { mode: 'create' }
  | { mode: 'view'; name: string }
  | { mode: 'edit'; name: string; fromView: boolean };

interface EditorMessageApi {
  success: (content: string) => void;
  error: (content: string) => void;
}

interface EditorModalApi {
  confirm: (config: {
    title: string;
    content: string;
    okText: string;
    cancelText: string;
    okButtonProps?: { danger?: boolean };
    centered?: boolean;
    zIndex?: number;
    onOk: () => void | Promise<void>;
  }) => void;
}

interface MemoryEntryEditorOptions {
  backend: GatewayBackend;
  message: EditorMessageApi;
  modal: EditorModalApi;
  setSnapshot: (next: MemorySnapshot) => void;
  isDisposed: () => boolean;
}

const EMPTY_DRAFT: EntryDraft = { name: '', description: '', content: '' };

function sameDraft(left: EntryDraft, right: EntryDraft): boolean {
  return (
    left.name === right.name &&
    left.description === right.description &&
    left.content === right.content
  );
}

function focusEntryField(label: string): void {
  window.requestAnimationFrame(() => {
    window.requestAnimationFrame(() => {
      const element = document.querySelector<HTMLElement>(`[aria-label="${label}"]`);
      if (!element) return;
      element.scrollIntoView({ behavior: scrollBehavior(), block: 'center' });
      element.focus({ preventScroll: true });
    });
  });
}

/**
 * State machine for the memory-entry drawer: view -> edit -> save, create,
 * delete cleanup and unsaved-change confirmation.
 */
export function useMemoryEntryEditor({
  backend,
  message,
  modal,
  setSnapshot,
  isDisposed,
}: MemoryEntryEditorOptions) {
  const [entryDrawer, setEntryDrawer] = useState<EntryDrawerState>(null);
  const [entryDetail, setEntryDetail] = useState<MemoryEntryDetail | null>(null);
  const [entryDetailLoading, setEntryDetailLoading] = useState(false);
  const [entryDetailError, setEntryDetailError] = useState<string | null>(null);
  const [entryDraft, setEntryDraft] = useState<EntryDraft>(EMPTY_DRAFT);
  const [entryBaseline, setEntryBaseline] = useState<EntryDraft | null>(null);
  const [entryBodyTab, setEntryBodyTab] = useState<EntryBodyTab>('edit');
  const [entrySaving, setEntrySaving] = useState(false);
  const [entryError, setEntryError] = useState<string | null>(null);
  const [entryErrorKind, setEntryErrorKind] = useState<'validation' | 'save'>('save');
  const entryDetailSeqRef = useRef(0);

  const resetDrawer = useCallback(() => {
    entryDetailSeqRef.current += 1;
    setEntryDrawer(null);
    setEntryDetail(null);
    setEntryDetailError(null);
    setEntryDetailLoading(false);
    setEntryBaseline(null);
    setEntryError(null);
  }, []);

  const loadEntryForDrawer = useCallback(
    async (name: string, mode: 'view' | 'edit') => {
      const seq = ++entryDetailSeqRef.current;
      setEntryDetail(null);
      setEntryDetailError(null);
      setEntryDetailLoading(true);
      setEntryError(null);
      if (mode === 'edit') setEntryBaseline(null);
      try {
        const detail = await backend.getMemoryEntry(name);
        if (isDisposed() || seq !== entryDetailSeqRef.current) return;
        setEntryDetail(detail);
        if (mode === 'edit') {
          const loaded: EntryDraft = {
            name: detail.name,
            description: detail.description,
            content: detail.content,
          };
          setEntryDraft(loaded);
          setEntryBaseline(loaded);
          setEntryBodyTab('edit');
        }
      } catch (err) {
        if (isDisposed() || seq !== entryDetailSeqRef.current) return;
        setEntryDetailError(describeError(err));
      } finally {
        if (!isDisposed() && seq === entryDetailSeqRef.current) {
          setEntryDetailLoading(false);
        }
      }
    },
    [backend, isDisposed],
  );

  const openViewEntry = useCallback(
    (name: string) => {
      setEntryDrawer({ mode: 'view', name });
      setEntryBodyTab('edit');
      void loadEntryForDrawer(name, 'view');
    },
    [loadEntryForDrawer],
  );

  const beginEditEntry = useCallback(
    (name: string) => {
      setEntryDrawer({ mode: 'edit', name, fromView: false });
      setEntryBodyTab('edit');
      void loadEntryForDrawer(name, 'edit');
    },
    [loadEntryForDrawer],
  );

  const beginEditFromView = useCallback(() => {
    if (!entryDetail) return;
    const loaded: EntryDraft = {
      name: entryDetail.name,
      description: entryDetail.description,
      content: entryDetail.content,
    };
    setEntryDraft(loaded);
    setEntryBaseline(loaded);
    setEntryError(null);
    setEntryBodyTab('edit');
    setEntryDrawer({ mode: 'edit', name: entryDetail.name, fromView: true });
  }, [entryDetail]);

  const openCreateEntry = useCallback(() => {
    entryDetailSeqRef.current += 1;
    setEntryDrawer({ mode: 'create' });
    setEntryDraft(EMPTY_DRAFT);
    setEntryBaseline(EMPTY_DRAFT);
    setEntryDetail(null);
    setEntryDetailError(null);
    setEntryDetailLoading(false);
    setEntryError(null);
    setEntryBodyTab('edit');
  }, []);

  const retryLoadEntry = useCallback(() => {
    if (!entryDrawer || entryDrawer.mode === 'create') return;
    void loadEntryForDrawer(entryDrawer.name, entryDrawer.mode);
  }, [entryDrawer, loadEntryForDrawer]);

  const handleSaveEntry = useCallback(async () => {
    if (!entryDrawer || entryDrawer.mode === 'view' || entrySaving) return;
    if (entryDetailLoading) return;
    const name = entryDraft.name.trim();
    const description = entryDraft.description.trim();
    const content = entryDraft.content;
    const nameError = validateSkillName(name);
    if (nameError) {
      setEntryErrorKind('validation');
      setEntryError(nameError);
      focusEntryField('记忆条目名称');
      return;
    }
    if (!description) {
      setEntryErrorKind('validation');
      setEntryError('描述和正文都不能为空');
      focusEntryField('记忆条目描述');
      return;
    }
    if (!content.trim()) {
      setEntryErrorKind('validation');
      setEntryError('描述和正文都不能为空');
      if (entryBodyTab !== 'edit') setEntryBodyTab('edit');
      focusEntryField('记忆条目正文');
      return;
    }
    if (Array.from(content).length > 20_000) {
      setEntryErrorKind('validation');
      setEntryError('正文不能超过 20,000 字符');
      if (entryBodyTab !== 'edit') setEntryBodyTab('edit');
      focusEntryField('记忆条目正文');
      return;
    }
    setEntrySaving(true);
    setEntryError(null);
    try {
      const next = await backend.saveMemoryEntry({ name, description, content });
      if (isDisposed()) return;
      setSnapshot(next);
      const info = next.entries.find((entry) => entry.name === name);
      const savedDetail: MemoryEntryDetail = {
        name,
        description,
        content,
        updatedAt: info?.updatedAt ?? '',
      };
      setEntryDetail(savedDetail);
      const savedDraft: EntryDraft = { name, description, content };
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
      if (!isDisposed()) {
        setEntryErrorKind('save');
        setEntryError(describeError(err));
      }
    } finally {
      if (!isDisposed()) setEntrySaving(false);
    }
  }, [
    entryBodyTab,
    entryDetailLoading,
    entryDraft,
    entryDrawer,
    entrySaving,
    backend,
    isDisposed,
    message,
    resetDrawer,
    setSnapshot,
  ]);

  const entryDirty =
    entryDrawer !== null &&
    (entryDrawer.mode === 'edit' || entryDrawer.mode === 'create') &&
    !entryDetailLoading &&
    entryBaseline !== null &&
    !sameDraft(entryDraft, entryBaseline);

  const requestCloseDrawer = useCallback(() => {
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
  }, [entryDirty, entrySaving, modal, resetDrawer]);

  const handleCancelDrawerAction = useCallback(() => {
    if (entrySaving) return;
    if (entryDrawer?.mode === 'edit' && entryDetail) {
      const detail = entryDetail;
      const returnToView = () => {
        const loaded: EntryDraft = {
          name: detail.name,
          description: detail.description,
          content: detail.content,
        };
        setEntryDraft(loaded);
        setEntryBaseline(loaded);
        setEntryError(null);
        setEntryDrawer({ mode: 'view', name: detail.name });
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
  }, [entryDetail, entryDrawer, entryDirty, entrySaving, modal, requestCloseDrawer]);

  return {
    entryDrawer,
    entryDetail,
    entryDetailLoading,
    entryDetailError,
    entryDraft,
    setEntryDraft,
    entryBodyTab,
    setEntryBodyTab,
    entrySaving,
    entryError,
    setEntryError,
    entryErrorKind,
    setEntryErrorKind,
    entryDirty,
    resetDrawer,
    openViewEntry,
    beginEditEntry,
    beginEditFromView,
    openCreateEntry,
    retryLoadEntry,
    handleSaveEntry,
    requestCloseDrawer,
    handleCancelDrawerAction,
  };
}
