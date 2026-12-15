import { useEffect, useRef, useState } from 'react';
import { Button, Input, Spin, Tooltip } from 'antd';
import { Conversations } from '@ant-design/x';
import type { ConversationItemType } from '@ant-design/x';
import {
  CloseOutlined,
  DeleteOutlined,
  EditOutlined,
  MessageOutlined,
  MoonOutlined,
  PlusOutlined,
  ScheduleOutlined,
  SearchOutlined,
  SunOutlined,
} from '@ant-design/icons';
import { BrandMark } from './BrandMark';
import { formatRelativeTime } from './format';
import type { ConversationMeta, SearchHit } from './types';

interface ConversationSidebarProps {
  conversations: ConversationMeta[];
  activeId: string | null;
  view: 'chat' | 'cron';
  onSelectView: (view: 'chat' | 'cron') => void;
  onSelect: (id: string) => void;
  onNew: () => void;
  onMenu: (action: 'rename' | 'delete', conversation: ConversationMeta) => void;
  dark: boolean;
  onToggleDark: () => void;
  onClose?: () => void;
  onSearch: (query: string) => Promise<SearchHit[]>;
  onSelectSearchHit: (hit: SearchHit) => void;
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
}: ConversationSidebarProps) {
  const [query, setQuery] = useState('');
  const [hits, setHits] = useState<SearchHit[]>([]);
  const [searching, setSearching] = useState(false);
  const searchRef = useRef(onSearch);
  useEffect(() => {
    searchRef.current = onSearch;
  }, [onSearch]);

  useEffect(() => {
    const q = query.trim();
    if (!q) return;
    let disposed = false;
    const timer = window.setTimeout(() => {
      if (disposed) return;
      setSearching(true);
      void searchRef
        .current(q)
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
  const items: ConversationItemType[] = conversations.map((conversation) => ({
    key: conversation.id,
    icon: <MessageOutlined />,
    label: (
      <div className="conv-item-body">
        <div className="conv-item-top">
          <span className="conv-title">{conversation.title || '新会话'}</span>
          {conversation.running && <span className="conv-running-dot" aria-label="运行中" />}
          <span className="conv-time">{formatRelativeTime(conversation.updatedAt)}</span>
        </div>
        <div className="conv-preview">{conversation.preview || '还没有消息'}</div>
      </div>
    ),
  }));

  return (
    <div className="sidebar-inner">
      <div className="sidebar-brand">
        <div className="brand-main">
          <BrandMark size={34} />
          <div className="brand-text">
            <div className="brand-title">pish</div>
            <div className="brand-sub">WebUI · 本地 daemon</div>
          </div>
        </div>
        <div className="brand-actions">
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
        </div>
      </div>

      <div className="sidebar-nav" role="tablist" aria-label="WebUI 视图">
        <button
          type="button"
          role="tab"
          aria-selected={view === 'chat'}
          className={`sidebar-nav-item ${view === 'chat' ? 'is-active' : ''}`}
          onClick={() => {
            onSelectView('chat');
            onClose?.();
          }}
        >
          <MessageOutlined /> 会话
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={view === 'cron'}
          className={`sidebar-nav-item ${view === 'cron' ? 'is-active' : ''}`}
          onClick={() => {
            onSelectView('cron');
            onClose?.();
          }}
        >
          <ScheduleOutlined /> 计划任务
        </button>
      </div>

      <div className="sidebar-search-wrap">
        <Input
          className="sidebar-search"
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

      <div className="sidebar-conversations">
        {query.trim() ? (
          <div className="search-results">
            {searching && (
              <div className="search-state">
                <Spin size="small" /> 搜索中…
              </div>
            )}
            {!searching && hits.length === 0 && (
              <div className="search-state">没有匹配结果</div>
            )}
            {!searching &&
              hits.map((hit) => (
                <button
                  type="button"
                  className="search-hit"
                  key={`${hit.sessionId}-${hit.messageId}`}
                  onClick={() => {
                    onSelectSearchHit(hit);
                    setQuery('');
                  }}
                >
                  <span className="search-hit-top">
                    <span className="search-hit-title">
                      {hit.conversationTitle || '新会话'}
                    </span>
                    <span className="search-hit-role">{hit.role}</span>
                  </span>
                  <span className="search-hit-snippet">{hit.snippet}</span>
                </button>
              ))}
          </div>
        ) : (
          <Conversations
            items={items}
            activeKey={activeId ?? undefined}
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
        )}
      </div>

      <div className="sidebar-foot">
        <span className="foot-dot" />
        <span>会话与 Telegram 隔离，技能 / 记忆共享</span>
      </div>
    </div>
  );
}
