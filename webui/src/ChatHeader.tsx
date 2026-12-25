import type { ReactNode } from 'react';
import {
  Badge,
  Button,
  Flex,
  Space,
  Tooltip,
  Typography,
} from 'antd';
import {
  ApartmentOutlined,
  ArrowLeftOutlined,
  BellOutlined,
  CheckCircleFilled,
  CodeOutlined,
  MenuOutlined,
  SettingOutlined,
  StopOutlined,
  SyncOutlined,
} from '@ant-design/icons';
import { TERMS } from './messages';
import { subagentStatusLabel } from './subagentFormat';
import type {
  AppView,
  BackgroundProcessInfo,
  ConversationDetail,
  ConversationMeta,
  SubagentInfo,
} from './types';

interface ChatHeaderProps {
  view: AppView;
  viewingSubagent: boolean;
  activeSubagent: SubagentInfo | null;
  detail: ConversationDetail | null;
  activeId: string | null;
  activeDetailError: string | null;
  activeConversationMeta: ConversationMeta | null;
  connectionNotice: 'reconnecting' | 'recovered' | null;
  headerBackLabel: string | null;
  runningSubagentCount: number;
  subagentBadgeCount: number;
  subagents: SubagentInfo[];
  runningProcessCount: number;
  processes: BackgroundProcessInfo[];
  unreadCount: number;
  stopping?: boolean;
  onOpenSidebar: () => void;
  onHeaderBack: () => void;
  onStop: () => void;
  onOpenSubagents: () => void;
  onOpenProcesses: () => void;
  onOpenNotifications: () => void;
  onOpenSettings: () => void;
}

function HeaderTitle({ children }: { children: ReactNode }) {
  return (
    <Typography.Title level={1} className="chat-title" ellipsis style={{ margin: 0 }}>
      {children}
    </Typography.Title>
  );
}

