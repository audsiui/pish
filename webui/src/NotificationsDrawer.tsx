import { useState } from 'react';
import {
  Avatar,
  Badge,
  Button,
  Card,
  Drawer,
  Flex,
  List,
  Space,
  Tag,
  Tooltip,
  Typography,
  theme,
} from 'antd';
import {
  BellOutlined,
  CheckCircleOutlined,
  CheckOutlined,
  CloseCircleOutlined,
  MessageOutlined,
  NotificationOutlined,
  PlayCircleOutlined,
  ReloadOutlined,
} from '@ant-design/icons';
import { UiEmptyState } from './UiState';
import { formatRelativeTime } from './format';
import type { NotificationInfo } from './types';

interface NotificationsDrawerProps {
  open: boolean;
  onClose: () => void;
  afterOpenChange?: (open: boolean) => void;
  notifications: NotificationInfo[];
  unreadCount: number;
  hasMore?: boolean;
  loadingMore?: boolean;
  onRefresh: () => Promise<void> | void;
  onLoadMore?: () => Promise<void> | void;
  onMarkRead: (notification: NotificationInfo) => Promise<void> | void;
  onMarkAll: () => Promise<void> | void;
  onOpenNotification: (notification: NotificationInfo) => Promise<void> | void;
}

function kindLabel(kind: string): string {
  if (kind === 'cron_failure' || kind.startsWith('cron_failure')) return '定时任务失败';
  if (kind.startsWith('cron_')) return '定时任务结果';
  return kind;
}

function isFailureKind(kind: string): boolean {
  return kind === 'cron_failure' || kind.startsWith('cron_failure');
}

