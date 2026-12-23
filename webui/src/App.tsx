import {
  Suspense,
  forwardRef,
  lazy,
  memo,
  startTransition,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useOptimistic,
  useRef,
  useState,
  useSyncExternalStore,
  type ComponentProps,
  type DragEvent as ReactDragEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type UIEvent,
} from 'react';
import type { TextAreaRef } from 'antd/es/input/TextArea';
import {
  Alert,
  App as AntdApp,
  Avatar,
  Badge,
  Button,
  Card,
  Drawer,
  Flex,
  Image,
  Input,
  Layout,
  Modal,
  Popconfirm,
  Segmented,
  Space,
  Spin,
  Tag,
  Tooltip,
  Typography,
  theme as antdTheme,
} from 'antd';
import type { ThemeConfig } from 'antd';
import { Bubble, Sender, XProvider } from '@ant-design/x';
import type { BubbleItemType, BubbleListProps } from '@ant-design/x';
import { AnimatePresence, MotionConfig, animate, motion, useReducedMotion } from 'motion/react';
import {
  ApartmentOutlined,
  ArrowDownOutlined,
  ArrowLeftOutlined,
  BellOutlined,
  CheckCircleFilled,
  ClockCircleOutlined,
  CloseCircleOutlined,
  CloseOutlined,
  CodeOutlined,
  CloudUploadOutlined,
  FileOutlined,
  HistoryOutlined,
  MenuOutlined,
  PaperClipOutlined,
  ReloadOutlined,
  SendOutlined,
  SettingOutlined,
  StopOutlined,
  SyncOutlined,
  UndoOutlined,
} from '@ant-design/icons';
import zhCN from 'antd/locale/zh_CN';
import zhCNX from '@ant-design/x/locale/zh_CN';
import { AssistantTurn } from './AssistantTurn';
import { AttachmentGrid } from './AttachmentGrid';
import { BrandMark } from './BrandMark';
import { ContextUsageMeter } from './ContextUsageMeter';
import { ConversationSidebar } from './ConversationSidebar';
import { EmptyState, NoConversation } from './EmptyState';
import { NotificationsDrawer } from './NotificationsDrawer';
import { ProcessStrip } from './ProcessStrip';
import { ProcessesDrawer } from './ProcessesDrawer';
import { SettingsDrawer } from './SettingsDrawer';
import { SubagentStrip } from './SubagentStrip';
import { SubagentView } from './SubagentView';
import { SubagentsDrawer } from './SubagentsDrawer';
import { SystemNoticeCard } from './SystemNoticeCard';
import { TodoPanel } from './TodoPanel';
import { useComposerAttachments } from './hooks/useComposerAttachments';
import { useConversationPolling } from './hooks/useConversationPolling';
import { describeError as errorText, isNotFoundError } from './utils/errors';
import {
  EASE_OUT,
  FADE_IN_TRANSITION,
  FADE_OUT_TRANSITION,
  MotionFlex,
  PANE_TRANSITION,
} from './motionUi';
import { UiChatSkeleton, UiEmptyState, UiLoadingState } from './UiState';
import { isSubagentActive, subagentStatusLabel } from './subagentFormat';
import { findFocusMessage, hasTemporaryMessages } from './conversationCache';
import { applyConversationEvent } from './conversationState';
import {
  clearAllDrafts,
  getDraft,
  getDraftIdsSnapshot,
  removeDraft,
  setDraft,
  subscribeDrafts,
} from './draftStore';
import {
  AuthRequiredError,
  GatewayBackend,
  GatewayRequestError,
  type GatewayConnectionStatus,
} from './gatewayBackend';
import { LoginView } from './LoginView';
import { hasUnsavedChanges } from './unsavedGuard';
import type { SettingsSection } from './SettingsPage';
import type {
  ChatMessage,
  ConversationDetail,
  ConversationMeta,
  NotificationInfo,
  ReasoningLevel,
  BackgroundProcessInfo,
  SearchHit,
  SubagentDetailResult,
  SubagentInfo,
} from './types';

const CronView = lazy(() =>
  import('./CronView').then((module) => ({ default: module.CronView })),
);
const SettingsPage = lazy(() =>
  import('./SettingsPage').then((module) => ({ default: module.SettingsPage })),
);

const backend = new GatewayBackend();
const CONVERSATION_PAGE_SIZE = 30;
const HISTORY_PAGE_SIZE = 20;
const SUBAGENT_PAGE_SIZE = 50;
const NOTIFICATION_PAGE_SIZE = 50;

const FONT_FAMILY =
  '-apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei", sans-serif';

function readInitialDark(): boolean {
  try {
    const saved = window.localStorage.getItem('pish-theme');
    if (saved === 'dark' || saved === 'light') return saved === 'dark';
  } catch {
    // localStorage can be unavailable in privacy modes; fall back to system.
  }
  return window.matchMedia?.('(prefers-color-scheme: dark)').matches ?? false;
}

