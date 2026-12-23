import { useEffect, useEffectEvent, useRef, useState } from 'react';
import {
  Avatar,
  Badge,
  Button,
  Dropdown,
  Flex,
  Input,
  Segmented,
  Space,
  Spin,
  Tag,
  Tooltip,
  Typography,
  theme,
} from 'antd';
import {
  ClockCircleOutlined,
  CloseOutlined,
  DeleteOutlined,
  EditOutlined,
  EllipsisOutlined,
  LogoutOutlined,
  MessageOutlined,
  MoonOutlined,
  PlusOutlined,
  SearchOutlined,
  SettingOutlined,
  SunOutlined,
} from '@ant-design/icons';
import { AnimatePresence, motion } from 'motion/react';
import { BrandMark } from './BrandMark';
import { UiEmptyState } from './UiState';
import { formatRelativeTime } from './format';
import { EASE_OUT } from './motionUi';
import type { ConversationMeta, SearchHit } from './types';

interface ConversationSidebarProps {
  conversations: ConversationMeta[];
  activeId: string | null;
  view: 'chat' | 'cron' | 'settings';
  onSelectView: (view: 'chat' | 'cron' | 'settings') => void;
  onSelect: (id: string) => void;
  onNew: () => void;
  onMenu: (action: 'rename' | 'delete', conversation: ConversationMeta) => void;
  dark: boolean;
  onToggleDark: () => void;
  onClose?: () => void;
  onLogout: () => void;
  onSearch: (query: string) => Promise<SearchHit[]>;
  onSelectSearchHit: (hit: SearchHit) => void;
  draftConversationIds: ReadonlySet<string>;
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
  dark,
  onToggleDark,
  onClose,
  onLogout,
  onSearch,
  onSelectSearchHit,
  draftConversationIds,
  hasMore,
  loadingMore,
  onLoadMore,
}: ConversationSidebarProps) {
  const { token } = theme.useToken();
  const [query, setQuery] = useState('');
  const [hits, setHits] = useState<SearchHit[]>([]);
  const [searching, setSearching] = useState(false);
  const [focusedId, setFocusedId] = useState<string | null>(null);
  const itemRefs = useRef(new Map<string, HTMLButtonElement>());
  const search = useEffectEvent(onSearch);

  useEffect(() => {
    const q = query.trim();
    if (!q) return;
    let disposed = false;
    const timer = window.setTimeout(() => {
      if (disposed) return;
      setSearching(true);
      void search(q)
        .then((results) => {
          if (disposed) return;
          setHits(results);
          setSearching(false);
        })
        .catch(() => {
          if (disposed) return;
          setHits([]);
          setSearching(false);
        });
    }, 220);
    return () => {
      disposed = true;
      window.clearTimeout(timer);
    };
  }, [query]);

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

  const hasActiveInList = conversations.some((conversation) => conversation.id === activeId);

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
          <BrandMark size={34} />
          <Typography.Text strong style={{ fontSize: 18, lineHeight: 1.2 }}>
            pish
          </Typography.Text>
        </Flex>
        <Flex align="center" gap={2} style={{ flex: 'none' }}>
          <Tooltip title={dark ? '切换浅色' : '切换深色'}>
            <Button
              type="text"
              shape="circle"
              className="icon-btn"
              icon={dark ? <SunOutlined aria-hidden="true" /> : <MoonOutlined aria-hidden="true" />}
              aria-label="切换主题"
              onClick={onToggleDark}
            />
          </Tooltip>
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
      </Flex>

      <div style={{ padding: '6px 12px 8px' }}>
        <Segmented
          block
          value={view === 'settings' ? undefined : view}
          aria-label="会话空间"
          options={[
            {
              value: 'chat',
              label: (
                <Space size={5}>
                  <MessageOutlined aria-hidden="true" />
                  <span>会话</span>
                </Space>
              ),
            },
            {
              value: 'cron',
              label: (
                <Space size={5}>
                  <ClockCircleOutlined aria-hidden="true" />
                  <span>计划任务</span>
                </Space>
              ),
            },
          ]}
          onChange={(value) => {
            onSelectView(value === 'cron' ? 'cron' : 'chat');
            onClose?.();
          }}
        />
      </div>

      <div style={{ padding: '0 12px 8px' }}>
        <Input
          allowClear
          prefix={<SearchOutlined aria-hidden="true" />}
          placeholder="搜索会话与消息…"
          value={query}
          onChange={(event) => {
            const value = event.target.value;
            setQuery(value);
            if (!value.trim()) {
              setHits([]);
              setSearching(false);
            }
          }}
          aria-label="搜索会话与消息"
        />
      </div>

      <Flex
        vertical
        flex={1}
        className="sidebar-conversations"
        style={{ minHeight: 0, overflow: 'hidden' }}
      >
        {query.trim() ? (
          <Flex vertical gap={6} className="search-results" style={{ padding: '0 10px 10px', overflowY: 'auto' }}>
            {searching && (
              <Flex align="center" gap={8} style={{ padding: '8px 4px' }}>
                <Spin size="small" />
                <Typography.Text type="secondary">搜索中…</Typography.Text>
              </Flex>
            )}
            {!searching && hits.length === 0 && (
              <UiEmptyState
                compact
                icon={<SearchOutlined />}
                title="没有匹配结果"
                description="试试更短的关键词，或搜索消息内容中的关键句。"
                actions={
                  <Button
                    size="small"
                    onClick={() => {
                      setQuery('');
                      setHits([]);
                    }}
                  >
                    清空搜索
                  </Button>
                }
              />
            )}
            {!searching && hits.length > 0 && (
              <ul className="search-results-list" aria-label="搜索结果">
                {hits.map((hit) => (
                  <li key={`${hit.sessionId}-${hit.messageId}`}>
                    <button
                      type="button"
                      className="search-hit-btn"
                      onClick={() => {
                        onSelectSearchHit(hit);
                        setQuery('');
                      }}
                    >
                      <span className="search-hit-head">
                        <span className="search-hit-title">{hit.conversationTitle || '新会话'}</span>
                        <Tag variant="filled" style={{ margin: 0 }}>
                          {hit.role}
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
            <div className="conv-list-wrap">
              <button type="button" className="conv-create-btn" onClick={onNew}>
                <PlusOutlined aria-hidden="true" />
                <span>新建会话</span>
              </button>
              {conversations.length > 0 && (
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
                    const isActive = conversation.id === activeId;
                    const isTabStop = focusedId
                      ? focusedId === conversation.id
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
                            <AnimatePresence initial={false}>
                              {hasDraft && (
                                <motion.span
                                  className="conv-draft-badge"
                                  initial={{ opacity: 0, scale: 0.92 }}
                                  animate={{ opacity: 1, scale: 1 }}
                                  exit={{ opacity: 0, scale: 0.92, transition: { duration: 0.12 } }}
                                  transition={{ duration: 0.14, ease: EASE_OUT }}
                                >
                                  <span className="conv-draft-dot" aria-hidden="true" />
                                  草稿
                                </motion.span>
                              )}
                            </AnimatePresence>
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
                        >
                          <button
                            type="button"
                            className="conv-row-menu"
                            tabIndex={focusedId === conversation.id ? 0 : -1}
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
                <Flex
                  align="center"
                  gap={10}
                  className="sidebar-empty-note"
                  style={{
                    margin: '8px 2px',
                    padding: '10px 12px',
                    border: `1px solid ${token.colorBorderSecondary}`,
                    borderRadius: token.borderRadiusLG,
                    background: token.colorFillQuaternary,
                  }}
                >
                  <Avatar
                    shape="square"
                    icon={<MessageOutlined aria-hidden="true" />}
                    style={{ background: token.colorFillTertiary, color: token.colorTextSecondary, flex: 'none' }}
                  />
                  <Flex vertical gap={2}>
                    <Typography.Text strong style={{ fontSize: 13 }}>
                      还没有会话
                    </Typography.Text>
                    <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                      点击上方「新建会话」开始第一次对话。
                    </Typography.Text>
                  </Flex>
                </Flex>
              )}
            </div>
          </Flex>
        )}
      </Flex>

      <Flex
        vertical
        gap={8}
        className="sidebar-foot"
        style={{ padding: '10px 12px 12px', borderTop: `1px solid ${token.colorBorderSecondary}` }}
      >
        <Button
          block
          size="middle"
          icon={<SettingOutlined aria-hidden="true" />}
          type={view === 'settings' ? 'primary' : 'default'}
          onClick={() => {
            onSelectView('settings');
            onClose?.();
          }}
        >
          设置
        </Button>
        <Button
          block
          size="middle"
          icon={<LogoutOutlined aria-hidden="true" />}
          onClick={() => {
            onLogout();
            onClose?.();
          }}
        >
          退出登录
        </Button>
      </Flex>
    </Flex>
  );
}
