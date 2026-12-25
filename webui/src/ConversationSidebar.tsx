import { useEffect, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import {
  Alert,
  Avatar,
  Badge,
  Button,
  Dropdown,
  Flex,
  Input,
  Spin,
  Tag,
  Typography,
} from 'antd';
import {
  ClockCircleOutlined,
  CloseCircleOutlined,
  CloseOutlined,
  DeleteOutlined,
  DesktopOutlined,
  EditOutlined,
  EllipsisOutlined,
  LogoutOutlined,
  MessageOutlined,
  MoonOutlined,
  PlusOutlined,
  ReloadOutlined,
  SearchOutlined,
  SettingOutlined,
  SunOutlined,
} from '@ant-design/icons';
import { BrandMark } from './BrandMark';
import { UiCardsSkeleton, UiEmptyState } from './UiPrimitives';
import { formatRelativeTime } from './format';
import { describeError } from './utils/errors';
import { TERMS, UI_TEXT, roleLabel } from './messages';
import type { ThemeMode } from './theme';
import type { ConversationMeta, SearchHit } from './types';

interface ConversationSidebarProps {
  conversations: ConversationMeta[];
  activeId: string | null;
  view: 'chat' | 'cron' | 'settings';
  onSelectView: (view: 'chat' | 'cron' | 'settings') => void;
  onSelect: (id: string) => void;
  onNew: () => void;
  onMenu: (action: 'rename' | 'delete', conversation: ConversationMeta) => void;
  themeMode: ThemeMode;
  onThemeModeChange: (mode: ThemeMode) => void;
  onClose?: () => void;
  onLogout: () => void;
  onSearch: (query: string) => Promise<SearchHit[]>;
  onSelectSearchHit: (hit: SearchHit) => void;
  draftConversationIds: ReadonlySet<string>;
  loading?: boolean;
  error?: string | null;
  onRetry?: () => void;
  hasMore: boolean;
  loadingMore: boolean;
  onLoadMore: () => Promise<void> | void;
}

export function ConversationSidebar({
  conversations,
  activeId,
  view,
  onSelectView,
  onSelect,
  onNew,
  onMenu,
  themeMode,
  onThemeModeChange,
  onClose,
  onLogout,
  onSearch,
  onSelectSearchHit,
  draftConversationIds,
  loading = false,
  error = null,
  onRetry,
  hasMore,
  loadingMore,
  onLoadMore,
}: ConversationSidebarProps) {
  const [query, setQuery] = useState('');
  const [hits, setHits] = useState<SearchHit[]>([]);
  const [searching, setSearching] = useState(false);
  const [searchError, setSearchError] = useState<string | null>(null);
  const [focusedId, setFocusedId] = useState<string | null>(null);
  const [menuOpenId, setMenuOpenId] = useState<string | null>(null);
  const itemRefs = useRef(new Map<string, HTMLButtonElement>());
  const onSearchRef = useRef(onSearch);
  const searchSeqRef = useRef(0);

  useEffect(() => {
    onSearchRef.current = onSearch;
  }, [onSearch]);

  const runSearch = async (q: string) => {
    const seq = ++searchSeqRef.current;
    setSearching(true);
    setSearchError(null);
    try {
      const results = await onSearchRef.current(q);
      if (seq !== searchSeqRef.current) return;
      setHits(results);
    } catch (err) {
      if (seq !== searchSeqRef.current) return;
      setHits([]);
      setSearchError(describeError(err, '搜索失败'));
    } finally {
      if (seq === searchSeqRef.current) setSearching(false);
    }
  };

  useEffect(() => {
    searchSeqRef.current += 1;
    const q = query.trim();
    if (!q) return;
    const timer = window.setTimeout(() => {
      void runSearch(q);
    }, 220);
    return () => {
      window.clearTimeout(timer);
      searchSeqRef.current += 1;
    };
    // runSearch reads the latest onSearch through a ref; only query drives the debounce.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [query]);

  useEffect(
    () => () => {
      searchSeqRef.current += 1;
    },
    [],
  );

  const focusSibling = (currentId: string, key: string) => {
    const index = conversations.findIndex((conversation) => conversation.id === currentId);
    if (index < 0) return;
    let nextIndex = index;
    if (key === 'ArrowDown') nextIndex = Math.min(conversations.length - 1, index + 1);
    else if (key === 'ArrowUp') nextIndex = Math.max(0, index - 1);
    else if (key === 'Home') nextIndex = 0;
    else if (key === 'End') nextIndex = conversations.length - 1;
    const target = conversations[nextIndex];
    if (!target) return;
    itemRefs.current.get(target.id)?.focus();
  };

  const clearSearch = () => {
    searchSeqRef.current += 1;
    setQuery('');
    setHits([]);
    setSearchError(null);
    setSearching(false);
  };

  const themeMeta: Record<ThemeMode, { label: string; next: ThemeMode; icon: ReactNode }> = {
    light: {
      label: '主题：浅色（点击切换）',
      next: 'dark',
      icon: <SunOutlined aria-hidden="true" />,
    },
    dark: {
      label: '主题：深色（点击切换）',
      next: 'system',
      icon: <MoonOutlined aria-hidden="true" />,
    },
    system: {
      label: '主题：跟随系统（点击切换）',
      next: 'light',
      icon: <DesktopOutlined aria-hidden="true" />,
    },
  };
  const currentTheme = themeMeta[themeMode] ?? themeMeta.system;

  const hasActiveInList =
    view === 'chat' && conversations.some((conversation) => conversation.id === activeId);
  // If the remembered row disappears (deleted/filtered), fall back to the
  // active row so the list never ends up with zero keyboard tab stops.
  const activeFocusedId =
    focusedId !== null && conversations.some((conversation) => conversation.id === focusedId)
      ? focusedId
      : null;

  return (
    <Flex vertical className="sidebar-inner" style={{ width: '100%', height: '100%', minHeight: 0 }}>
      <Flex
        align="center"
        justify="space-between"
        gap={8}
        className="sidebar-brand"
        style={{ padding: '12px 12px 8px 14px' }}
      >
        <Flex align="center" gap={10} style={{ minWidth: 0 }}>
          <BrandMark size={34} decorative />
          <Typography.Text strong style={{ fontSize: 18, lineHeight: 1.2 }}>
            pish
          </Typography.Text>
        </Flex>
        {onClose && (
          <Button
            type="text"
            shape="circle"
            className="icon-btn"
            icon={<CloseOutlined aria-hidden="true" />}
            aria-label="关闭会话列表"
            onClick={onClose}
          />
        )}
      </Flex>

      <div className="sidebar-nav" role="group" aria-label="空间切换">
        <button
          type="button"
          className={`sidebar-nav-item${view === 'chat' ? ' is-active' : ''}`}
          aria-current={view === 'chat' ? 'page' : undefined}
          onClick={() => {
            onSelectView('chat');
            onClose?.();
          }}
        >
          <MessageOutlined aria-hidden="true" />
          <span>会话</span>
        </button>
        <button
          type="button"
          className={`sidebar-nav-item${view === 'cron' ? ' is-active' : ''}`}
          aria-current={view === 'cron' ? 'page' : undefined}
          onClick={() => {
            onSelectView('cron');
            onClose?.();
          }}
        >
          <ClockCircleOutlined aria-hidden="true" />
          <span>{TERMS.cron}</span>
        </button>
        <button
          type="button"
          className={`sidebar-nav-item${view === 'settings' ? ' is-active' : ''}`}
          aria-current={view === 'settings' ? 'page' : undefined}
          onClick={() => {
            onSelectView('settings');
            onClose?.();
          }}
        >
          <SettingOutlined aria-hidden="true" />
          <span>设置</span>
        </button>
      </div>

      <div style={{ padding: '0 12px 8px' }}>
        <Input
          allowClear
          prefix={<SearchOutlined aria-hidden="true" />}
          suffix={searching ? <Spin size="small" aria-label="搜索中" /> : undefined}
          placeholder="搜索会话与消息…"
          value={query}
          onChange={(event) => {
            const value = event.target.value;
            setQuery(value);
            setSearchError(null);
            if (!value.trim()) {
              searchSeqRef.current += 1;
              setHits([]);
              setSearching(false);
            }
          }}
          onKeyDown={(event) => {
            if (event.key === 'Escape' && query) {
              event.preventDefault();
              event.stopPropagation();
              clearSearch();
            }
          }}
          aria-label="搜索会话与消息"
        />
      </div>

      <div className="conv-create-wrap">
        <button type="button" className="conv-create-btn" onClick={onNew}>
          <PlusOutlined aria-hidden="true" />
          <span>新建会话</span>
        </button>
      </div>

      <Flex
        vertical
        flex={1}
        className="sidebar-conversations"
        style={{ minHeight: 0, overflow: 'hidden' }}
      >
        {query.trim() ? (
          <Flex
            vertical
            gap={6}
            className={`search-results${searching && hits.length > 0 ? ' is-refreshing' : ''}`}
            style={{ padding: '0 10px 10px', overflowY: 'auto' }}
          >
            {searching && hits.length === 0 && (
              <Flex align="center" gap={8} style={{ padding: '8px 4px' }}>
                <Spin size="small" />
                <Typography.Text type="secondary">搜索中…</Typography.Text>
              </Flex>
            )}
            {!searching && searchError && (
              <UiEmptyState
                compact
                tone="danger"
                icon={<CloseCircleOutlined />}
                title="搜索失败"
                description={searchError}
                actions={
                  <Button
                    size="small"
                    icon={<ReloadOutlined />}
                    onClick={() => void runSearch(query.trim())}
                  >
                    {UI_TEXT.retry}
                  </Button>
                }
              />
            )}
            {!searching && !searchError && hits.length === 0 && (
              <UiEmptyState
                compact
                icon={<SearchOutlined />}
                title="没有匹配结果"
                description="试试更短的关键词，或搜索消息内容中的关键句。"
                actions={
                  <Button
                    size="small"
                    onClick={clearSearch}
                  >
                    清空搜索
                  </Button>
                }
              />
            )}
            {!searchError && hits.length > 0 && (
              <ul className="search-results-list" aria-label="搜索结果">
                {hits.map((hit) => (
                  <li key={`${hit.sessionId}-${hit.messageId}`}>
                    <button
                      type="button"
                      className="search-hit-btn"
                      onClick={() => {
                        onSelectSearchHit(hit);
                      }}
                    >
                      <span className="search-hit-head">
                        <span className="search-hit-title">{hit.conversationTitle || '新会话'}</span>
                        <Tag variant="filled" style={{ margin: 0 }}>
                          {roleLabel(hit.role)}
                        </Tag>
                      </span>
                      <span className="search-hit-snippet">{hit.snippet}</span>
                    </button>
                  </li>
                ))}
              </ul>
            )}
          </Flex>
        ) : (
          <Flex vertical flex={1} style={{ minHeight: 0, overflow: 'hidden' }}>
            {loading && conversations.length === 0 ? (
              <div className="conv-list-wrap" style={{ padding: '2px 10px' }}>
                <UiCardsSkeleton cards={4} rows={2} />
              </div>
            ) : error && conversations.length === 0 ? (
              <Flex align="center" justify="center" flex={1} style={{ padding: '12px 10px' }}>
                <UiEmptyState
                  compact
                  tone="danger"
                  icon={<CloseCircleOutlined />}
                  title="加载会话列表失败"
                  description={error}
                  actions={
                    <Button
                      size="small"
                      icon={<ReloadOutlined />}
                      loading={loading}
                      onClick={onRetry}
                    >
                      {UI_TEXT.retry}
                    </Button>
                  }
                />
              </Flex>
            ) : (
            <div className="conv-list-wrap">
              {error && conversations.length > 0 && (
                <Alert
                  type="error"
                  showIcon
                  title="刷新会话列表失败"
                  description={error}
                  style={{ marginBottom: 8 }}
                  action={
                    <Button size="small" loading={loading} onClick={onRetry}>
                      {UI_TEXT.retry}
                    </Button>
                  }
                />
              )}
              {conversations.length > 0 && (
                // oxlint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- roving-focus container resets the tab stop when focus leaves it
                <ul
                  className="conv-list"
                  aria-label="会话列表"
                  onBlur={(event) => {
                    if (!event.currentTarget.contains(event.relatedTarget as Node | null)) {
                      setFocusedId(null);
                    }
                  }}
                >
                  {conversations.map((conversation, index) => {
                    const hasDraft = draftConversationIds.has(conversation.id);
                    const isActive = view === 'chat' && conversation.id === activeId;
                    const isTabStop = activeFocusedId
                      ? activeFocusedId === conversation.id
                      : isActive || (!hasActiveInList && index === 0);
                    const title = conversation.title || '新会话';
                    return (
                      <li
                        key={conversation.id}
                        className={`conv-row${isActive ? ' is-active' : ''}`}
                      >
                        <button
                          ref={(node) => {
                            if (node) itemRefs.current.set(conversation.id, node);
                            else itemRefs.current.delete(conversation.id);
                          }}
                          type="button"
                          className="conv-row-main"
                          tabIndex={isTabStop ? 0 : -1}
                          aria-current={isActive ? 'true' : undefined}
                          aria-label={`${title}${conversation.running ? '，运行中' : ''}，${formatRelativeTime(conversation.updatedAt)}${hasDraft ? '，有草稿' : ''}`}
                          onFocus={() => setFocusedId(conversation.id)}
                          onKeyDown={(event) => {
                            if (
                              event.key === 'ArrowDown' ||
                              event.key === 'ArrowUp' ||
                              event.key === 'Home' ||
                              event.key === 'End'
                            ) {
                              event.preventDefault();
                              focusSibling(conversation.id, event.key);
                            } else if (
                              event.key === 'ContextMenu' ||
                              (event.shiftKey && event.key === 'F10')
                            ) {
                              // Keyboard equivalent of right-clicking a row.
                              event.preventDefault();
                              setMenuOpenId(conversation.id);
                            }
                          }}
                          onClick={() => onSelect(conversation.id)}
                        >
                          <span className="conv-row-title-line">
                            <span className="conv-row-title">{title}</span>
                            {conversation.running && (
                              <span aria-label="运行中" className="conv-running-mark">
                                <Badge status="processing" />
                              </span>
                            )}
                            <span className="conv-row-time">
                              {formatRelativeTime(conversation.updatedAt)}
                            </span>
                          </span>
                          <span className="conv-row-preview-line">
                            {hasDraft && (
                              <span className="conv-draft-badge">
                                <span className="conv-draft-dot" aria-hidden="true" />
                                草稿
                              </span>
                            )}
                            <span className="conv-row-preview">
                              {conversation.preview || (hasDraft ? '尚未发送' : '还没有消息')}
                            </span>
                          </span>
                        </button>
                        <Dropdown
                          menu={{
                            items: [
                              { key: 'rename', label: '重命名', icon: <EditOutlined aria-hidden="true" /> },
                              {
                                key: 'delete',
                                label: '删除',
                                icon: <DeleteOutlined aria-hidden="true" />,
                                danger: true,
                              },
                            ],
                            onClick: ({ key }) => onMenu(key === 'delete' ? 'delete' : 'rename', conversation),
                          }}
                          trigger={['click']}
                          placement="bottomRight"
                          open={menuOpenId === conversation.id}
                          onOpenChange={(open) =>
                            setMenuOpenId(open ? conversation.id : null)
                          }
                        >
                          <button
                            type="button"
                            className="conv-row-menu"
                            tabIndex={activeFocusedId === conversation.id ? 0 : -1}
                            aria-label={`会话操作：${title}`}
                            aria-haspopup="menu"
                          >
                            <EllipsisOutlined aria-hidden="true" />
                          </button>
                        </Dropdown>
                      </li>
                    );
                  })}
                  {hasMore && (
                    <li className="conv-load-more">
                      <Button
                        type="text"
                        size="small"
                        loading={loadingMore}
                        onClick={() => void onLoadMore()}
                      >
                        加载更多会话
                      </Button>
                    </li>
                  )}
                </ul>
              )}
              {conversations.length === 0 && (
                <Flex align="center" gap={10} className="sidebar-empty-note">
                  <Avatar
                    shape="square"
                    icon={<MessageOutlined aria-hidden="true" />}
                    className="sidebar-empty-avatar"
                  />
                  <Flex vertical gap={2}>
                    <Typography.Text strong style={{ fontSize: 13 }}>
                      还没有会话
                    </Typography.Text>
                    <Typography.Text type="secondary" className="ui-text-meta">
                      点击上方「新建会话」开始第一次对话。
                    </Typography.Text>
                  </Flex>
                </Flex>
              )}
            </div>
            )}
          </Flex>
        )}
      </Flex>

      <Flex align="center" justify="space-between" className="sidebar-foot">
        <Button
          type="text"
          size="small"
          className="sidebar-logout-btn"
          icon={<LogoutOutlined aria-hidden="true" />}
          onClick={() => {
            onLogout();
            onClose?.();
          }}
        >
          退出登录
        </Button>
        <Button
          type="text"
          size="small"
          shape="circle"
          className="theme-cycle-btn"
          icon={currentTheme.icon}
          aria-label={currentTheme.label}
          title={currentTheme.label}
          onClick={() => onThemeModeChange(currentTheme.next)}
        />
      </Flex>
    </Flex>
  );
}