function newSubmissionId(): string {
  if (typeof crypto !== 'undefined' && 'randomUUID' in crypto) {
    return crypto.randomUUID();
  }
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

interface PendingSend {
  submissionId: string;
  text: string;
  attachmentIds: string[];
  delivery?: 'steer' | 'queue';
}

function samePendingSend(
  pending: PendingSend | undefined,
  text: string,
  attachmentIds: string[],
  delivery?: 'steer' | 'queue',
): pending is PendingSend {
  return (
    pending !== undefined &&
    pending.text === text &&
    pending.delivery === delivery &&
    pending.attachmentIds.length === attachmentIds.length &&
    pending.attachmentIds.every((id, index) => id === attachmentIds[index])
  );
}

interface ChatBubblesProps {
  messages: ChatMessage[];
  bubbleRole: NonNullable<BubbleListProps['role']>;
  onClarifyAnswer: (clarifyId: string, values: string[]) => Promise<void>;
  canMutate: boolean;
  onRewind: (userOffset: number) => void;
  onRetry: () => void;
  hasMore: boolean;
  loadingHistory: boolean;
  onLoadOlder: () => void;
}

const bubbleItemCache = new WeakMap<
  ChatMessage,
  {
    onClarifyAnswer: ChatBubblesProps['onClarifyAnswer'];
    onRewind: ChatBubblesProps['onRewind'];
    onRetry: ChatBubblesProps['onRetry'];
    canMutate: boolean;
    userOffset: number | undefined;
    retryable: boolean;
    item: BubbleItemType;
  }
>();

function lastMessageSignature(messages: ChatMessage[]): string {
  const last = messages[messages.length - 1];
  if (!last) return '0';
  if (last.role === 'assistant') {
    let size = 0;
    for (const part of last.parts) {
      if ('text' in part) size += part.text.length;
      else if (part.kind === 'tool') {
        size +=
          part.arguments.length +
          (part.attachments?.length ?? 0) +
          (part.output?.text.length ?? 0);
      } else if (part.kind === 'clarify') {
        size += (part.detail?.length ?? 0) + part.question.length;
      }
    }
    return `${last.id}:${last.state}:${last.parts.length}:${size}`;
  }
  return `${last.id}:${last.role}:${last.text.length}`;
}

const ChatBubbles = memo(function ChatBubbles({
  messages,
  bubbleRole,
  onClarifyAnswer,
  canMutate,
  onRewind,
  onRetry,
  hasMore,
  loadingHistory,
  onLoadOlder,
}: ChatBubblesProps) {
  const shellRef = useRef<HTMLDivElement | null>(null);
  const olderScrollAnchorRef = useRef<{
    messageId: string;
    top: number;
    count: number;
  } | null>(null);
  const scrollAnimationRef = useRef<{ stop: () => void } | null>(null);
  const scrollingToBottomRef = useRef(false);
  const atBottomRef = useRef(true);
  const lastSignatureRef = useRef<string | null>(null);
  const [atBottom, setAtBottom] = useState(true);
  const [hasNew, setHasNew] = useState(false);
  const contentSignature = useMemo(() => lastMessageSignature(messages), [messages]);

  useEffect(() => {
    let cancelled = false;
    if (lastSignatureRef.current === null) {
      lastSignatureRef.current = contentSignature;
      return;
    }
    if (lastSignatureRef.current !== contentSignature) {
      lastSignatureRef.current = contentSignature;
      if (!atBottomRef.current) {
        queueMicrotask(() => {
          if (!cancelled) setHasNew(true);
        });
      }
    }
    return () => {
      cancelled = true;
    };
  }, [contentSignature]);

  useEffect(
    () => () => {
      scrollAnimationRef.current?.stop();
    },
    [],
  );

  const handleLoadOlderClick = useCallback(() => {
    const box = shellRef.current?.querySelector<HTMLElement>(
      '.ant-bubble-list-scroll-box',
    );
    if (box) {
      const boxTop = box.getBoundingClientRect().top;
      const firstVisible = Array.from(
        box.querySelectorAll<HTMLElement>('[data-message-id]'),
      ).find((element) => element.getBoundingClientRect().bottom > boxTop);
      const messageId = firstVisible?.dataset.messageId;
      if (firstVisible && messageId) {
        olderScrollAnchorRef.current = {
          messageId,
          top: firstVisible.getBoundingClientRect().top,
          count: messages.length,
        };
      }
    }
    onLoadOlder();
  }, [messages.length, onLoadOlder]);

  useLayoutEffect(() => {
    const anchor = olderScrollAnchorRef.current;
    if (!anchor || messages.length <= anchor.count) return;
    olderScrollAnchorRef.current = null;
    const box = shellRef.current?.querySelector<HTMLElement>(
      '.ant-bubble-list-scroll-box',
    );
    const element = box?.querySelector<HTMLElement>(
      `[data-message-id="${CSS.escape(anchor.messageId)}"]`,
    );
    if (!box || !element) return;
    const delta = element.getBoundingClientRect().top - anchor.top;
    box.scrollTop = Math.max(0, box.scrollTop + delta);
  }, [messages]);

  useEffect(() => {
    const anchor = olderScrollAnchorRef.current;
    if (!loadingHistory && anchor && messages.length === anchor.count) {
      olderScrollAnchorRef.current = null;
    }
  }, [loadingHistory, messages.length]);

  const handleScroll = (event: UIEvent<HTMLDivElement>) => {
    const box = event.currentTarget;
    const bottom =
      box.scrollHeight <= box.clientHeight + 4 || box.scrollTop > -24;
    if (scrollingToBottomRef.current) {
      if (!bottom) return;
      scrollingToBottomRef.current = false;
    }
    atBottomRef.current = bottom;
    setAtBottom((previous) => (previous === bottom ? previous : bottom));
    if (bottom) setHasNew(false);
  };

  const scrollToBottom = () => {
    const box = shellRef.current?.querySelector<HTMLElement>(
      '.ant-bubble-list-scroll-box',
    );
    if (!box) return;
    scrollAnimationRef.current?.stop();
    atBottomRef.current = true;
    setAtBottom(true);
    setHasNew(false);
    const from = box.scrollTop;
    if (Math.abs(from) <= 0.5) {
      box.scrollTop = 0;
      return;
    }
    scrollingToBottomRef.current = true;
    scrollAnimationRef.current = animate(from, 0, {
      duration: 0.3,
      ease: EASE_OUT,
      onUpdate: (value) => {
        box.scrollTop = value;
      },
      onComplete: () => {
        scrollingToBottomRef.current = false;
        atBottomRef.current = true;
        setAtBottom(true);
        setHasNew(false);
      },
    });
  };

  const userOffsetById = useMemo(() => {
    const offsets = new Map<string, number>();
    let userCount = 0;
    for (let index = messages.length - 1; index >= 0; index -= 1) {
      const message = messages[index];
      if (message.role !== 'user') continue;
      offsets.set(message.id, userCount);
      userCount += 1;
    }
    return offsets;
  }, [messages]);
  let retryAssistantId: string | null = null;
  for (let index = messages.length - 1; index >= 0; index -= 1) {
    const message = messages[index];
    if (message.role === 'system') continue;
    if (message.role === 'assistant') {
      if (message.state === 'failed' || message.state === 'interrupted') {
        // Only offer retry when this assistant bubble answers a real user
        // message (not a background-notice system bubble).
        let previous = index - 1;
        while (previous >= 0 && messages[previous].role === 'system') previous -= 1;
        if (previous >= 0 && messages[previous].role === 'user') {
          retryAssistantId = message.id;
        }
      }
      break;
    }
    break;
  }

  const items = useMemo<BubbleItemType[]>(() => {
    const messageItems = messages.map((item) => {
      const userOffset =
        item.role === 'user' ? (userOffsetById.get(item.id) ?? 0) : undefined;
      const retryable = item.role === 'assistant' && item.id === retryAssistantId;
      const cached = bubbleItemCache.get(item);
      if (
        cached &&
        cached.onClarifyAnswer === onClarifyAnswer &&
        cached.onRewind === onRewind &&
        cached.onRetry === onRetry &&
        cached.canMutate === canMutate &&
        cached.userOffset === userOffset &&
        cached.retryable === retryable
      ) {
        return cached.item;
      }
      let bubble: BubbleItemType;
      if (item.role === 'user') {
        const offset = userOffset ?? 0;
        const isLatestUser = offset === 0;
        bubble = {
          key: item.id,
          role: 'user',
          content: (
            <Flex
              vertical
              gap={6}
              className="user-message-content"
              data-message-id={item.id}
            >
              <Typography.Text
                className="user-message-text"
                style={{ color: 'inherit', whiteSpace: 'pre-wrap', wordBreak: 'break-word' }}
              >
                {item.text}
              </Typography.Text>
              <AttachmentGrid attachments={item.attachments} compact />
              {canMutate && (
                <Flex align="center" gap={2} justify="flex-end" className="user-message-actions">
                  <Button
                    type="text"
                    size="small"
                    icon={<UndoOutlined />}
                    onClick={() => onRewind(offset)}
                  >
                    撤回
                  </Button>
                  {isLatestUser && (
                    <Button
                      type="text"
                      size="small"
                      icon={<ReloadOutlined />}
                      onClick={onRetry}
                    >
                      重发
                    </Button>
                  )}
                </Flex>
              )}
            </Flex>
          ),
        };
      } else if (item.role === 'system') {
        bubble = {
          key: item.id,
          role: 'system',
          content: (
            <div className="system-message-content" data-message-id={item.id}>
              <SystemNoticeCard text={item.text} tone={item.tone} />
            </div>
          ),
        };
      } else {
        bubble = {
          key: item.id,
          role: 'ai',
          content: (
            <div className="assistant-message-content" data-message-id={item.id}>
              <AssistantTurn
                message={item}
                onClarifyAnswer={onClarifyAnswer}
                onRetry={canMutate && retryable ? onRetry : undefined}
              />
            </div>
          ),
        };
      }
      bubbleItemCache.set(item, {
        onClarifyAnswer,
        onRewind,
        onRetry,
        canMutate,
        userOffset,
        retryable,
        item: bubble,
      });
      return bubble;
    });
    if (!hasMore) return messageItems;
    const historyItem: BubbleItemType = {
      key: '__history_more__',
      role: 'history',
      content: (
        <div className="chat-history-more-row">
          <Button
            size="small"
            shape="round"
            className="history-more-btn chat-history-more-btn"
            icon={<HistoryOutlined />}
            loading={loadingHistory}
            onClick={handleLoadOlderClick}
          >
            加载更早消息
          </Button>
        </div>
      ),
    };
    return [historyItem, ...messageItems];
  }, [
    messages,
    onClarifyAnswer,
    canMutate,
    onRewind,
    onRetry,
    userOffsetById,
    retryAssistantId,
    hasMore,
    loadingHistory,
    handleLoadOlderClick,
  ]);
  return (
    <div className="chat-bubbles-shell" ref={shellRef}>
      <Bubble.List
        className="pish-bubble-list"
        autoScroll
        items={items}
        role={bubbleRole}
        onScroll={handleScroll}
      />
      <AnimatePresence initial={false}>
        {!atBottom && (
          <motion.button
            type="button"
            key="jump-bottom"
            className={`chat-jump-bottom${hasNew ? ' has-new' : ''}`}
            initial={{ opacity: 0, y: 10, scale: 0.94 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: 8, scale: 0.95, transition: FADE_OUT_TRANSITION }}
            transition={PANE_TRANSITION}
            whileTap={{ scale: 0.94 }}
            onClick={scrollToBottom}
            aria-label={hasNew ? '有新内容，回到底部' : '回到底部'}
          >
            <ArrowDownOutlined />
            <span>{hasNew ? '有新内容' : '回到底部'}</span>
            {hasNew && (
              <motion.span
                className="chat-jump-dot"
                aria-hidden="true"
                animate={{ scale: [1, 1.45, 1], opacity: [1, 0.55, 1] }}
                transition={{ duration: 1.4, repeat: Infinity, ease: 'easeInOut' }}
              />
            )}
          </motion.button>
        )}
      </AnimatePresence>
    </div>
  );
});

export default function App() {
  const [dark, setDark] = useState(readInitialDark);

  useEffect(() => {
    document.documentElement.dataset.theme = dark ? 'dark' : 'light';
    document.documentElement.style.colorScheme = dark ? 'dark' : 'light';
    document
      .querySelector('meta[name="theme-color"]')
      ?.setAttribute('content', dark ? '#0b0e13' : '#f3f5f9');
    try {
      window.localStorage.setItem('pish-theme', dark ? 'dark' : 'light');
    } catch {
      // ignore storage failures
    }
  }, [dark]);

  const themeConfig = useMemo<ThemeConfig>(
    () => ({
      algorithm: dark ? antdTheme.darkAlgorithm : antdTheme.defaultAlgorithm,
      token: {
        colorPrimary: '#2563eb',
        colorInfo: dark ? '#6d9bff' : '#2563eb',
        colorLink: dark ? '#8fb4ff' : '#1d4ed8',
        colorTextDescription: dark ? '#a6b1c2' : '#525b6b',
        colorTextTertiary: dark ? '#8e99ac' : '#5f6878',
        colorTextPlaceholder: dark ? '#8e99ac' : '#5f6878',
        colorSuccess: dark ? '#4ade80' : '#15803d',
        colorWarning: dark ? '#fbbf24' : '#b45309',
        colorError: dark ? '#f87171' : '#dc2626',
        borderRadius: 14,
        fontFamily: FONT_FAMILY,
        fontSize: 15,
        colorBgLayout: dark ? '#0b0e13' : '#f3f5f9',
      },
      components: {
        Button: { controlHeight: 40 },
      },
    }),
    [dark],
  );

  return (
    <XProvider locale={{ ...zhCN, ...zhCNX }} theme={themeConfig}>
      <AntdApp>
        <MotionConfig reducedMotion="user" transition={FADE_IN_TRANSITION}>
          <PishApp dark={dark} onToggleDark={() => setDark((value) => !value)} />
        </MotionConfig>
      </AntdApp>
    </XProvider>
  );
}

interface PendingFocus {
  sessionId: string;
  messageId: string;
  snippet: string;
  tries: number;
  snapshotTried: boolean;
}

interface NotificationOverlay {
  notifications: NotificationInfo[];
  unreadCount: number;
}

type PendingActionRef = { current: (() => void) | null };

function runAfterDrawerCloses(
  open: boolean,
  setOpen: (open: boolean) => void,
  pending: PendingActionRef,
  action: () => void,
) {
  if (!open) {
    action();
    return;
  }
  pending.current = action;
  setOpen(false);
}

function flushPendingDrawerAction(pending: PendingActionRef) {
  const action = pending.current;
  pending.current = null;
  action?.();
}

type NotificationReadAction = { id: string } | 'all';

function applyNotificationRead(
  state: NotificationOverlay,
  action: NotificationReadAction,
): NotificationOverlay {
  let changed = false;
  const notifications = state.notifications.map((item) => {
    if ((action === 'all' || item.id === action.id) && !item.read) {
      changed = true;
      return { ...item, read: true };
    }
    return item;
  });
  if (action === 'all') {
    return { notifications, unreadCount: 0 };
  }
  if (!changed) return state;
  return { notifications, unreadCount: Math.max(0, state.unreadCount - 1) };
}

interface ComposerInputProps {
  conversationId: string;
  pendingClarify: boolean;
  running: boolean;
  touchInput: boolean;
  hasStagedAttachments: boolean;
  uploading: number;
  steerDefault: boolean;
  prefill: { text: string; seq: number } | null;
  onPrefillConsumed: () => void;
  onSteerDefaultChange: (steer: boolean) => void;
  onSend: (
    raw: string,
    clearAfter?: boolean,
    delivery?: 'steer' | 'queue',
  ) => Promise<boolean>;
  onFiles: (files: FileList | File[]) => Promise<void> | void;
}

function focusComposerInput(): boolean {
  const input = document.querySelector<HTMLTextAreaElement>('.pish-sender textarea');
  if (!input) return false;
  input.focus();
  return true;
}

const ComposerTextArea = forwardRef<TextAreaRef, ComponentProps<typeof Input.TextArea>>(
  function ComposerTextArea(props, ref) {
    return (
      <Input.TextArea
        {...props}
        ref={ref}
        id="pish-composer-input"
        aria-label="给 pish 发消息"
        aria-keyshortcuts="Control+/"
      />
    );
  },
);

const ComposerInput = memo(function ComposerInput({
  conversationId,
  pendingClarify,
  running,
  touchInput,
  hasStagedAttachments,
  uploading,
  steerDefault,
  prefill,
  onPrefillConsumed,
  onSteerDefaultChange,
  onSend,
  onFiles,
}: ComposerInputProps) {
  const [input, setInput] = useState(() =>
    conversationId ? getDraft(conversationId) : '',
  );
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  useEffect(() => {
    if (!prefill) return;
    // The recalled prompt is an external draft replacement (rewind); the
    // composer must adopt it even though it was not typed in this component.
    // eslint-disable-next-line react/set-state-in-effect
    setInput(prefill.text);
    if (conversationId) setDraft(conversationId, prefill.text);
    onPrefillConsumed();
    window.requestAnimationFrame(() => {
      const inputElement = document.querySelector<HTMLTextAreaElement>(
        '.pish-sender textarea',
      );
      if (!inputElement) return;
      inputElement.focus();
      inputElement.setSelectionRange(inputElement.value.length, inputElement.value.length);
    });
  }, [prefill, conversationId, onPrefillConsumed]);

  const updateInput = (value: string) => {
    setInput(value);
    if (conversationId) setDraft(conversationId, value);
  };

  const submit = async (raw: string, alternate = false) => {
    const delivery = running
      ? (alternate ? !steerDefault : steerDefault)
        ? 'steer'
        : 'queue'
      : undefined;
    const sent = await onSend(raw, true, delivery);
    if (sent) {
      setInput('');
      if (conversationId) setDraft(conversationId, '');
    }
  };

  const handleShortcut = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (!running || pendingClarify) return;
    if ((event.ctrlKey || event.metaKey) && event.key === 'Enter') {
      event.preventDefault();
      event.stopPropagation();
      void submit(input, true);
    }
  };

  const handleKeyDown = (event: ReactKeyboardEvent<Element>) => {
    if (!touchInput) return;
    if (
      event.key === 'Enter' &&
      !event.shiftKey &&
      !event.ctrlKey &&
      !event.metaKey &&
      !event.altKey
    ) {
      // On touch keyboards there is no Shift modifier; the return key should
      // insert a newline instead of sending. Use the send button to submit.
      return false;
    }
  };

  return (
    <>
      <input
        ref={fileInputRef}
        type="file"
        multiple
        hidden
        onChange={(event) => {
          if (event.target.files && event.target.files.length > 0) {
            void onFiles(event.target.files);
          }
          event.target.value = '';
        }}
      />
      <div onKeyDownCapture={handleShortcut}>
        <Sender
          className="pish-sender"
          components={{ input: ComposerTextArea }}
          value={input}
          onChange={updateInput}
          onSubmit={(value) => void submit(value)}
          onKeyDown={handleKeyDown}
          onPasteFile={(files) => void onFiles(files)}
          submitType="enter"
          autoSize={{ minRows: 1, maxRows: 5 }}
          placeholder={
            pendingClarify
              ? '请先回答上方的问题…'
              : running
                ? steerDefault
                  ? '回合运行中，输入将作为插话在下一步生效…'
                  : '回合运行中，输入消息将进入队列…'
                : hasStagedAttachments
                  ? '添加说明，或直接发送附件…'
                  : '给 pish 发消息…'
          }
          disabled={pendingClarify}
          prefix={
            <Button
              className="attach-btn"
              type="text"
              shape="circle"
              icon={<PaperClipOutlined aria-hidden="true" />}
              aria-label="添加附件"
              disabled={pendingClarify}
              onClick={() => fileInputRef.current?.click()}
            />
          }
          suffix={(actionNode, info) => {
            const SendButton = info?.components?.SendButton;
            return (
              <>
                {running ? (
                  <Segmented
                    className="steer-mode-toggle"
                    size="small"
                    value={steerDefault ? 'steer' : 'queue'}
                    options={[
                      { label: '插话', value: 'steer' },
                      { label: '排队', value: 'queue' },
                    ]}
                    onChange={(value) => onSteerDefaultChange(value === 'steer')}
                  />
                ) : null}
                {SendButton ? <SendButton aria-label="发送" /> : actionNode}
                {hasStagedAttachments && !input.trim() ? (
                  <Button
                    className="send-attachments-btn"
                    type="primary"
                    shape="circle"
                    icon={<SendOutlined aria-hidden="true" />}
                    aria-label="发送附件"
                    loading={uploading > 0}
                    disabled={uploading > 0 || pendingClarify}
                    onClick={() => void submit('')}
                  />
                ) : null}
              </>
            );
          }}
        />
      </div>
    </>
  );
});

const ChatDropOverlay = memo(function ChatDropOverlay() {
  const reduceMotion = useReducedMotion();
  return (
    <motion.div
      className="chat-drop-overlay"
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      exit={{ opacity: 0, transition: { duration: 0.12 } }}
      transition={{ duration: 0.14, ease: EASE_OUT }}
      aria-hidden="true"
    >
      <motion.div
        className="chat-drop-frame"
        initial={reduceMotion ? false : { opacity: 0, scale: 0.96, y: 6 }}
        animate={{ opacity: 1, scale: 1, y: 0 }}
        exit={
          reduceMotion
            ? { opacity: 0 }
            : { opacity: 0, scale: 0.98, y: 4, transition: { duration: 0.12 } }
        }
        transition={{ duration: 0.2, ease: EASE_OUT }}
      >
        <span className="chat-drop-icon">
          <CloudUploadOutlined />
        </span>
        <span className="chat-drop-title">松开以添加图片或文件</span>
        <span className="chat-drop-sub">按 Esc 取消</span>
      </motion.div>
    </motion.div>
  );
});

function dragCarriesFiles(types: DOMStringList | readonly string[]): boolean {
  return Array.from(types).includes('Files');
}

