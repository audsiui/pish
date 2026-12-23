import {
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type UIEvent,
} from 'react';
import { Button, Flex, Typography } from 'antd';
import { Bubble } from '@ant-design/x';
import type { BubbleItemType, BubbleListProps } from '@ant-design/x';
import { ArrowDownOutlined, HistoryOutlined, ReloadOutlined, UndoOutlined } from '@ant-design/icons';
import { AssistantTurn } from './AssistantTurn';
import { AttachmentGrid } from './AttachmentGrid';
import { SystemNoticeCard } from './SystemNoticeCard';
import { REVEAL_MESSAGE_EVENT } from './constants';
import { UI_TEXT } from './messages';
import type { ChatMessage } from './types';

interface ChatBubblesProps {
  conversationId: string;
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

/** Number of rendered bubbles rendered at once; older loaded bubbles stay behind a button. */
const WINDOW_STEP = 60;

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

export const ChatBubbles = memo(function ChatBubbles({
  conversationId,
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
  const scrollingToBottomRef = useRef(false);
  const scrollResetTimerRef = useRef<number | null>(null);
  const atBottomRef = useRef(true);
  const lastSignatureRef = useRef<string | null>(null);
  const previousWindowRef = useRef<{
    conversationId: string;
    length: number;
    firstId: string | null;
  }>({ conversationId, length: messages.length, firstId: messages[0]?.id ?? null });
  const [windowLimit, setWindowLimit] = useState(WINDOW_STEP);
  const [atBottom, setAtBottom] = useState(true);
  const [hasNew, setHasNew] = useState(false);
  const contentSignature = useMemo(() => lastMessageSignature(messages), [messages]);
  const pendingClarifyIndex = messages.findIndex(
    (message) =>
      message.role === 'assistant' &&
      message.parts.some((part) => part.kind === 'clarify' && part.state === 'pending'),
  );
  const effectiveWindowLimit =
    pendingClarifyIndex >= 0
      ? Math.max(windowLimit, messages.length - pendingClarifyIndex + WINDOW_STEP)
      : windowLimit;
  const hiddenCount = Math.max(0, messages.length - effectiveWindowLimit);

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
      if (scrollResetTimerRef.current !== null) {
        window.clearTimeout(scrollResetTimerRef.current);
      }
    },
    [],
  );

  const captureScrollAnchor = useCallback(() => {
    const box = shellRef.current?.querySelector<HTMLElement>(
      '.ant-bubble-list-scroll-box',
    );
    if (!box) return;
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
  }, [messages.length]);

  const handleLoadOlderClick = useCallback(() => {
    captureScrollAnchor();
    onLoadOlder();
  }, [captureScrollAnchor, onLoadOlder]);

  const showEarlier = useCallback(() => {
    captureScrollAnchor();
    setWindowLimit(Math.min(messages.length, effectiveWindowLimit + WINDOW_STEP));
  }, [captureScrollAnchor, effectiveWindowLimit, messages.length]);

  useEffect(() => {
    const handleReveal = (event: Event) => {
      const detail = (event as CustomEvent<unknown>).detail;
      if (typeof detail !== 'string' || !detail) return;
      const index = messages.findIndex((message) => message.id === detail);
      if (index < 0) return;
      setWindowLimit((limit) =>
        index >= messages.length - limit
          ? Math.max(limit, messages.length - index + WINDOW_STEP)
          : limit,
      );
    };
    window.addEventListener(REVEAL_MESSAGE_EVENT, handleReveal);
    return () => window.removeEventListener(REVEAL_MESSAGE_EVENT, handleReveal);
  }, [messages]);

  useLayoutEffect(() => {
    let expanded = false;
    const previous = previousWindowRef.current;
    const firstId = messages[0]?.id ?? null;
    if (previous.conversationId !== conversationId) {
      previousWindowRef.current = { conversationId, length: messages.length, firstId };
      setWindowLimit(WINDOW_STEP);
      olderScrollAnchorRef.current = null;
      atBottomRef.current = true;
      setAtBottom(true);
      setHasNew(false);
      return;
    }
    if (messages.length > previous.length && previous.firstId) {
      const oldFirstIndex = messages.findIndex((message) => message.id === previous.firstId);
      if (oldFirstIndex > 0 && messages.length > effectiveWindowLimit) {
        // "加载更早消息" prepended a page: reveal it and preserve the
        // viewport anchor on the next layout pass after the window grows.
        expanded = true;
        setWindowLimit((limit) => Math.min(messages.length, limit + oldFirstIndex));
      }
    }
    previousWindowRef.current = { conversationId, length: messages.length, firstId };
    if (expanded) return;

    const anchor = olderScrollAnchorRef.current;
    if (!anchor) return;
    const box = shellRef.current?.querySelector<HTMLElement>(
      '.ant-bubble-list-scroll-box',
    );
    const element = box?.querySelector<HTMLElement>(
      `[data-message-id="${CSS.escape(anchor.messageId)}"]`,
    );
    if (!box || !element) return;
    const delta = element.getBoundingClientRect().top - anchor.top;
    box.scrollTop = Math.max(0, box.scrollTop + delta);
    olderScrollAnchorRef.current = null;
  }, [messages, effectiveWindowLimit, conversationId]);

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
    atBottomRef.current = true;
    setAtBottom(true);
    setHasNew(false);
    const reduceMotion =
      window.matchMedia?.('(prefers-reduced-motion: reduce)').matches ?? false;
    const from = box.scrollTop;
    if (Math.abs(from) <= 0.5 || reduceMotion) {
      box.scrollTop = 0;
      return;
    }
    scrollingToBottomRef.current = true;
    if (typeof box.scrollTo === 'function') {
      box.scrollTo({ top: 0, behavior: 'smooth' });
    } else {
      box.scrollTop = 0;
      scrollingToBottomRef.current = false;
    }
    if (scrollResetTimerRef.current !== null) {
      window.clearTimeout(scrollResetTimerRef.current);
    }
    scrollResetTimerRef.current = window.setTimeout(() => {
      scrollResetTimerRef.current = null;
      if (!scrollingToBottomRef.current) return;
      scrollingToBottomRef.current = false;
      atBottomRef.current = true;
      setAtBottom(true);
      setHasNew(false);
      box.scrollTop = 0;
    }, 600);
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

  const visibleMessages = hiddenCount > 0 ? messages.slice(hiddenCount) : messages;

  const items = useMemo<BubbleItemType[]>(() => {
    const messageItems = visibleMessages.map((item) => {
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
                      title="撤回并重新发送这条消息"
                      onClick={onRetry}
                    >
                      {UI_TEXT.retry}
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
    const leading: BubbleItemType[] = [];
    if (hasMore) {
      leading.push({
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
      });
    }
    if (hiddenCount > 0) {
      leading.push({
        key: '__show_earlier__',
        role: 'history',
        content: (
          <div className="chat-history-more-row">
            <Button
              size="small"
              shape="round"
              className="history-more-btn chat-history-more-btn"
              onClick={showEarlier}
            >
              显示更早的 {Math.min(hiddenCount, WINDOW_STEP)} 条消息
            </Button>
          </div>
        ),
      });
    }
    return [...leading, ...messageItems];
  }, [
    visibleMessages,
    hiddenCount,
    onClarifyAnswer,
    canMutate,
    onRewind,
    onRetry,
    userOffsetById,
    retryAssistantId,
    hasMore,
    loadingHistory,
    handleLoadOlderClick,
    showEarlier,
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
      {!atBottom && (
        <button
          type="button"
          className={`chat-jump-bottom${hasNew ? ' has-new' : ''}`}
          onClick={scrollToBottom}
          aria-label={hasNew ? '有新内容，回到底部' : '回到底部'}
        >
          <ArrowDownOutlined />
          <span>{hasNew ? '有新内容' : '回到底部'}</span>
          {hasNew && <span className="chat-jump-dot" aria-hidden="true" />}
        </button>
      )}
    </div>
  );
});
