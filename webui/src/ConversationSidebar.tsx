import { useEffect, useEffectEvent, useState } from 'react';
import {
  Avatar,
  Badge,
  Button,
  Card,
  Flex,
  Input,
  List,
  Segmented,
  Space,
  Spin,
  Tag,
  Tooltip,
  Typography,
  theme,
} from 'antd';
import { Conversations } from '@ant-design/x';
import type { ConversationItemType } from '@ant-design/x';
import {
  CloseOutlined,
  ClockCircleOutlined,
  DeleteOutlined,
  EditOutlined,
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

  const items: ConversationItemType[] = conversations.map((conversation) => {
    const hasDraft = draftConversationIds.has(conversation.id);
    return {
      key: conversation.id,
      icon: <MessageOutlined />,
      label: (
        <Flex vertical gap={2} className="conv-item-body" style={{ width: '100%', minWidth: 0 }}>
          <Flex align="center" gap={6} style={{ minWidth: 0 }}>
            <Typography.Text
              strong
              ellipsis
              className="conv-title"
              style={{ flex: 1, minWidth: 0, fontSize: 14 }}
            >
              {conversation.title || '新会话'}
            </Typography.Text>
            {conversation.running && (
              <span aria-label="运行中" style={{ display: 'inline-flex', flex: 'none' }}>
                <Badge status="processing" />
              </span>
            )}
            <Typography.Text type="secondary" style={{ flex: 'none', fontSize: 12 }}>
              {formatRelativeTime(conversation.updatedAt)}
            </Typography.Text>
          </Flex>
          <Flex align="center" gap={6} style={{ minWidth: 0 }}>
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
            <Typography.Text
              type="secondary"
              ellipsis
              style={{ fontSize: 12, flex: 1, minWidth: 0 }}
            >
              {conversation.preview || (hasDraft ? '尚未发送' : '还没有消息')}
            </Typography.Text>
          </Flex>
        </Flex>
      ),
    };
  });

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
              icon={dark ? <SunOutlined /> : <MoonOutlined />}
              aria-label="切换主题"
              onClick={onToggleDark}
            />
          </Tooltip>
          {onClose && (
            <Button
              type="text"
              shape="circle"
              className="icon-btn"
              icon={<CloseOutlined />}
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
                  <MessageOutlined />
                  <span>会话</span>
                </Space>
              ),
            },
            {
              value: 'cron',
              label: (
                <Space size={5}>
                  <ClockCircleOutlined />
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
          prefix={<SearchOutlined />}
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
              <List
                dataSource={hits}
                split={false}
                renderItem={(hit) => (
                  <List.Item style={{ padding: '4px 0', border: 0 }}>
                    <Card
                      size="small"
                      hoverable
                      style={{ width: '100%' }}
                      styles={{ body: { padding: '8px 10px' } }}
                      onClick={() => {
                        onSelectSearchHit(hit);
                        setQuery('');
                      }}
                    >
                      <Flex vertical gap={4}>
                        <Flex align="center" justify="space-between" gap={6}>
                          <Typography.Text strong ellipsis style={{ fontSize: 13 }}>
                            {hit.conversationTitle || '新会话'}
                          </Typography.Text>
                          <Tag variant="filled" style={{ margin: 0 }}>
                            {hit.role}
                          </Tag>
                        </Flex>
                        <Typography.Paragraph
                          type="secondary"
                          ellipsis={{ rows: 2 }}
                          style={{ margin: 0, fontSize: 12 }}
                        >
                          {hit.snippet}
                        </Typography.Paragraph>
                      </Flex>
                    </Card>
                  </List.Item>
                )}
              />
            )}
          </Flex>
        ) : (
          <Flex vertical flex={1} style={{ minHeight: 0, overflow: 'hidden' }}>
            <Conversations
              items={items}
              activeKey={activeId ?? undefined}
              styles={{ creation: { alignItems: 'center' } }}
              onActiveChange={(key) => onSelect(String(key))}
              creation={{
                label: '新建会话',
                icon: <PlusOutlined />,
                onClick: onNew,
              }}
              menu={(conversation) => ({
                items: [
                  { key: 'rename', label: '重命名', icon: <EditOutlined /> },
                  { key: 'delete', label: '删除', icon: <DeleteOutlined />, danger: true },
                ],
                onClick: ({ key }) => {
                  const target = conversations.find((item) => item.id === conversation.key);
                  if (!target) return;
                  onMenu(key === 'delete' ? 'delete' : 'rename', target);
                },
              })}
            />
            {conversations.length === 0 && (
              <Flex
                align="center"
                gap={10}
                className="sidebar-empty-note"
                style={{
                  margin: '8px 12px',
                  padding: '10px 12px',
                  border: `1px solid ${token.colorBorderSecondary}`,
                  borderRadius: token.borderRadiusLG,
                  background: token.colorFillQuaternary,
                }}
              >
                <Avatar
                  shape="square"
                  icon={<MessageOutlined />}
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
            {hasMore && (
              <Flex justify="center" style={{ padding: '6px 10px', borderTop: `1px solid ${token.colorBorderSecondary}` }}>
                <Button
                  type="text"
                  size="small"
                  loading={loadingMore}
                  onClick={() => void onLoadMore()}
                >
                  加载更多会话
                </Button>
              </Flex>
            )}
          </Flex>
        )}
      </Flex>

      <Flex
        vertical
        className="sidebar-foot"
        style={{ padding: '10px 12px 12px', borderTop: `1px solid ${token.colorBorderSecondary}` }}
      >
        <Button
          block
          size="middle"
          icon={<SettingOutlined />}
          type={view === 'settings' ? 'primary' : 'default'}
          onClick={() => {
            onSelectView('settings');
            onClose?.();
          }}
        >
          设置
        </Button>
      </Flex>
    </Flex>
  );
}