function PishApp({ dark, onToggleDark }: { dark: boolean; onToggleDark: () => void }) {
  const { message, modal, notification: toast } = AntdApp.useApp();
  const touchInput = useMemo(
    () =>
      typeof window !== 'undefined' &&
      window.matchMedia('(hover: none), (pointer: coarse)').matches,
    [],
  );
  const [authState, setAuthState] = useState<
    'checking' | 'login' | 'unavailable' | 'ready'
  >('checking');
  const [booted, setBooted] = useState(false);
  const [conversations, setConversations] = useState<ConversationMeta[]>([]);
  const [conversationsHasMore, setConversationsHasMore] = useState(false);
  const [loadingMoreConversations, setLoadingMoreConversations] = useState(false);
  const [activeId, setActiveId] = useState<string | null>(null);
  const [view, setView] = useState<'chat' | 'cron' | 'settings'>('chat');
  const [settingsSection, setSettingsSection] = useState<SettingsSection>('config');
  const [detail, setDetail] = useState<ConversationDetail | null>(null);
  const [steerDefault, setSteerDefault] = useState(true);
  const [detailError, setDetailError] = useState<{
    conversationId: string;
    message: string;
  } | null>(null);
  const [detailRetryToken, setDetailRetryToken] = useState(0);
  const [syncedDetailId, setSyncedDetailId] = useState<string | null>(null);
  const [connectionStatus, setConnectionStatus] = useState<GatewayConnectionStatus>(() =>
    backend.getConnectionStatus(),
  );
  const [connectionRecovered, setConnectionRecovered] = useState(false);
  const [models, setModels] = useState<string[]>([]);
  const [modelsLoading, setModelsLoading] = useState(true);
  const [modelsError, setModelsError] = useState<string | null>(null);
  const [notifications, setNotifications] = useState<NotificationInfo[]>([]);
  const [unreadCount, setUnreadCount] = useState(0);
  const [notificationsHasMore, setNotificationsHasMore] = useState(false);
  const [loadingMoreNotifications, setLoadingMoreNotifications] = useState(false);
  const [notificationsOpen, setNotificationsOpen] = useState(false);
  const [pendingCronRunId, setPendingCronRunId] = useState<string | null>(null);
  const [subagents, setSubagents] = useState<SubagentInfo[]>([]);
  const [subagentsLoading, setSubagentsLoading] = useState(false);
  const [subagentsOpen, setSubagentsOpen] = useState(false);
  const [selectedSubagentId, setSelectedSubagentId] = useState<string | null>(null);
  const [subagentDetail, setSubagentDetail] = useState<SubagentDetailResult | null>(null);
  const [subagentLoading, setSubagentLoading] = useState(false);
  const [subagentError, setSubagentError] = useState<string | null>(null);
  const [subagentHistoryLoading, setSubagentHistoryLoading] = useState(false);
  const [processes, setProcesses] = useState<BackgroundProcessInfo[]>([]);
  const [processesLoading, setProcessesLoading] = useState(false);
  const [processesOpen, setProcessesOpen] = useState(false);
  const [selectedProcessId, setSelectedProcessId] = useState<string | null>(null);
  const [composerPrefill, setComposerPrefill] = useState<{
    conversationId: string;
    text: string;
    seq: number;
  } | null>(null);
  const [loadingHistory, setLoadingHistory] = useState(false);
  const [discarding, setDiscarding] = useState(false);
  const [retryingPaused, setRetryingPaused] = useState(false);
  const [pendingFocus, setPendingFocus] = useState<PendingFocus | null>(null);
  const [sidebarOpen, setSidebarOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [draggingFiles, setDraggingFiles] = useState(false);
  const dragDepthRef = useRef(0);
  const draftIdsSnapshot = useSyncExternalStore(
    subscribeDrafts,
    getDraftIdsSnapshot,
    () => '',
  );
  const draftConversationIds = useMemo(
    () => new Set(draftIdsSnapshot ? draftIdsSnapshot.split('\n') : []),
    [draftIdsSnapshot],
  );
  const [renameTarget, setRenameTarget] = useState<ConversationMeta | null>(null);
  const [renameValue, setRenameValue] = useState('');
  useEffect(() => {
    const handleComposerShortcut = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && !event.altKey && event.key === '/') {
        if (focusComposerInput()) event.preventDefault();
      }
    };
    window.addEventListener('keydown', handleComposerShortcut);
    return () => window.removeEventListener('keydown', handleComposerShortcut);
  }, []);
  const notificationBase = useMemo(
    () => ({ notifications, unreadCount }),
    [notifications, unreadCount],
  );
  const [notificationOverlay, markReadOptimistic] = useOptimistic<
    NotificationOverlay,
    NotificationReadAction
  >(notificationBase, applyNotificationRead);
  const activeIdRef = useRef<string | null>(null);
  const focusLoadingRef = useRef(false);
  const focusScrollTimerRef = useRef<number | null>(null);
  const focusFlashTimerRef = useRef<number | null>(null);
  const focusFlashElementRef = useRef<HTMLElement | null>(null);
  const composerPrefillSeqRef = useRef(0);
  const messageActionBusyRef = useRef(false);
  const pendingSendsRef = useRef<Map<string, PendingSend>>(new Map());
  const retrySubmissionIdsRef = useRef<Map<string, string>>(new Map());
  const {
    activeStagedAttachments,
    activeUploadTasks,
    activeUploading,
    getStagedAttachments,
    hasActiveUploads,
    handleFiles,
    retryUploadTask,
    cancelUploadTask,
    replaceStagedAttachments,
    clearStagedAttachments,
    clearConversationAttachments: clearConversationFiles,
    resetAttachments,
  } = useComposerAttachments({ backend, activeId, message });
  const clearConversationAttachments = useCallback(
    (conversationId: string) => {
      clearConversationFiles(conversationId);
      pendingSendsRef.current.delete(conversationId);
      retrySubmissionIdsRef.current.delete(conversationId);
    },
    [clearConversationFiles],
  );
  const detailRunning = Boolean(detail?.running);
  const pendingClarify = detail?.pendingClarify ?? null;
  const pendingClarifyId = pendingClarify?.clarifyId ?? null;

  const scrollToClarify = useCallback((clarifyId: string) => {
    if (!clarifyId) return;
    const element = document.querySelector<HTMLElement>(
      `[data-clarify-id="${CSS.escape(clarifyId)}"]`,
    );
    element?.scrollIntoView({ block: 'center', behavior: 'smooth' });
  }, []);

  useEffect(() => {
    if (!pendingClarifyId || authState !== 'ready' || view !== 'chat') return;
    const frame = window.requestAnimationFrame(() => {
      scrollToClarify(pendingClarifyId);
    });
    return () => window.cancelAnimationFrame(frame);
  }, [pendingClarifyId, authState, view, scrollToClarify]);

  useEffect(
    () => () => {
      if (focusScrollTimerRef.current !== null) {
        window.clearTimeout(focusScrollTimerRef.current);
      }
      if (focusFlashTimerRef.current !== null) {
        window.clearTimeout(focusFlashTimerRef.current);
      }
      focusFlashElementRef.current?.classList.remove('search-hit-flash');
    },
    [],
  );

  const canAcceptFiles =
    authState === 'ready' &&
    view === 'chat' &&
    detail !== null &&
    selectedSubagentId === null &&
    !detail.pendingClarify;
  useEffect(() => {
    if (canAcceptFiles) return;
    dragDepthRef.current = 0;
    // eslint-disable-next-line react/set-state-in-effect
    setDraggingFiles(false);
  }, [canAcceptFiles]);
  useEffect(() => {
    if (!draggingFiles) return;
    const cancel = () => {
      dragDepthRef.current = 0;
      setDraggingFiles(false);
    };
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') cancel();
    };
    window.addEventListener('keydown', handleKeyDown);
    window.addEventListener('blur', cancel);
    return () => {
      window.removeEventListener('keydown', handleKeyDown);
      window.removeEventListener('blur', cancel);
    };
  }, [draggingFiles]);
  useEffect(() => {
    if (authState !== 'ready') return;
    const preventFileNavigation = (event: DragEvent) => {
      if (dragCarriesFiles(event.dataTransfer?.types ?? [])) event.preventDefault();
    };
    window.addEventListener('dragover', preventFileNavigation);
    window.addEventListener('drop', preventFileNavigation);
    return () => {
      window.removeEventListener('dragover', preventFileNavigation);
      window.removeEventListener('drop', preventFileNavigation);
    };
  }, [authState]);
  const handleClarifyAnswer = useCallback(
    async (clarifyId: string, values: string[]) => {
      const conversationId = activeIdRef.current;
      if (!conversationId) return;
      try {
        await backend.answerClarify(conversationId, clarifyId, values);
      } catch (error) {
        message.error(errorText(error));
      }
    },
    [message],
  );
  const clearComposerPrefill = useCallback(() => {
    setComposerPrefill(null);
  }, []);
  const handleRewindMessage = useCallback(
    (userOffset: number) => {
      const conversationId = activeIdRef.current;
      if (!conversationId || messageActionBusyRef.current) return;
      modal.confirm({
        title: '撤回这条消息？',
        content:
          '这条消息以及其后的回复会从当前对话上下文中移除，消息内容会放回输入框供你修改后重新发送。',
        okText: '撤回并编辑',
        cancelText: '取消',
        centered: true,
        onOk: async () => {
          if (messageActionBusyRef.current) return;
          messageActionBusyRef.current = true;
          try {
            const result = await backend.rewindConversation(conversationId, {
              userOffset,
            });
            setDraft(conversationId, result.editorText);
            pendingSendsRef.current.delete(conversationId);
            replaceStagedAttachments(conversationId, result.editorAttachments ?? []);
            if (activeIdRef.current !== conversationId) return;
            composerPrefillSeqRef.current += 1;
            setComposerPrefill({
              conversationId,
              text: result.editorText,
              seq: composerPrefillSeqRef.current,
            });
            try {
              const loaded = await backend.getConversation(conversationId);
              if (activeIdRef.current === conversationId) setDetail(loaded);
            } catch {
              // The rewind snapshot event still refreshes the subscribed view.
            }
            message.success('已撤回，可在输入框中修改后重新发送');
          } catch (error) {
            message.error(errorText(error));
          } finally {
            messageActionBusyRef.current = false;
          }
        },
      });
    },
    [message, modal, replaceStagedAttachments],
  );
  const handleRetryMessage = useCallback(() => {
    if (messageActionBusyRef.current) return;
    const conversationId = activeIdRef.current;
    if (!conversationId) return;
    messageActionBusyRef.current = true;
    const submissionId =
      retrySubmissionIdsRef.current.get(conversationId) ?? newSubmissionId();
    retrySubmissionIdsRef.current.set(conversationId, submissionId);
    void (async () => {
      try {
        const result = await backend.retryConversation(
          conversationId,
          undefined,
          submissionId,
        );
        retrySubmissionIdsRef.current.delete(conversationId);
        if (activeIdRef.current !== conversationId) return;
        if (result.paused) {
          message.warning(
            '队列仍在恢复暂停中：请先清空排队消息和待生效插话，或点击“丢弃未知回合”继续',
          );
        } else if (result.queued) {
          message.info(`已撤回上一条提问并排队（第 ${result.position ?? 1} 位）`);
        } else {
          message.success('已撤回上一条提问并重新发送');
        }
      } catch (error) {
        if (
          error instanceof GatewayRequestError &&
          (error.code === 'submission_cancelled' ||
            error.code === 'submission_incomplete')
        ) {
          retrySubmissionIdsRef.current.delete(conversationId);
        }
        if (activeIdRef.current === conversationId) message.error(errorText(error));
      } finally {
        messageActionBusyRef.current = false;
      }
    })();
  }, [message]);
  const loadOlderRef = useRef<() => void>(() => undefined);
  const onLoadOlder = useCallback(() => {
    loadOlderRef.current();
  }, []);
  useEffect(() => {
    loadOlderRef.current = () => {
      void handleLoadOlder();
    };
  });
  const openNotificationRef = useRef<(item: NotificationInfo) => void>(() => undefined);
  const pendingSidebarActionRef = useRef<(() => void) | null>(null);
  const pendingSubagentsActionRef = useRef<(() => void) | null>(null);
  const pendingNotificationsActionRef = useRef<(() => void) | null>(null);

  const confirmDiscard = (action: () => void, title = '放弃未保存的修改？') => {
    if (!hasUnsavedChanges()) {
      action();
      return;
    }
    modal.confirm({
      title,
      content: '离开后，尚未保存的修改将会丢失。',
      okText: '放弃修改',
      cancelText: '继续编辑',
      okButtonProps: { danger: true },
      centered: true,
      zIndex: 1200,
      onOk: action,
    });
  };

  useEffect(() => {
    const handleBeforeUnload = (event: BeforeUnloadEvent) => {
      if (!hasUnsavedChanges()) return;
      event.preventDefault();
      event.returnValue = '';
    };
    window.addEventListener('beforeunload', handleBeforeUnload);
    return () => window.removeEventListener('beforeunload', handleBeforeUnload);
  }, []);

  useEffect(() => {
    let recovering = false;
    let recoverTimer: number | null = null;
    const clearRecoverTimer = () => {
      if (recoverTimer !== null) {
        window.clearTimeout(recoverTimer);
        recoverTimer = null;
      }
    };
    const unsubscribe = backend.onConnectionStatusChange((status) => {
      setConnectionStatus(status);
      if (status === 'reconnecting') {
        recovering = true;
        clearRecoverTimer();
        setConnectionRecovered(false);
        return;
      }
      if (status === 'connected') {
        if (!recovering) return;
        recovering = false;
        setConnectionRecovered(true);
        clearRecoverTimer();
        recoverTimer = window.setTimeout(() => {
          recoverTimer = null;
          setConnectionRecovered(false);
        }, 1800);
        return;
      }
      if (status === 'disconnected') {
        recovering = false;
        clearRecoverTimer();
        setConnectionRecovered(false);
      }
    });
    return () => {
      unsubscribe();
      clearRecoverTimer();
    };
  }, []);

  useEffect(() => {
    activeIdRef.current = activeId;
  }, [activeId]);

  const fetchModels = async (refresh = false) => {
    try {
      const result = await backend.listModels({ refresh });
      setModels((prev) =>
        result.models.length > 0 || !result.error ? result.models : prev,
      );
      setModelsError(result.error ?? null);
    } catch (error) {
      setModelsError(errorText(error));
    } finally {
      setModelsLoading(false);
    }
  };

  const refreshModels = async (refresh = false) => {
    setModelsLoading(true);
    await fetchModels(refresh);
  };

  const refreshNotifications = async () => {
    try {
      const result = await backend.listNotifications({
        limit: NOTIFICATION_PAGE_SIZE,
        offset: 0,
      });
      setNotifications(result.notifications);
      setUnreadCount(result.unreadCount);
      setNotificationsHasMore(result.notifications.length >= NOTIFICATION_PAGE_SIZE);
    } catch (error) {
      message.error(`加载通知失败：${errorText(error)}`);
    }
  };

  const loadMoreNotifications = async () => {
    if (loadingMoreNotifications || !notificationsHasMore) return;
    setLoadingMoreNotifications(true);
    try {
      const result = await backend.listNotifications({
        limit: NOTIFICATION_PAGE_SIZE,
        offset: notifications.length,
      });
      setNotifications((prev) => {
        const existing = new Set(prev.map((entry) => entry.id));
        return [...prev, ...result.notifications.filter((entry) => !existing.has(entry.id))];
      });
      setUnreadCount(result.unreadCount);
      setNotificationsHasMore(result.notifications.length >= NOTIFICATION_PAGE_SIZE);
    } catch (error) {
      message.error(`加载更多通知失败：${errorText(error)}`);
    } finally {
      setLoadingMoreNotifications(false);
    }
  };

  const refreshSubagents = async () => {
    const conversationId = activeIdRef.current;
    if (!conversationId) return;
    setSubagentsLoading(true);
    try {
      const result = await backend.listSubagents(conversationId);
      if (activeIdRef.current === conversationId) {
        setSubagents(result.subagents);
      }
    } catch (error) {
      if (!isNotFoundError(error)) message.error(errorText(error));
    } finally {
      setSubagentsLoading(false);
    }
  };

  const refreshProcesses = async () => {
    const conversationId = activeIdRef.current;
    if (!conversationId) return;
    setProcessesLoading(true);
    try {
      const result = await backend.listProcesses(conversationId);
      if (activeIdRef.current === conversationId) {
        setProcesses(result.processes);
      }
    } catch (error) {
      if (!isNotFoundError(error)) message.error(errorText(error));
    } finally {
      setProcessesLoading(false);
    }
  };

  const handleMarkRead = (item: NotificationInfo) => {
    if (item.read) return;
    startTransition(async () => {
      markReadOptimistic({ id: item.id });
      try {
        await backend.markNotificationRead(item.id);
        setNotifications((prev) =>
          prev.map((entry) => (entry.id === item.id ? { ...entry, read: true } : entry)),
        );
        setUnreadCount((prev) => Math.max(0, prev - 1));
      } catch (error) {
        message.error(errorText(error));
      }
    });
  };

  const handleMarkAllRead = () => {
    startTransition(async () => {
      markReadOptimistic('all');
      try {
        await backend.markAllNotificationsRead();
        setNotifications((prev) => prev.map((entry) => ({ ...entry, read: true })));
        setUnreadCount(0);
      } catch (error) {
        message.error(errorText(error));
      }
    });
  };

  const openNotificationTarget = async (item: NotificationInfo) => {
    if (!item.read) {
      try {
        await backend.markNotificationRead(item.id);
        setNotifications((prev) =>
          prev.map((entry) => (entry.id === item.id ? { ...entry, read: true } : entry)),
        );
        setUnreadCount((prev) => Math.max(0, prev - 1));
      } catch (error) {
        if (isNotFoundError(error)) {
          setNotifications((prev) => prev.filter((entry) => entry.id !== item.id));
          setNotificationsOpen(false);
          void refreshNotifications();
          return;
        }
        message.error(errorText(error));
      }
    }
    if (item.kind.startsWith('cron_') && item.sourceRunId) {
      const runId = item.sourceRunId;
      setSelectedSubagentId(null);
      setSubagentDetail(null);
      setSubagentError(null);
      setProcessesOpen(false);
      setSelectedProcessId(null);
      setView('cron');
      setPendingCronRunId(runId);
      setSidebarOpen(false);
      setSettingsOpen(false);
      return;
    }
    if (item.sourceSessionId) {
      const sessionId = item.sourceSessionId;
      setSelectedSubagentId(null);
      setSubagentDetail(null);
      setSubagentError(null);
      setProcessesOpen(false);
      setSelectedProcessId(null);
      setView('chat');
      setSidebarOpen(false);
      setSettingsOpen(false);
      if (activeIdRef.current !== sessionId) {
        setProcesses([]);
        setPendingFocus(null);
        setDetail(backend.peekConversation(sessionId));
        setActiveId(sessionId);
      }
    }
  };

  const handleNotificationOpen = (item: NotificationInfo) => {
    const openIt = () => {
      runAfterDrawerCloses(
        notificationsOpen,
        setNotificationsOpen,
        pendingNotificationsActionRef,
        () => {
          void openNotificationTarget(item);
        },
      );
    };
    const navigates =
      Boolean(item.sourceSessionId) ||
      (item.kind.startsWith('cron_') && Boolean(item.sourceRunId));
    if (navigates) confirmDiscard(openIt);
    else openIt();
  };

  useEffect(() => {
    openNotificationRef.current = handleNotificationOpen;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [handleNotificationOpen]);

  useEffect(() => {
    let disposed = false;
    backend.setAuthLostHandler(() => {
      if (!disposed) {
        setBooted(false);
        setDetailError(null);
        setAuthState('login');
      }
    });
    const unsubscribeStatus = backend.onConnectionStatusChange((status) => {
      if (disposed || status !== 'connected') return;
      setAuthState((previous) =>
        previous === 'checking' || previous === 'unavailable' ? 'ready' : previous,
      );
    });
    void (async () => {
      let connectionAttempted = false;
      try {
        const authenticated = await backend.isAuthenticated();
        if (disposed) return;
        if (!authenticated) {
          setAuthState('login');
          return;
        }
        connectionAttempted = true;
        await backend.connect();
        if (!disposed) setAuthState('ready');
      } catch (error) {
        if (disposed) return;
        if (error instanceof AuthRequiredError) {
          setAuthState('login');
          return;
        }
        setAuthState('unavailable');
        if (!connectionAttempted) {
          void backend.connect().catch(() => undefined);
        }
      }
    })();
    return () => {
      disposed = true;
      unsubscribeStatus();
      backend.setAuthLostHandler(null);
    };
  }, []);

  useEffect(() => {
    if (authState !== 'ready') return;
    let disposed = false;
    const refreshGlobalLists = () => {
      void backend
        .listConversations({ limit: CONVERSATION_PAGE_SIZE, offset: 0 })
        .then((result) => {
          if (disposed) return;
          setConversations(result.conversations);
          setConversationsHasMore(result.hasMore);
        })
        .catch(() => undefined);
      void backend
        .listNotifications({ limit: NOTIFICATION_PAGE_SIZE, offset: 0 })
        .then((result) => {
          if (disposed) return;
          setNotifications(result.notifications);
          setUnreadCount(result.unreadCount);
          setNotificationsHasMore(result.notifications.length >= NOTIFICATION_PAGE_SIZE);
        })
        .catch(() => undefined);
    };
    const unsubscribe = backend.subscribeGlobal((event) => {
      if (event.type === 'conversation_upsert') {
        setConversations((prev) => {
          const others = prev.filter((item) => item.id !== event.meta.id);
          return [...others, event.meta].sort((a, b) =>
            b.updatedAt.localeCompare(a.updatedAt),
          );
        });
        setDetail((prev) =>
          prev && prev.meta.id === event.meta.id ? { ...prev, meta: event.meta } : prev,
        );
        return;
      }
      if (event.type === 'conversation_removed') {
        clearConversationAttachments(event.id);
        setConversations((prev) => prev.filter((item) => item.id !== event.id));
        setDetail((prev) => (prev && prev.meta.id === event.id ? null : prev));
        return;
      }
      if (event.type === 'resync_required') {
        message.warning('实时事件同步落后，正在重新同步会话');
        refreshGlobalLists();
        return;
      }
      if (event.type === 'reconnected') {
        refreshGlobalLists();
        return;
      }
      if (event.type === 'notification_created') {
        const item = event.notification;
        setNotifications((prev) =>
          prev.some((entry) => entry.id === item.id) ? prev : [item, ...prev].slice(0, 200),
        );
        setUnreadCount(event.unreadCount);
        if (
          typeof Notification !== 'undefined' &&
          Notification.permission === 'granted' &&
          document.visibilityState !== 'visible'
        ) {
          try {
            new Notification(item.title || '计划任务通知', { body: item.body });
          } catch {
            // Some platforms reject constructor options; the in-page toast still shows.
          }
        }
        const preview =
          item.body.length > 180 ? `${item.body.slice(0, 180)}…` : item.body;
        toast.open({
          key: item.id,
          message: item.title || '计划任务通知',
          description: (
            <div className="notification-toast">
              <div className="notification-toast-body">{preview}</div>
              {item.sourceRunId && (
                <Button
                  size="small"
                  type="primary"
                  onClick={() => void openNotificationRef.current(item)}
                >
                  查看运行
                </Button>
              )}
            </div>
          ),
          placement: 'topRight',
        });
      }
    });

    void (async () => {
      try {
        const result = await backend.listNotifications({
          limit: NOTIFICATION_PAGE_SIZE,
          offset: 0,
        });
        if (disposed) return;
        setNotifications(result.notifications);
        setUnreadCount(result.unreadCount);
        setNotificationsHasMore(result.notifications.length >= NOTIFICATION_PAGE_SIZE);
      } catch (error) {
        if (!disposed) message.error(`加载通知失败：${errorText(error)}`);
      }
    })();

    void (async () => {
      try {
        const result = await backend.listConversations({
          limit: CONVERSATION_PAGE_SIZE,
          offset: 0,
        });
        if (disposed) return;
        setConversations(result.conversations);
        setConversationsHasMore(result.hasMore);
        setActiveId((current) => current ?? result.conversations[0]?.id ?? null);
      } catch (error) {
        if (!disposed) message.error(errorText(error));
      } finally {
        if (!disposed) setBooted(true);
      }
    })();

    return () => {
      disposed = true;
      unsubscribe();
    };
  }, [authState, message, toast, clearConversationAttachments]);

  useEffect(() => {
    if (authState === 'ready') {
      void (async () => {
        await fetchModels();
      })();
    }
    // Models are loaded once per auth transition.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [authState]);

  useEffect(() => {
    if (authState !== 'ready' || !activeId) return;
    const conversationId = activeId;
    let disposed = false;
    let unsubscribe: () => void = () => undefined;
    void (async () => {
      try {
        const cached = backend.peekConversation(conversationId);
        if (cached) {
          setDetail((prev) =>
            prev && prev.meta.id === conversationId ? prev : cached,
          );
          setDetailError(null);
        }
        const loaded = await backend.getConversation(conversationId);
        if (disposed) {
          backend.releaseConversation(conversationId);
          return;
        }
        setDetail(loaded);
        setDetailError(null);
        unsubscribe = backend.subscribe(conversationId, (event) => {
          if (disposed) return;
          setDetail((prev) =>
            prev && prev.meta.id === conversationId ? applyConversationEvent(prev, event) : prev,
          );
        });
        setSyncedDetailId(conversationId);
      } catch (error) {
        if (!disposed) {
          setDetail(null);
          setSyncedDetailId(null);
          setDetailError({
            conversationId,
            message: isNotFoundError(error)
              ? '该会话不存在或已被删除，请从会话列表选择其他会话或新建会话。'
              : errorText(error),
          });
        }
      }
    })();
    return () => {
      disposed = true;
      unsubscribe();
    };
  }, [authState, activeId, detailRetryToken]);

  useConversationPolling({
    backend,
    authState,
    view,
    activeId,
    detailRunning,
    selectedSubagentId,
    setSubagents,
    setSubagentsLoading,
    setProcesses,
    setSubagentDetail,
    setSubagentError,
    setSubagentLoading,
  });

  useEffect(() => {
    if (
      authState !== 'ready' ||
      !pendingFocus ||
      !detail ||
      detail.meta.id !== pendingFocus.sessionId ||
      syncedDetailId !== pendingFocus.sessionId
    ) {
      return;
    }
    const { sessionId, messageId, snippet, tries, snapshotTried } = pendingFocus;
    const targetMessage = findFocusMessage(detail.messages, messageId);
    if (targetMessage) {
      const targetId = targetMessage.id;
      queueMicrotask(() => setPendingFocus(null));
      if (focusScrollTimerRef.current !== null) {
        window.clearTimeout(focusScrollTimerRef.current);
      }
      if (focusFlashTimerRef.current !== null) {
        window.clearTimeout(focusFlashTimerRef.current);
        focusFlashTimerRef.current = null;
      }
      focusFlashElementRef.current?.classList.remove('search-hit-flash');
      focusFlashElementRef.current = null;
      focusScrollTimerRef.current = window.setTimeout(() => {
        focusScrollTimerRef.current = null;
        const element = document.querySelector(
          `[data-message-id="${CSS.escape(targetId)}"]`,
        ) as HTMLElement | null;
        if (!element) return;
        element.scrollIntoView({ block: 'center', behavior: 'smooth' });
        element.classList.add('search-hit-flash');
        focusFlashElementRef.current = element;
        focusFlashTimerRef.current = window.setTimeout(() => {
          focusFlashTimerRef.current = null;
          if (focusFlashElementRef.current === element) {
            focusFlashElementRef.current = null;
          }
          element.classList.remove('search-hit-flash');
        }, 2200);
      }, 80);
      return;
    }
    if (!snapshotTried && hasTemporaryMessages(detail)) {
      if (focusLoadingRef.current) return;
      focusLoadingRef.current = true;
      void (async () => {
        try {
          const loaded = await backend.refreshConversationSnapshot(sessionId);
          setDetail((prev) => (prev && prev.meta.id === sessionId ? loaded : prev));
          setPendingFocus((prev) =>
            prev && prev.sessionId === sessionId && prev.messageId === messageId
              ? { ...prev, snapshotTried: true }
              : prev,
          );
        } catch (error) {
          message.error(errorText(error));
          setPendingFocus(null);
        } finally {
          focusLoadingRef.current = false;
        }
      })();
      return;
    }
    if (
      tries < 5 &&
      detail.hasMore &&
      detail.nextBeforeSeq != null &&
      !focusLoadingRef.current
    ) {
      const beforeSeq = detail.nextBeforeSeq;
      focusLoadingRef.current = true;
      void (async () => {
        try {
          const page = await backend.loadHistory(sessionId, beforeSeq, HISTORY_PAGE_SIZE);
          setDetail((prev) => {
            if (!prev || prev.meta.id !== sessionId) return prev;
            const existing = new Set(prev.messages.map((item) => item.id));
            const older = page.messages.filter((item) => !existing.has(item.id));
            return {
              ...prev,
              messages: [...older, ...prev.messages],
              hasMore: page.hasMore,
              nextBeforeSeq: page.nextBeforeSeq ?? undefined,
            };
          });
          setPendingFocus((prev) =>
            prev && prev.sessionId === sessionId && prev.messageId === messageId
              ? { ...prev, tries: tries + 1 }
              : prev,
          );
        } catch (error) {
          message.error(errorText(error));
          setPendingFocus(null);
        } finally {
          focusLoadingRef.current = false;
        }
      })();
      return;
    }
    if (!detail.hasMore || tries >= 5) {
      queueMicrotask(() => {
        message.info(`命中消息位于更早或已归档历史：${snippet}`);
        setPendingFocus(null);
      });
    }
  }, [authState, detail, pendingFocus, message, syncedDetailId]);

  const bubbleRole = useMemo<NonNullable<BubbleListProps['role']>>(
    () => ({
      ai: {
        placement: 'start',
        variant: 'borderless',
        shape: 'default',
        avatar: <BrandMark size={28} />,
        classNames: { root: 'pish-bubble-ai', content: 'pish-ai-content' },
      },
      user: {
        placement: 'end',
        variant: 'filled',
        shape: 'corner',
        classNames: { root: 'pish-bubble-user', content: 'pish-user-content' },
      },
      system: {
        placement: 'start',
        variant: 'borderless',
        shape: 'default',
        classNames: {
          root: 'pish-bubble-system',
          content: 'pish-bubble-system-content',
        },
      },
      history: {
        placement: 'start',
        variant: 'borderless',
        shape: 'default',
        rootClassName: 'pish-bubble-history',
      },
    }),
    [],
  );

  const handleLogin = async (token: string) => {
    await backend.login(token);
    await backend.connect();
    resetAttachments();
    clearAllDrafts();
    pendingSendsRef.current.clear();
    retrySubmissionIdsRef.current.clear();
    setBooted(false);
    setActiveId(null);
    setView('chat');
    setDetail(null);
    setDetailError(null);
    setSyncedDetailId(null);
    setConversations([]);
    setConversationsHasMore(false);
    setNotifications([]);
    setUnreadCount(0);
    setNotificationsHasMore(false);
    setLoadingMoreNotifications(false);
    setNotificationsOpen(false);
    setSubagents([]);
    setSubagentsOpen(false);
    setSelectedSubagentId(null);
    setSubagentDetail(null);
    setSubagentError(null);
    setProcesses([]);
    setProcessesOpen(false);
    setSelectedProcessId(null);
    setPendingFocus(null);
    setSidebarOpen(false);
    setSettingsOpen(false);
    setAuthState('ready');
  };

  const handleLogout = () => {
    resetAttachments();
    void (async () => {
      await backend.logout().catch(() => undefined);
      clearAllDrafts();
      pendingSendsRef.current.clear();
      retrySubmissionIdsRef.current.clear();
      setBooted(false);
      setActiveId(null);
      setView('chat');
      setDetail(null);
      setDetailError(null);
      setSyncedDetailId(null);
      setConversations([]);
      setConversationsHasMore(false);
      setNotifications([]);
      setUnreadCount(0);
      setNotificationsHasMore(false);
      setNotificationsOpen(false);
      setSubagents([]);
      setSubagentsOpen(false);
      setSelectedSubagentId(null);
      setSubagentDetail(null);
      setSubagentError(null);
      setProcesses([]);
      setProcessesOpen(false);
      setSelectedProcessId(null);
      setPendingFocus(null);
      setSidebarOpen(false);
      setSettingsOpen(false);
      setAuthState('login');
    })();
  };

  if (authState === 'checking') {
    return (
      <div className="login-screen">
        <div className="center-state">
          <UiLoadingState title="正在连接…" />
        </div>
      </div>
    );
  }
  if (authState === 'unavailable') {
    return (
      <div className="login-screen">
        <div className="center-state">
          <UiEmptyState
            tone="danger"
            icon={<CloseCircleOutlined />}
            title="无法连接服务器"
            description="网络异常或服务暂不可用，正在自动重试连接。"
            actions={
              <Button
                type="primary"
                icon={<ReloadOutlined />}
                onClick={() => {
                  setAuthState('checking');
                  void backend
                    .connect()
                    .then(() => setAuthState('ready'))
                    .catch(() => setAuthState('unavailable'));
                }}
              >
                重试
              </Button>
            }
          />
        </div>
      </div>
    );
  }
  if (authState === 'login') {
    return <LoginView onLogin={handleLogin} />;
  }

  const canMutateMessages =
    view === 'chat' &&
    detail !== null &&
    !detail.running &&
    !detail.paused &&
    !detail.pendingClarify &&
    detail.queue.length === 0 &&
    (detail.steers?.length ?? 0) === 0;

  const selectConversation = (id: string) => {
    const apply = () => {
      setSidebarOpen(false);
      setView('chat');
      setSelectedSubagentId(null);
      setSubagentDetail(null);
      setSubagentError(null);
      setSubagentsOpen(false);
      setProcessesOpen(false);
      setSelectedProcessId(null);
      if (id === activeId) {
        if (detailError?.conversationId === id) {
          setDetailError(null);
          setDetailRetryToken((value) => value + 1);
        }
        return;
      }
      setDetailError(null);
      setProcesses([]);
      setPendingFocus(null);
      setSettingsOpen(false);
      setDetail(backend.peekConversation(id));
      setActiveId(id);
    };
    const run = () =>
      runAfterDrawerCloses(sidebarOpen, setSidebarOpen, pendingSidebarActionRef, apply);
    if (id === activeId && view === 'chat') {
      run();
      return;
    }
    confirmDiscard(run);
  };

  const handleNewConversation = () => {
    const createAndSwitch = async () => {
      try {
        const meta = await backend.createConversation();
        setView('chat');
        setSubagents([]);
        setSubagentsOpen(false);
        setSelectedSubagentId(null);
        setSubagentDetail(null);
        setSubagentError(null);
        setProcesses([]);
        setProcessesOpen(false);
        setSelectedProcessId(null);
        setPendingFocus(null);
        setSettingsOpen(false);
        setSidebarOpen(false);
        setDetail(null);
        setDetailError(null);
        setActiveId(meta.id);
        setBooted(true);
      } catch (error) {
        message.error(errorText(error));
      }
    };
    confirmDiscard(() =>
      runAfterDrawerCloses(sidebarOpen, setSidebarOpen, pendingSidebarActionRef, () => {
        void createAndSwitch();
      }),
    );
  };

  const handleSearchHit = (hit: SearchHit) => {
    const apply = () => {
      setPendingFocus({
        sessionId: hit.sessionId,
        messageId: hit.messageId,
        snippet: hit.snippet,
        tries: 0,
        snapshotTried: false,
      });
      setSidebarOpen(false);
      setView('chat');
      setSubagentsOpen(false);
      setSelectedSubagentId(null);
      setSubagentDetail(null);
      setSubagentError(null);
      setProcessesOpen(false);
      setSelectedProcessId(null);
      if (activeId !== hit.sessionId) {
        setProcesses([]);
        setSettingsOpen(false);
        setDetail(backend.peekConversation(hit.sessionId));
        setDetailError(null);
        setSyncedDetailId(null);
        setActiveId(hit.sessionId);
      }
    };
    confirmDiscard(() =>
      runAfterDrawerCloses(sidebarOpen, setSidebarOpen, pendingSidebarActionRef, apply),
    );
  };

  const confirmDelete = (conversation: ConversationMeta) => {
    modal.confirm({
      title: '删除会话',
      content: `确定删除「${conversation.title || '新会话'}」吗？消息历史、附件与排队消息会一并清除。`,
      okText: '删除',
      cancelText: '取消',
      okButtonProps: { danger: true },
      centered: true,
      onOk: async () => {
        const next = conversations.find((item) => item.id !== conversation.id);
        try {
          await backend.deleteConversation(conversation.id);
          removeDraft(conversation.id);
          clearConversationAttachments(conversation.id);
          if (activeId === conversation.id) {
            setSettingsOpen(false);
            setSubagentsOpen(false);
            setSubagents([]);
            setSelectedSubagentId(null);
            setSubagentDetail(null);
            setSubagentError(null);
            setProcessesOpen(false);
            setProcesses([]);
            setSelectedProcessId(null);
            setPendingFocus(null);
            setDetail(next ? backend.peekConversation(next.id) : null);
            setActiveId(next?.id ?? null);
          }
          message.success('会话已删除');
        } catch (error) {
          message.error(errorText(error));
        }
      },
    });
  };

  const handleMenu = (action: 'rename' | 'delete', conversation: ConversationMeta) => {
    setSidebarOpen(false);
    if (action === 'rename') {
      setRenameTarget(conversation);
      setRenameValue(conversation.title || '新会话');
    } else {
      confirmDelete(conversation);
    }
  };

  const submitRename = async () => {
    if (!renameTarget) return;
    const title = renameValue.trim();
    if (!title) {
      message.warning('标题不能为空');
      return;
    }
    try {
      await backend.renameConversation(renameTarget.id, title);
      setRenameTarget(null);
    } catch (error) {
      message.error(errorText(error));
    }
  };

  const handleMainDragEnter = (event: ReactDragEvent<HTMLElement>) => {
    if (!dragCarriesFiles(event.dataTransfer.types)) return;
    event.preventDefault();
    if (!canAcceptFiles) return;
    dragDepthRef.current += 1;
    if (!draggingFiles) setDraggingFiles(true);
  };

  const handleMainDragOver = (event: ReactDragEvent<HTMLElement>) => {
    if (!dragCarriesFiles(event.dataTransfer.types)) return;
    event.preventDefault();
    event.dataTransfer.dropEffect = canAcceptFiles ? 'copy' : 'none';
  };

  const handleMainDragLeave = (event: ReactDragEvent<HTMLElement>) => {
    if (!canAcceptFiles || !draggingFiles) return;
    if (!dragCarriesFiles(event.dataTransfer.types)) return;
    dragDepthRef.current = Math.max(0, dragDepthRef.current - 1);
    if (dragDepthRef.current === 0) setDraggingFiles(false);
  };

  const handleMainDrop = (event: ReactDragEvent<HTMLElement>) => {
    const files = event.dataTransfer.files;
    if (files.length === 0 && !dragCarriesFiles(event.dataTransfer.types)) return;
    event.preventDefault();
    dragDepthRef.current = 0;
    setDraggingFiles(false);
    if (!canAcceptFiles || files.length === 0) return;
    void handleFiles(files);
  };

  const sendText = async (
    raw: string,
    clearAfter = false,
    delivery?: 'steer' | 'queue',
  ): Promise<boolean> => {
    const conversationId = activeIdRef.current;
    if (!conversationId) return false;
    const text = raw.trim();
    const pending = getStagedAttachments(conversationId);
    const attachmentIds = pending.map((item) => item.id);
    if (!text && attachmentIds.length === 0) return false;
    if (hasActiveUploads(conversationId)) {
      message.info('附件仍在上传，请稍候');
      return false;
    }
    const previous = pendingSendsRef.current.get(conversationId);
    const submissionId = samePendingSend(previous, text, attachmentIds, delivery)
      ? previous.submissionId
      : newSubmissionId();
    pendingSendsRef.current.set(conversationId, {
      submissionId,
      text,
      attachmentIds,
      delivery,
    });
    try {
      const result = await backend.sendMessage(
        conversationId,
        text,
        attachmentIds,
        delivery,
        submissionId,
      );
      if (pendingSendsRef.current.get(conversationId)?.submissionId === submissionId) {
        pendingSendsRef.current.delete(conversationId);
      }
      if (clearAfter) {
        clearStagedAttachments(conversationId);
      }
      if (result.paused) {
        message.warning(
          '上一回合被中断，消息已排队但队列已暂停：请点击横幅的“重试上一轮”或“丢弃未知回合”恢复；重试前请先在“排队中”卡片点“清空”并逐条取消“待生效插话”',
        );
      } else if (result.steered) {
        message.info('已插话，将在下一步生效');
      } else if (result.queued) {
        message.info(`已排队（第 ${result.position ?? 1} 位）`);
      }
      return true;
    } catch (error) {
      if (error instanceof GatewayRequestError && error.code === 'submission_cancelled') {
        if (pendingSendsRef.current.get(conversationId)?.submissionId === submissionId) {
          pendingSendsRef.current.delete(conversationId);
        }
      }
      message.error(errorText(error));
      return false;
    }
  };

  const handleStop = async () => {
    if (!activeId) return;
    try {
      const result = await backend.interrupt(activeId);
      if (!result.ok) message.info(result.message ?? '当前没有运行中的回合');
    } catch (error) {
      message.error(errorText(error));
    }
  };

  const handleDiscard = async () => {
    if (!activeId || discarding || retryingPaused) return;
    const conversationId = activeId;
    setDiscarding(true);
    try {
      const result = await backend.discardConversation(conversationId);
      const loaded = await backend.getConversation(conversationId).catch(() => null);
      if (loaded && activeIdRef.current === conversationId) setDetail(loaded);
      if (activeIdRef.current === conversationId) {
        message.success(
          result.resolved > 0
            ? `已丢弃 ${result.resolved} 个未知回合并恢复队列`
            : '当前没有待丢弃的未知回合',
        );
      }
    } catch (error) {
      const loaded = await backend.getConversation(conversationId).catch(() => null);
      if (loaded && activeIdRef.current === conversationId) setDetail(loaded);
      if (activeIdRef.current === conversationId) message.error(errorText(error));
    } finally {
      setDiscarding(false);
    }
  };

  const handleRecoveryRetry = async () => {
    if (!activeId || retryingPaused || discarding) return;
    const conversationId = activeId;
    const submissionId =
      retrySubmissionIdsRef.current.get(conversationId) ?? newSubmissionId();
    retrySubmissionIdsRef.current.set(conversationId, submissionId);
    setRetryingPaused(true);
    try {
      const result = await backend.retryConversation(
        conversationId,
        undefined,
        submissionId,
      );
      retrySubmissionIdsRef.current.delete(conversationId);
      const loaded = await backend.getConversation(conversationId).catch(() => null);
      if (loaded && activeIdRef.current === conversationId) setDetail(loaded);
      if (activeIdRef.current !== conversationId) return;
      if (result.paused) {
        retrySubmissionIdsRef.current.delete(conversationId);
        message.warning(
          '队列仍在恢复暂停中：请先在“排队中”卡片点“清空”并逐条取消“待生效插话”，或改用“丢弃未知回合”恢复',
        );
      } else if (result.queued) {
        message.info(`已重试上一轮并排队（第 ${result.position ?? 1} 位）`);
      } else {
        message.success('已解除中断标记并重试上一轮');
      }
    } catch (error) {
      if (
        error instanceof GatewayRequestError &&
        (error.code === 'submission_cancelled' ||
          error.code === 'submission_incomplete')
      ) {
        retrySubmissionIdsRef.current.delete(conversationId);
      }
      const loaded = await backend.getConversation(conversationId).catch(() => null);
      if (loaded && activeIdRef.current === conversationId) setDetail(loaded);
      if (activeIdRef.current === conversationId) message.error(errorText(error));
    } finally {
      setRetryingPaused(false);
    }
  };

  const loadMoreConversations = async () => {
    if (loadingMoreConversations || !conversationsHasMore) return;
    setLoadingMoreConversations(true);
    try {
      const result = await backend.listConversations({
        limit: CONVERSATION_PAGE_SIZE,
        offset: conversations.length,
      });
      setConversations((prev) => {
        const existing = new Set(prev.map((item) => item.id));
        return [...prev, ...result.conversations.filter((item) => !existing.has(item.id))];
      });
      setConversationsHasMore(result.hasMore);
    } catch (error) {
      message.error(errorText(error));
    } finally {
      setLoadingMoreConversations(false);
    }
  };

  async function handleLoadOlder() {
    if (!activeId || !detail?.hasMore || detail.nextBeforeSeq == null || loadingHistory) return;
    setLoadingHistory(true);
    const conversationId = activeId;
    try {
      const page = await backend.loadHistory(
        conversationId,
        detail.nextBeforeSeq,
        HISTORY_PAGE_SIZE,
      );
      setDetail((prev) => {
        if (!prev || prev.meta.id !== conversationId) return prev;
        const existing = new Set(prev.messages.map((item) => item.id));
        const older = page.messages.filter((item) => !existing.has(item.id));
        return {
          ...prev,
          messages: [...older, ...prev.messages],
          hasMore: page.hasMore,
          nextBeforeSeq: page.nextBeforeSeq ?? undefined,
        };
      });
    } catch (error) {
      message.error(errorText(error));
    } finally {
      setLoadingHistory(false);
    }
  }

  const handleModelChange = async (model: string) => {
    if (!activeId) return;
    try {
      const meta = await backend.setModel(activeId, model);
      setModels((prev) => (prev.includes(meta.model) ? prev : [meta.model, ...prev]));
      setDetail((prev) => (prev ? { ...prev, meta } : prev));
    } catch (error) {
      message.error(errorText(error));
    }
  };

  const handleReasoningChange = async (reasoning: ReasoningLevel) => {
    if (!activeId) return;
    try {
      const settings = await backend.setReasoning(activeId, reasoning);
      setDetail((prev) => (prev ? { ...prev, settings } : prev));
    } catch (error) {
      message.error(errorText(error));
    }
  };

  const handleCompact = async () => {
    if (!activeId) return;
    try {
      await backend.compact(activeId);
      setSettingsOpen(false);
      message.success('已压缩上下文');
    } catch (error) {
      message.error(errorText(error));
    }
  };

  const handleClearQueue = async () => {
    const conversationId = activeIdRef.current;
    if (!conversationId) return;
    try {
      await backend.clearQueue(conversationId);
      message.success('已清空排队消息');
    } catch (error) {
      message.error(errorText(error));
    }
  };

  const handleRemoveQueueItem = async (itemId: string) => {
    if (!activeId) return;
    try {
      await backend.removeQueueItem(activeId, itemId);
    } catch (error) {
      message.error(errorText(error));
    }
  };

  const handleRemoveSteer = async (itemId: string) => {
    if (!activeId) return;
    try {
      const ok = await backend.removeSteer(activeId, itemId);
      if (!ok) message.info('该插话已生效或不存在');
    } catch (error) {
      message.error(errorText(error));
    }
  };

  const handleSelectView = (nextView: 'chat' | 'cron' | 'settings') => {
    const run = () =>
      runAfterDrawerCloses(sidebarOpen, setSidebarOpen, pendingSidebarActionRef, () => {
        if (nextView !== view) setView(nextView);
        setSidebarOpen(false);
        setSubagentsOpen(false);
        setProcessesOpen(false);
        if (nextView !== 'chat') {
          setSettingsOpen(false);
          setSelectedSubagentId(null);
          setSubagentDetail(null);
          setSubagentError(null);
          setSelectedProcessId(null);
        }
      });
    if (nextView === view) {
      run();
      return;
    }
    confirmDiscard(run);
  };

  const handleOpenSubagents = () => {
    setSubagentsOpen(true);
    void refreshSubagents();
  };

  const handleOpenProcesses = () => {
    setProcessesOpen(true);
    void refreshProcesses();
  };

  const handleOpenSettings = () => {
    // The live subscription already keeps detail, usage and settings current;
    // re-subscribing here would replace loaded history with the latest page.
    setSettingsOpen(true);
  };

  const handleSelectProcessFromStrip = (process: BackgroundProcessInfo) => {
    setSelectedProcessId(process.id);
    setProcessesOpen(true);
    void refreshProcesses();
  };

  const handleSelectSubagent = (subagent: SubagentInfo) => {
    confirmDiscard(() => {
      runAfterDrawerCloses(subagentsOpen, setSubagentsOpen, pendingSubagentsActionRef, () => {
        setView('chat');
        setSelectedSubagentId(subagent.subagentId);
        setSubagentDetail(null);
        setSubagentError(null);
        setSubagentLoading(true);
        setSubagentsOpen(false);
        setSidebarOpen(false);
      });
    });
  };

  const handleBackToParent = () => {
    setSelectedSubagentId(null);
    setSubagentDetail(null);
    setSubagentError(null);
    setSubagentsOpen(false);
  };

  const handleLoadOlderSubagent = async () => {
    if (
      !activeId ||
      !selectedSubagentId ||
      !subagentDetail?.hasMore ||
      subagentDetail.nextBeforeSeq == null ||
      subagentHistoryLoading
    ) {
      return;
    }
    setSubagentHistoryLoading(true);
    const conversationId = activeId;
    const subagentId = selectedSubagentId;
    const beforeSeq = subagentDetail.nextBeforeSeq;
    try {
      const page = await backend.getSubagent(
        conversationId,
        subagentId,
        beforeSeq,
        SUBAGENT_PAGE_SIZE,
      );
      setSubagentDetail((prev) => {
        if (!prev || prev.subagent.subagentId !== subagentId) return prev;
        const existing = new Set(prev.messages.map((item) => item.id));
        const older = page.messages.filter((item) => !existing.has(item.id));
        return {
          ...prev,
          subagent: page.subagent,
          messages: [...older, ...prev.messages],
          hasMore: page.hasMore,
          nextBeforeSeq: page.nextBeforeSeq,
        };
      });
    } catch (error) {
      message.error(errorText(error));
    } finally {
      setSubagentHistoryLoading(false);
    }
  };

  const viewingSubagent = view === 'chat' && selectedSubagentId !== null;
  const viewPaneKey =
    view === 'chat'
      ? viewingSubagent
        ? `subagent:${selectedSubagentId ?? 'pending'}`
        : 'chat'
      : view;
  const activeSubagent =
    (subagentDetail && subagentDetail.subagent.subagentId === selectedSubagentId
      ? subagentDetail.subagent
      : null) ??
    subagents.find((item) => item.subagentId === selectedSubagentId) ??
    null;
  const activeConversationMeta =
    conversations.find((item) => item.id === activeId) ?? null;
  const activeDetailError =
    activeId && detailError?.conversationId === activeId ? detailError.message : null;
  const connectionNotice =
    authState === 'ready'
      ? connectionStatus === 'reconnecting'
        ? 'reconnecting'
        : connectionStatus === 'connected' && connectionRecovered
          ? 'recovered'
          : null
      : null;
  const headerBackLabel =
    view === 'settings' ? '返回会话' : viewingSubagent ? '返回父会话' : null;
  const handleHeaderBack = () => {
    if (view === 'settings') handleSelectView('chat');
    else handleBackToParent();
  };
  const runningSubagentCount = subagents.filter(
    (item) => isSubagentActive(item.status) || Boolean(item.live),
  ).length;
  const subagentBadgeCount = runningSubagentCount > 0 ? runningSubagentCount : subagents.length;
  const runningProcessCount = processes.filter((item) => item.status === 'running').length;
  const sidebarProps = {
    conversations,
    activeId,
    view,
    onSelectView: handleSelectView,
    onSelect: selectConversation,
    onNew: () => void handleNewConversation(),
    onMenu: handleMenu,
    dark,
    onToggleDark,
    onLogout: handleLogout,
    onSearch: (query: string) => backend.search(query),
    onSelectSearchHit: handleSearchHit,
    draftConversationIds,
    hasMore: conversationsHasMore,
    loadingMore: loadingMoreConversations,
    onLoadMore: loadMoreConversations,
  };

  return (
    <Layout className="pish-app" hasSider>
      <a
        className="skip-link"
        href="#pish-composer-input"
        onClick={(event) => {
          if (focusComposerInput()) event.preventDefault();
        }}
      >
        跳到输入框
      </a>
      <Layout.Sider
        className="desktop-sidebar"
        width={304}
        theme={dark ? 'dark' : 'light'}
        style={{ background: 'var(--sidebar-bg)' }}
      >
        <ConversationSidebar {...sidebarProps} />
      </Layout.Sider>

      <Drawer
        placement="left"
        open={sidebarOpen}
        onClose={() => setSidebarOpen(false)}
        afterOpenChange={(open) => {
          if (!open) flushPendingDrawerAction(pendingSidebarActionRef);
        }}
        destroyOnHidden
        closable={false}
        size="min(86vw, 320px)"
        rootClassName="mobile-sidebar-drawer"
        aria-label="会话列表"
        styles={{
          body: { padding: 0, display: 'flex' },
          header: { display: 'none' },
        }}
      >
        <ConversationSidebar
          {...sidebarProps}
          onClose={() => setSidebarOpen(false)}
        />
      </Drawer>

      <Layout
        className="pish-main"
        onDragEnter={handleMainDragEnter}
        onDragOver={handleMainDragOver}
        onDragLeave={handleMainDragLeave}
        onDrop={handleMainDrop}
      >
        <Layout.Header className="chat-header">
          <Flex align="center" gap={8} style={{ width: '100%', minWidth: 0 }}>
            <Button
              className="menu-btn icon-btn"
              type="text"
              shape="circle"
              icon={<MenuOutlined />}
              aria-label="打开会话列表"
              onClick={() => setSidebarOpen(true)}
            />
            {headerBackLabel && (
              <>
                <Tooltip title={headerBackLabel}>
                  <Button
                    className="header-back-btn"
                    type="text"
                    shape="circle"
                    icon={<ArrowLeftOutlined />}
                    aria-label={headerBackLabel}
                    onClick={handleHeaderBack}
                  />
                </Tooltip>
                <span className="header-divider" aria-hidden="true" />
              </>
            )}
            <Flex vertical gap={0} flex={1} style={{ minWidth: 0 }}>
              {viewingSubagent ? (
                <>
                  <Typography.Title
                    level={1}
                    className="chat-title"
                    ellipsis
                    style={{ margin: 0 }}
                  >
                    {activeSubagent?.goal || '子代理'}
                  </Typography.Title>
                      <Typography.Text type="secondary" ellipsis style={{ fontSize: 12 }}>
                    {activeSubagent ? subagentStatusLabel(activeSubagent.status) : '加载中'}
                    {activeSubagent?.model ? ` · ${activeSubagent.model}` : ''}
                  </Typography.Text>
                </>
              ) : view === 'settings' ? (
                <>
                  <Typography.Title
                    level={1}
                    className="chat-title"
                    ellipsis
                    style={{ margin: 0 }}
                  >
                    设置
                  </Typography.Title>
                </>
              ) : view === 'cron' ? (
                <>
                  <Typography.Title
                    level={1}
                    className="chat-title"
                    ellipsis
                    style={{ margin: 0 }}
                  >
                    计划任务
                  </Typography.Title>
                </>
              ) : detail ? (
                <>
                  <Typography.Title
                    level={1}
                    className="chat-title"
                    ellipsis
                    style={{ margin: 0 }}
                  >
                    {detail.meta.title || '新会话'}
                  </Typography.Title>
                      <Typography.Text type="secondary" ellipsis style={{ fontSize: 12 }}>
                    {detail.meta.model}
                    {detail.paused ? ' · 队列已暂停' : detail.running ? ' · 运行中' : ''}
                  </Typography.Text>
                </>
              ) : activeId && activeDetailError ? (
                <>
                  <Typography.Title
                    level={1}
                    className="chat-title"
                    ellipsis
                    style={{ margin: 0 }}
                  >
                    {activeConversationMeta?.title || '新会话'}
                  </Typography.Title>
                      <Typography.Text type="danger" ellipsis style={{ fontSize: 12 }}>
                    加载失败
                  </Typography.Text>
                </>
              ) : activeId ? (
                <>
                  <Typography.Title
                    level={1}
                    className="chat-title"
                    ellipsis
                    style={{ margin: 0 }}
                  >
                    {activeConversationMeta?.title || '新会话'}
                  </Typography.Title>
                  <motion.span
                    className="chat-subtitle-pending"
                    animate={{ opacity: [0.55, 1, 0.55] }}
                    transition={{ duration: 1.6, ease: 'easeInOut', repeat: Infinity }}
                  >
                    正在加载会话…
                  </motion.span>
                </>
              ) : (
                <>
                  <Typography.Title
                    level={1}
                    className="chat-title"
                    ellipsis
                    style={{ margin: 0 }}
                  >
                    pish
                  </Typography.Title>
                </>
              )}
            </Flex>
            <Space className="chat-header-actions" size={6} align="center" style={{ flex: 'none' }}>
              {view === 'chat' && detail && !viewingSubagent && detail.running && (
                <Button
                  className="stop-btn"
                  danger
                  size="small"
                  icon={<StopOutlined />}
                  onClick={() => void handleStop()}
                >
                  停止
                </Button>
              )}
              {view === 'chat' && activeId && (
                <Tooltip
                  title={
                    runningSubagentCount > 0
                      ? `${runningSubagentCount} 个子代理运行中 · 共 ${subagents.length} 个`
                      : subagents.length > 0
                        ? `共 ${subagents.length} 个子代理`
                        : '查看子代理'
                  }
                >
                  <Badge
                    count={subagentBadgeCount}
                    size="small"
                    overflowCount={99}
                    offset={[-2, 4]}
                    color={runningSubagentCount > 0 ? '#2563eb' : '#8c8c8c'}
                  >
                    <Button
                      className="subagents-btn"
                      type="text"
                      shape="round"
                      icon={<ApartmentOutlined />}
                      aria-label="子代理"
                      onClick={handleOpenSubagents}
                    >
                      <span className="header-entry-label">子代理</span>
                    </Button>
                  </Badge>
                </Tooltip>
              )}
              {view === 'chat' && activeId && (
                <Tooltip
                  title={
                    runningProcessCount > 0
                      ? `${runningProcessCount} 个后台终端运行中 · 共 ${processes.length} 个`
                      : processes.length > 0
                        ? `共 ${processes.length} 个后台终端`
                        : '查看后台终端'
                  }
                >
                  <Badge
                    count={runningProcessCount}
                    size="small"
                    overflowCount={99}
                    offset={[-2, 4]}
                    color="#2563eb"
                  >
                    <Button
                      className="processes-btn"
                      type="text"
                      shape="round"
                      icon={<CodeOutlined />}
                      aria-label="后台终端"
                      onClick={handleOpenProcesses}
                    >
                      <span className="header-entry-label">终端</span>
                    </Button>
                  </Badge>
                </Tooltip>
              )}
              <Badge
                count={notificationOverlay.unreadCount}
                size="small"
                overflowCount={99}
                offset={[-2, 4]}
              >
                <Button
                  className="icon-btn"
                  type="text"
                  shape="circle"
                  icon={<BellOutlined />}
                  aria-label="通知"
                  onClick={() => {
                    setNotificationsOpen(true);
                    void refreshNotifications();
                  }}
                />
              </Badge>
              {view === 'chat' && detail && !viewingSubagent && (
                <Button
                  className="icon-btn"
                  type="text"
                  shape="circle"
                  icon={<SettingOutlined />}
                  aria-label="会话设置"
                  onClick={handleOpenSettings}
                />
              )}
            </Space>
          </Flex>
          <AnimatePresence initial={false} mode="wait">
            {connectionNotice && (
              <motion.div
                key={connectionNotice}
                className={`connection-pill${
                  connectionNotice === 'recovered' ? ' is-recovered' : ''
                }`}
                role="status"
                aria-live="polite"
                initial={{ opacity: 0, y: -8, scale: 0.96 }}
                animate={{ opacity: 1, y: 0, scale: 1 }}
                exit={{ opacity: 0, y: -6, scale: 0.97, transition: FADE_OUT_TRANSITION }}
                transition={PANE_TRANSITION}
              >
                {connectionNotice === 'reconnecting' ? (
                  <>
                    <motion.span
                      className="connection-pill-icon"
                      animate={{ rotate: 360 }}
                      transition={{ repeat: Infinity, duration: 1.1, ease: 'linear' }}
                      aria-hidden="true"
                    >
                      <SyncOutlined />
                    </motion.span>
                    <span>连接中断，正在重连…</span>
                  </>
                ) : (
                  <>
                    <CheckCircleFilled className="connection-pill-icon" aria-hidden="true" />
                    <span>已重新连接</span>
                  </>
                )}
              </motion.div>
            )}
          </AnimatePresence>
        </Layout.Header>

        <Layout.Content className="pish-content">
          <AnimatePresence initial={false}>
            <motion.div
              key={viewPaneKey}
              className={`pish-view-pane ${
                view === 'settings'
                  ? 'settings-body'
                  : view === 'cron'
                    ? 'cron-body'
                    : 'chat-body'
              }`}
              initial={{ opacity: 0 }}
              animate={{ opacity: 1 }}
              exit={{ opacity: 0, transition: FADE_OUT_TRANSITION }}
              transition={FADE_IN_TRANSITION}
            >
              <Suspense
                fallback={
                  <div className="center-state">
                    <UiLoadingState title="正在加载…" />
                  </div>
                }
              >
              {view === 'settings' ? (
                <SettingsPage
                  backend={backend}
                  section={settingsSection}
                  onSectionChange={setSettingsSection}
                />
              ) : view === 'cron' ? (
                <CronView
                  backend={backend}
                  openRunId={pendingCronRunId}
                  onOpenRunConsumed={() => setPendingCronRunId(null)}
                  onJobRemoved={() => void refreshNotifications()}
                  onRunUnavailable={() => void refreshNotifications()}
                  onOpenChat={() => handleSelectView('chat')}
                  onError={(msg) => message.error(msg)}
                />
              ) : viewingSubagent ? (
                <SubagentView
                  detail={subagentDetail}
                  loading={subagentLoading}
                  error={subagentError}
                  onBack={handleBackToParent}
                  onOpenList={handleOpenSubagents}
                  onLoadOlder={handleLoadOlderSubagent}
                  loadingOlder={subagentHistoryLoading}
                />
              ) : !detail ? (
                activeId && activeDetailError ? (
                  <MotionFlex
                    flex={1}
                    align="center"
                    justify="center"
                    className="empty-wrap"
                    initial={{ opacity: 0 }}
                    animate={{ opacity: 1 }}
                    transition={FADE_IN_TRANSITION}
                  >
                    <UiEmptyState
                      tone="danger"
                      icon={<CloseCircleOutlined />}
                      title="会话加载失败"
                      description={activeDetailError}
                      actions={
                        <>
                          <Button
                            type="primary"
                            icon={<ReloadOutlined />}
                            onClick={() => {
                              setDetailError(null);
                              setDetailRetryToken((value) => value + 1);
                            }}
                          >
                            重新加载
                          </Button>
                          <Button onClick={() => handleNewConversation()}>新建会话</Button>
                        </>
                      }
                    />
                  </MotionFlex>
                ) : activeId || !booted ? (
                  <UiChatSkeleton />
                ) : (
                  <MotionFlex
                    flex={1}
                    align="center"
                    justify="center"
                    className="empty-wrap"
                    initial={{ opacity: 0 }}
                    animate={{ opacity: 1 }}
                    transition={FADE_IN_TRANSITION}
                  >
                    <NoConversation onNew={() => void handleNewConversation()} />
                  </MotionFlex>
                )
              ) : detail.messages.length === 0 ? (
                <MotionFlex
                  flex={1}
                  align="center"
                  justify="center"
                  className="empty-wrap"
                  initial={{ opacity: 0 }}
                  animate={{ opacity: 1 }}
                  transition={FADE_IN_TRANSITION}
                >
                  <EmptyState onPrompt={(prompt) => void sendText(prompt, true)} />
                </MotionFlex>
              ) : (
                <MotionFlex
                  vertical
                  flex={1}
                  className="chat-inner"
                  initial={{ opacity: 0 }}
                  animate={{ opacity: 1 }}
                  transition={FADE_IN_TRANSITION}
                >
                  {pendingClarify && (
                    <Alert
                      className="clarify-jump-banner"
                      type="info"
                      showIcon
                      title="有待回答的问题"
                      description={pendingClarify.question}
                      action={
                        <Button
                          size="small"
                          type="primary"
                          onClick={() => scrollToClarify(pendingClarify.clarifyId)}
                        >
                          前往回答
                        </Button>
                      }
                    />
                  )}
                  <TodoPanel key={detail.meta.id} todos={detail.todos} running={detail.running} />
                  <ChatBubbles
                    messages={detail.messages}
                    bubbleRole={bubbleRole}
                    onClarifyAnswer={handleClarifyAnswer}
                    canMutate={canMutateMessages}
                    onRewind={handleRewindMessage}
                    onRetry={handleRetryMessage}
                    hasMore={detail.hasMore}
                    loadingHistory={loadingHistory}
                    onLoadOlder={onLoadOlder}
                  />
                </MotionFlex>
              )}
              </Suspense>
            </motion.div>
          </AnimatePresence>
        </Layout.Content>

        {view === 'chat' && detail && !viewingSubagent && (
          <Layout.Footer className="composer-area">
            <div className="composer-dock">
              <AnimatePresence initial={false}>
                {runningSubagentCount > 0 && (
                  <motion.div
                    key="subagent-strip"
                    className="composer-dock-item"
                    initial={{ opacity: 0, y: 10, scale: 0.98 }}
                    animate={{ opacity: 1, y: 0, scale: 1 }}
                    exit={{
                      opacity: 0,
                      y: 8,
                      scale: 0.98,
                      transition: FADE_OUT_TRANSITION,
                    }}
                    transition={PANE_TRANSITION}
                  >
                    <SubagentStrip
                      subagents={subagents}
                      onOpenAll={handleOpenSubagents}
                      onSelect={handleSelectSubagent}
                    />
                  </motion.div>
                )}
              </AnimatePresence>
              <AnimatePresence initial={false}>
                {runningProcessCount > 0 && (
                  <motion.div
                    key="process-strip"
                    className="composer-dock-item"
                    initial={{ opacity: 0, y: 10, scale: 0.98 }}
                    animate={{ opacity: 1, y: 0, scale: 1 }}
                    exit={{
                      opacity: 0,
                      y: 8,
                      scale: 0.98,
                      transition: FADE_OUT_TRANSITION,
                    }}
                    transition={PANE_TRANSITION}
                  >
                    <ProcessStrip
                      processes={processes}
                      onOpenAll={handleOpenProcesses}
                      onSelect={handleSelectProcessFromStrip}
                    />
                  </motion.div>
                )}
              </AnimatePresence>
              <AnimatePresence initial={false}>
                {detail.paused && (
                  <motion.div
                    key="paused-banner"
                    className="composer-dock-item"
                    initial={{ opacity: 0, y: 10, scale: 0.98 }}
                    animate={{ opacity: 1, y: 0, scale: 1 }}
                    exit={{
                      opacity: 0,
                      y: 8,
                      scale: 0.98,
                      transition: FADE_OUT_TRANSITION,
                    }}
                    transition={PANE_TRANSITION}
                  >
                    <Alert
                      className="paused-banner"
                      type="warning"
                      showIcon
                      title="上一回合被中断"
                      description="上一回合因程序重启或中断没有正常结束，结果可能不完整。可直接重试上一轮（若有排队消息或待生效插话，请先在“排队中”卡片点“清空”并逐条取消“待生效插话”），或丢弃未知回合后继续。"
                      action={
                        <Space size={6} wrap>
                          <Button
                            size="small"
                            type="primary"
                            loading={retryingPaused}
                            disabled={discarding}
                            onClick={() => void handleRecoveryRetry()}
                          >
                            重试上一轮
                          </Button>
                          <Button
                            size="small"
                            danger
                            loading={discarding}
                            disabled={retryingPaused}
                            onClick={() => void handleDiscard()}
                          >
                            丢弃未知回合
                          </Button>
                        </Space>
                      }
                    />
                  </motion.div>
                )}
              </AnimatePresence>
              <AnimatePresence initial={false}>
                {(detail.steers ?? []).length > 0 && (
                  <motion.div
                    key="steer-strip"
                    className="composer-dock-item"
                    initial={{ opacity: 0, y: 10, scale: 0.98 }}
                    animate={{ opacity: 1, y: 0, scale: 1 }}
                    exit={{
                      opacity: 0,
                      y: 8,
                      scale: 0.98,
                      transition: FADE_OUT_TRANSITION,
                    }}
                    transition={PANE_TRANSITION}
                  >
                    <Card
                      size="small"
                      className="queue-strip steer-strip"
                      title={
                        <Space size={6}>
                          <SendOutlined />
                          <span>待生效插话（{(detail.steers ?? []).length}）</span>
                        </Space>
                      }
                      styles={{ body: { padding: '6px 12px' } }}
                    >
                      <Flex vertical gap={4} className="queue-list">
                        {(detail.steers ?? []).map((item, index) => (
                          <Flex align="center" gap={8} className="queue-item" key={item.id}>
                            <Avatar
                              size={20}
                              shape="square"
                              style={{ fontSize: 12, flex: 'none' }}
                            >
                              {index + 1}
                            </Avatar>
                            {item.kind !== 'user' ? (
                              <Tag color="blue" style={{ margin: 0, flex: 'none' }}>
                                后台通知
                              </Tag>
                            ) : null}
                            <Typography.Text
                              ellipsis
                              className="queue-text"
                              title={item.text}
                              style={{ flex: 1, minWidth: 0, fontSize: 12.5 }}
                            >
                              {item.text}
                            </Typography.Text>
                            <Button
                              type="text"
                              size="small"
                              icon={<CloseOutlined />}
                              aria-label="取消插话"
                              onClick={() => void handleRemoveSteer(item.id)}
                            />
                          </Flex>
                        ))}
                      </Flex>
                    </Card>
                  </motion.div>
                )}
              </AnimatePresence>
              <AnimatePresence initial={false}>
                {detail.queue.length > 0 && (
                  <motion.div
                    key="queue-strip"
                    className="composer-dock-item"
                    initial={{ opacity: 0, y: 10, scale: 0.98 }}
                    animate={{ opacity: 1, y: 0, scale: 1 }}
                    exit={{
                      opacity: 0,
                      y: 8,
                      scale: 0.98,
                      transition: FADE_OUT_TRANSITION,
                    }}
                    transition={PANE_TRANSITION}
                  >
                    <Card
                      size="small"
                      className="queue-strip"
                      title={
                        <Space size={6}>
                          <ClockCircleOutlined />
                          <span>排队中（{detail.queue.length}）</span>
                        </Space>
                      }
                      extra={
                        <Popconfirm
                          title="清空排队消息？"
                          description="队列中的消息会被全部移除。"
                          okText="清空"
                          cancelText="取消"
                          okButtonProps={{ danger: true }}
                          onConfirm={() => void handleClearQueue()}
                        >
                          <Button type="link" size="small">
                            清空
                          </Button>
                        </Popconfirm>
                      }
                      styles={{ body: { padding: '6px 12px' } }}
                    >
                      <Flex vertical gap={4} className="queue-list">
                        {detail.queue.map((item, index) => (
                          <Flex align="center" gap={8} className="queue-item" key={item.id}>
                            <Avatar
                              size={20}
                              shape="square"
                              style={{ fontSize: 12, flex: 'none' }}
                            >
                              {index + 1}
                            </Avatar>
                            <Typography.Text
                              ellipsis
                              className="queue-text"
                              title={item.text}
                              style={{ flex: 1, minWidth: 0, fontSize: 12.5 }}
                            >
                              {item.text}
                            </Typography.Text>
                            <Button
                              type="text"
                              size="small"
                              icon={<CloseOutlined />}
                              aria-label="取消排队"
                              onClick={() => void handleRemoveQueueItem(item.id)}
                            />
                          </Flex>
                        ))}
                      </Flex>
                    </Card>
                  </motion.div>
                )}
              </AnimatePresence>
              <AnimatePresence initial={false}>
                {(activeStagedAttachments.length > 0 || activeUploadTasks.length > 0) && (
                  <motion.div
                    key="composer-attachments"
                    className="composer-dock-item"
                    initial={{ opacity: 0, y: 10, scale: 0.98 }}
                    animate={{ opacity: 1, y: 0, scale: 1 }}
                    exit={{
                      opacity: 0,
                      y: 8,
                      scale: 0.98,
                      transition: FADE_OUT_TRANSITION,
                    }}
                    transition={PANE_TRANSITION}
                  >
                    <Flex wrap="wrap" gap={6} className="composer-attachments">
                      {activeStagedAttachments.map((attachment) => (
                        <Tag
                          key={attachment.id}
                          closable
                          icon={attachment.kind === 'image' ? undefined : <FileOutlined />}
                          onClose={() => {
                            if (!activeId) return;
                            replaceStagedAttachments(
                              activeId,
                              activeStagedAttachments.filter(
                                (item) => item.id !== attachment.id,
                              ),
                            );
                          }}
                          style={{
                            display: 'inline-flex',
                            alignItems: 'center',
                            gap: 6,
                            margin: 0,
                            maxWidth: 260,
                            paddingBlock: 4,
                          }}
                        >
                          {attachment.kind === 'image' ? (
                            <Image
                              src={attachment.url}
                              alt={attachment.name}
                              width={22}
                              height={22}
                              preview={false}
                              style={{ objectFit: 'cover', borderRadius: 4 }}
                            />
                          ) : null}
                          <Typography.Text ellipsis style={{ maxWidth: 170, fontSize: 12 }}>
                            {attachment.name}
                          </Typography.Text>
                        </Tag>
                      ))}
                      {activeUploadTasks.map((task) => (
                        <Tag
                          key={task.id}
                          closable
                          color={task.status === 'error' ? 'error' : undefined}
                          icon={
                            task.status === 'uploading' ? (
                              <Spin size="small" />
                            ) : (
                              <CloseCircleOutlined />
                            )
                          }
                          onClose={() => cancelUploadTask(task)}
                          title={task.error ?? task.name}
                          style={{
                            display: 'inline-flex',
                            alignItems: 'center',
                            gap: 6,
                            margin: 0,
                            maxWidth: 320,
                            paddingBlock: 4,
                          }}
                        >
                          <Typography.Text
                            ellipsis
                            style={{ maxWidth: 170, fontSize: 12 }}
                          >
                            {task.name}
                          </Typography.Text>
                          {task.status === 'uploading' ? (
                            <Typography.Text
                              type="secondary"
                              style={{ fontSize: 12 }}
                            >
                              {task.progress}%
                            </Typography.Text>
                          ) : (
                            <>
                              <Typography.Text type="danger" style={{ fontSize: 12 }}>
                                失败
                              </Typography.Text>
                              <Button
                                type="link"
                                size="small"
                                style={{ padding: 0, height: 'auto', fontSize: 12 }}
                                onClick={() => retryUploadTask(task)}
                              >
                                重试
                              </Button>
                            </>
                          )}
                        </Tag>
                      ))}
                    </Flex>
                  </motion.div>
                )}
              </AnimatePresence>
            </div>
            <div className="composer-inner">
              <ComposerInput
                key={activeId ?? 'composer'}
                conversationId={activeId ?? ''}
                pendingClarify={Boolean(detail.pendingClarify)}
                running={detail.running}
                touchInput={touchInput}
                hasStagedAttachments={activeStagedAttachments.length > 0}
                uploading={activeUploading}
                steerDefault={steerDefault}
                prefill={
                  composerPrefill && composerPrefill.conversationId === activeId
                    ? { text: composerPrefill.text, seq: composerPrefill.seq }
                    : null
                }
                onPrefillConsumed={clearComposerPrefill}
                onSteerDefaultChange={setSteerDefault}
                onSend={sendText}
                onFiles={handleFiles}
              />
              <Flex align="center" gap={10} wrap className="composer-meta">
                <Typography.Text type="secondary" className="composer-hint">
                  {detail.pendingClarify
                    ? '请先在上方卡片中回答或跳过'
                    : activeUploading > 0
                      ? '附件上传中…'
                      : detail.paused
                        ? '上一回合被中断 · 请在横幅中重试上一轮或丢弃未知回合'
                        : detail.running
                          ? steerDefault
                            ? '回合运行中 · Enter 插话 · Ctrl/Cmd+Enter 排队'
                            : '回合运行中 · Enter 排队 · Ctrl/Cmd+Enter 插话'
                          : touchInput
                            ? '点回形针添加图片/文件，支持粘贴'
                            : 'Enter 发送 · Shift+Enter 换行 · Ctrl+/ 聚焦输入框 · 支持拖拽/粘贴图片和文件'}
                </Typography.Text>
                <ContextUsageMeter usage={detail.contextUsage} onClick={handleOpenSettings} />
              </Flex>
            </div>
          </Layout.Footer>
        )}

        <SettingsDrawer
          open={settingsOpen}
          onClose={() => setSettingsOpen(false)}
          detail={detail}
          models={models}
          modelsLoading={modelsLoading}
          modelsError={modelsError}
          onRefreshModels={refreshModels}
          onModelChange={handleModelChange}
          onReasoningChange={handleReasoningChange}
          onCompact={handleCompact}
          onDelete={() => {
            if (detail) {
              setSettingsOpen(false);
              confirmDelete(detail.meta);
            }
          }}
        />
        <AnimatePresence>
          {draggingFiles && canAcceptFiles && (
            <ChatDropOverlay key="chat-drop-overlay" />
          )}
        </AnimatePresence>
      </Layout>

      <NotificationsDrawer
        open={notificationsOpen}
        onClose={() => setNotificationsOpen(false)}
        afterOpenChange={(open) => {
          if (!open) flushPendingDrawerAction(pendingNotificationsActionRef);
        }}
        notifications={notificationOverlay.notifications}
        unreadCount={notificationOverlay.unreadCount}
        hasMore={notificationsHasMore}
        loadingMore={loadingMoreNotifications}
        onRefresh={refreshNotifications}
        onLoadMore={loadMoreNotifications}
        onMarkRead={handleMarkRead}
        onMarkAll={handleMarkAllRead}
        onOpenNotification={handleNotificationOpen}
      />

      <SubagentsDrawer
        open={subagentsOpen}
        onClose={() => setSubagentsOpen(false)}
        afterOpenChange={(open) => {
          if (!open) flushPendingDrawerAction(pendingSubagentsActionRef);
        }}
        subagents={subagents}
        runningCount={runningSubagentCount}
        loading={subagentsLoading}
        activeSubagentId={selectedSubagentId}
        onSelect={handleSelectSubagent}
        onRefresh={refreshSubagents}
      />

      <ProcessesDrawer
        open={processesOpen}
        onClose={() => setProcessesOpen(false)}
        conversationId={activeId}
        processes={processes}
        runningCount={runningProcessCount}
        loading={processesLoading}
        selectedId={selectedProcessId}
        onSelect={setSelectedProcessId}
        onRefresh={refreshProcesses}
        onError={(msg) => message.error(msg)}
        backend={backend}
      />

      <Modal
        open={renameTarget !== null}
        title="重命名会话"
        okText="保存"
        cancelText="取消"
        centered
        destroyOnHidden
        onOk={() => void submitRename()}
        onCancel={() => setRenameTarget(null)}
      >
        <Input
          value={renameValue}
          aria-label="会话标题"
          onChange={(event) => setRenameValue(event.target.value)}
          maxLength={60}
          placeholder="输入会话标题"
          onPressEnter={() => void submitRename()}
          autoFocus
        />
      </Modal>
    </Layout>
  );
}