export function ChatHeader({
  view,
  viewingSubagent,
  activeSubagent,
  detail,
  activeId,
  activeDetailError,
  activeConversationMeta,
  connectionNotice,
  headerBackLabel,
  runningSubagentCount,
  subagentBadgeCount,
  subagents,
  runningProcessCount,
  processes,
  unreadCount,
  stopping = false,
  onOpenSidebar,
  onHeaderBack,
  onStop,
  onOpenSubagents,
  onOpenProcesses,
  onOpenNotifications,
  onOpenSettings,
}: ChatHeaderProps) {
  return (
    <>
    <Flex
      align="center"
      gap={8}
      style={{ width: '100%', minWidth: 0 }}
    >
      <Button
        className="menu-btn icon-btn"
        type="text"
        shape="circle"
        icon={<MenuOutlined />}
        aria-label="打开会话列表"
        onClick={onOpenSidebar}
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
              onClick={onHeaderBack}
            />
          </Tooltip>
          <span className="header-divider" aria-hidden="true" />
        </>
      )}
      <Flex vertical gap={0} flex={1} style={{ minWidth: 0 }}>
        {viewingSubagent ? (
          <>
            <HeaderTitle>{activeSubagent?.goal || '子代理'}</HeaderTitle>
            <Typography.Text type="secondary" ellipsis className="ui-text-meta">
              {activeSubagent ? subagentStatusLabel(activeSubagent.status) : '加载中'}
              {activeSubagent?.model ? ` · ${activeSubagent.model}` : ''}
            </Typography.Text>
          </>
        ) : view === 'settings' ? (
          <HeaderTitle>设置</HeaderTitle>
        ) : view === 'cron' ? (
          <HeaderTitle>{TERMS.cron}</HeaderTitle>
        ) : detail ? (
          <>
            <HeaderTitle>{detail.meta.title || '新会话'}</HeaderTitle>
            <Typography.Text type="secondary" ellipsis className="ui-text-meta">
              {detail.meta.model}
              {detail.paused ? ' · 队列已暂停' : detail.running ? ' · 运行中' : ''}
            </Typography.Text>
          </>
        ) : activeId && activeDetailError ? (
          <>
            <HeaderTitle>{activeConversationMeta?.title || '新会话'}</HeaderTitle>
            <Typography.Text type="danger" ellipsis className="ui-text-meta">
              加载失败
            </Typography.Text>
          </>
        ) : activeId ? (
          <>
            <HeaderTitle>{activeConversationMeta?.title || '新会话'}</HeaderTitle>
            <span className="chat-subtitle-pending">正在加载会话…</span>
          </>
        ) : (
          <HeaderTitle>pish</HeaderTitle>
        )}
      </Flex>
      <Space className="chat-header-actions" size={6} align="center" style={{ flex: 'none' }}>
        {view === 'chat' && detail && !viewingSubagent && detail.running && (
          <Button
            className="stop-btn"
            danger
            size="small"
            icon={<StopOutlined />}
            aria-label="停止"
            loading={stopping}
            disabled={stopping}
            onClick={onStop}
          >
            <span className="header-entry-label">停止</span>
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
              color={runningSubagentCount > 0 ? 'var(--accent)' : 'var(--text-tertiary)'}
            >
              <Button
                className="subagents-btn"
                type="text"
                shape="round"
                icon={<ApartmentOutlined />}
                aria-label={
                  runningSubagentCount > 0
                    ? `子代理，${runningSubagentCount} 个运行中`
                    : '子代理'
                }
                onClick={onOpenSubagents}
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
                ? `${runningProcessCount} 个${TERMS.backgroundTerminal}运行中 · 共 ${processes.length} 个`
                : processes.length > 0
                  ? `共 ${processes.length} 个${TERMS.backgroundTerminal}`
                  : `查看${TERMS.backgroundTerminal}`
            }
          >
            <Badge
              count={runningProcessCount}
              size="small"
              overflowCount={99}
              offset={[-2, 4]}
              color="var(--accent-solid)"
            >
              <Button
                className="processes-btn"
                type="text"
                shape="round"
                icon={<CodeOutlined />}
                aria-label={
                  runningProcessCount > 0
                    ? `${TERMS.backgroundTerminal}，${runningProcessCount} 个运行中`
                    : TERMS.backgroundTerminal
                }
                onClick={onOpenProcesses}
              >
                <span className="header-entry-label">{TERMS.backgroundTerminal}</span>
              </Button>
            </Badge>
          </Tooltip>
        )}
        <Badge
          count={unreadCount}
          size="small"
          overflowCount={99}
          offset={[-2, 4]}
        >
          <Button
            className="icon-btn"
            type="text"
            shape="circle"
            icon={<BellOutlined />}
            aria-label={unreadCount > 0 ? `通知，${unreadCount} 条未读` : '通知'}
            onClick={onOpenNotifications}
          />
        </Badge>
        {view === 'chat' && detail && !viewingSubagent && (
          <Tooltip title="会话设置（仅当前会话）">
            <Button
              className="icon-btn"
              type="text"
              shape="circle"
              icon={<SettingOutlined />}
              aria-label="会话设置"
              onClick={onOpenSettings}
            />
          </Tooltip>
        )}
      </Space>
    </Flex>
      {connectionNotice && (
        <div
          key={connectionNotice}
          className={`connection-pill${
            connectionNotice === 'recovered' ? ' is-recovered' : ''
          }`}
          role="status"
          aria-live="polite"
        >
          {connectionNotice === 'reconnecting' ? (
            <>
              <span className="connection-pill-icon is-spinning" aria-hidden="true">
                <SyncOutlined />
              </span>
              <span>连接中断，正在重连…</span>
            </>
          ) : (
            <>
              <CheckCircleFilled className="connection-pill-icon" aria-hidden="true" />
              <span>已重新连接</span>
            </>
          )}
        </div>
      )}
    </>
  );
}