export function NotificationsDrawer({
  open,
  onClose,
  afterOpenChange,
  notifications,
  unreadCount,
  hasMore = false,
  loadingMore = false,
  onRefresh,
  onLoadMore,
  onMarkRead,
  onMarkAll,
  onOpenNotification,
}: NotificationsDrawerProps) {
  const { token } = theme.useToken();
  const [permission, setPermission] = useState<NotificationPermission | 'unsupported'>(
    typeof Notification === 'undefined' ? 'unsupported' : Notification.permission,
  );
  const [refreshing, setRefreshing] = useState(false);

  const requestPermission = async () => {
    if (typeof Notification === 'undefined') return;
    try {
      setPermission(await Notification.requestPermission());
    } catch {
      setPermission(Notification.permission);
    }
  };

  const handleRefresh = async () => {
    if (refreshing) return;
    setRefreshing(true);
    try {
      await onRefresh();
    } finally {
      setRefreshing(false);
    }
  };

  const extra = (
    <Space size={4}>
      <Tooltip title="刷新通知">
        <Button
          type="text"
          size="small"
          icon={<ReloadOutlined />}
          loading={refreshing}
          aria-label="刷新通知"
          onClick={() => void handleRefresh()}
        />
      </Tooltip>
      <Button
        type="text"
        size="small"
        icon={<CheckOutlined />}
        disabled={unreadCount === 0}
        onClick={() => void onMarkAll()}
      >
        全部已读
      </Button>
    </Space>
  );

  return (
    <Drawer
      open={open}
      onClose={onClose}
      afterOpenChange={afterOpenChange}
      destroyOnHidden
      placement="right"
      size="min(92vw, 420px)"
      rootClassName="notifications-drawer"
      title={
        <Flex align="center" gap={8}>
          <BellOutlined />
          <span>通知</span>
          {unreadCount > 0 && (
            <Tag color="processing" variant="filled" style={{ margin: 0 }}>
              {unreadCount} 条未读
            </Tag>
          )}
        </Flex>
      }
      extra={extra}
      styles={{ body: { padding: '12px 16px 20px', display: 'flex', flexDirection: 'column', gap: 12 } }}
    >
      {notifications.length === 0 ? (
        <Flex align="center" justify="center" flex={1}>
          <UiEmptyState
            compact
            icon={<BellOutlined />}
            title="暂时没有通知"
            description="计划任务的结果、失败信息和产出文件会汇总到这里，页面打开时实时提醒。"
            actions={
              <Button
                icon={<ReloadOutlined />}
                loading={refreshing}
                onClick={() => void handleRefresh()}
              >
                刷新通知
              </Button>
            }
          />
        </Flex>
      ) : (
        <List
          className="notifications-list"
          dataSource={notifications}
          split={false}
          style={{ flex: 1, minHeight: 0, overflowY: 'auto' }}
          renderItem={(notification) => {
            const preview =
              notification.body.length > 240
                ? `${notification.body.slice(0, 240)}…`
                : notification.body;
            const attachmentCount = notification.attachments?.length ?? 0;
            const failed = isFailureKind(notification.kind);
            return (
              <List.Item key={notification.id} style={{ padding: '5px 0', border: 0 }}>
                <Badge dot={!notification.read} offset={[4, 4]} style={{ width: '100%' }}>
                  <Card
                    size="small"
                    hoverable
                    role="button"
                    tabIndex={0}
                    style={{ width: '100%' }}
                    styles={{ body: { padding: 12 } }}
                    onClick={() => void onOpenNotification(notification)}
                    onKeyDown={(event) => {
                      if (event.key === 'Enter' || event.key === ' ') {
                        event.preventDefault();
                        void onOpenNotification(notification);
                      }
                    }}
                  >
                    <Flex align="flex-start" gap={12}>
                      <Avatar
                        shape="square"
                        size={36}
                        icon={failed ? <CloseCircleOutlined /> : <CheckCircleOutlined />}
                        style={{
                          flex: 'none',
                          background: failed ? token.colorErrorBg : token.colorSuccessBg,
                          color: failed ? token.colorError : token.colorSuccess,
                        }}
                      />
                      <Flex vertical gap={6} flex={1} style={{ minWidth: 0 }}>
                        <Flex align="center" gap={6} wrap="wrap">
                          <Tag
                            color={failed ? 'error' : 'processing'}
                            variant="filled"
                            style={{ margin: 0 }}
                          >
                            {kindLabel(notification.kind)}
                          </Tag>
                          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                            {formatRelativeTime(notification.createdAt)}
                          </Typography.Text>
                        </Flex>
                        <button
                          type="button"
                          className="card-title-action"
                          onClick={(event) => {
                            event.stopPropagation();
                            void onOpenNotification(notification);
                          }}
                          style={{ fontSize: 15, whiteSpace: 'normal', overflow: 'visible' }}
                        >
                          {notification.title}
                        </button>
                        <Typography.Paragraph
                          type="secondary"
                          ellipsis={{ rows: 3 }}
                          style={{ margin: 0, fontSize: 13 }}
                        >
                          {preview}
                        </Typography.Paragraph>
                        <Flex align="center" justify="space-between" gap={8} wrap="wrap">
                          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                            {attachmentCount > 0 ? `${attachmentCount} 个产出附件` : ''}
                          </Typography.Text>
                          <Space size={4}>
                            {!notification.read && (
                              <Button
                                type="text"
                                size="small"
                                onClick={(event) => {
                                  event.stopPropagation();
                                  void onMarkRead(notification);
                                }}
                              >
                                标为已读
                              </Button>
                            )}
                            {notification.sourceRunId ? (
                              <Button
                                size="small"
                                type="primary"
                                icon={<PlayCircleOutlined />}
                                onClick={(event) => {
                                  event.stopPropagation();
                                  void onOpenNotification(notification);
                                }}
                              >
                                查看运行
                              </Button>
                            ) : notification.sourceSessionId ? (
                              <Button
                                size="small"
                                icon={<MessageOutlined />}
                                onClick={(event) => {
                                  event.stopPropagation();
                                  void onOpenNotification(notification);
                                }}
                              >
                                打开会话
                              </Button>
                            ) : null}
                          </Space>
                        </Flex>
                      </Flex>
                    </Flex>
                  </Card>
                </Badge>
              </List.Item>
            );
          }}
        />
      )}

      {notifications.length > 0 && hasMore && onLoadMore && (
        <Button block loading={loadingMore} onClick={() => void onLoadMore()}>
          加载更多通知
        </Button>
      )}

      <Card
        size="small"
        className="notifications-foot"
        title={
          <Space size={6}>
            <NotificationOutlined />
            <span>浏览器通知</span>
          </Space>
        }
        styles={{ body: { padding: 12 } }}
      >
        <Flex vertical gap={8}>
          {permission === 'unsupported' ? (
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              当前浏览器不支持系统通知，页面内提醒仍会正常展示。
            </Typography.Text>
          ) : permission === 'granted' ? (
            <Typography.Text type="secondary" style={{ fontSize: 12 }}>
              浏览器通知已开启，页面在后台时会弹出系统提醒。
            </Typography.Text>
          ) : (
            <>
              <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                页面打开时实时提醒；关闭页面后未读保留在收件箱（不启用 Web Push）。
              </Typography.Text>
              <Button
                size="small"
                onClick={() => void requestPermission()}
                disabled={permission === 'denied'}
              >
                {permission === 'denied' ? '浏览器通知权限已拒绝' : '开启浏览器通知'}
              </Button>
            </>
          )}
        </Flex>
      </Card>
    </Drawer>
  );
}
