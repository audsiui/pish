import { useEffect, useState } from 'react';
import {
  Alert,
  Avatar,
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
  PlayCircleOutlined,
  ReloadOutlined,
} from '@ant-design/icons';
import { ErrorBoundary } from './ErrorBoundary';
import { UiCardsSkeleton, UiEmptyState } from './UiPrimitives';
import { formatRelativeTime } from './format';
import { UI_TEXT, notificationKindLabel } from './messages';
import type { NotificationInfo } from './types';

interface NotificationsDrawerProps {
  open: boolean;
  onClose: () => void;
  afterOpenChange?: (open: boolean) => void;
  notifications: NotificationInfo[];
  unreadCount: number;
  loading?: boolean;
  error?: string | null;
  hasMore?: boolean;
  loadingMore?: boolean;
  onRefresh: () => Promise<void> | void;
  onLoadMore?: () => Promise<void> | void;
  onMarkRead: (notification: NotificationInfo) => Promise<void> | void;
  onMarkAll: () => Promise<void> | void;
  onOpenNotification: (notification: NotificationInfo) => Promise<void> | void;
}

function kindLabel(kind: string): string {
  return notificationKindLabel(kind);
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
  loading = false,
  error = null,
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

  useEffect(() => {
    if (!open) return;
    const syncPermission = () => {
      setPermission(typeof Notification === 'undefined' ? 'unsupported' : Notification.permission);
    };
    syncPermission();
    let disposed = false;
    let status: PermissionStatus | null = null;
    const onFocus = () => syncPermission();
    const onVisibility = () => {
      if (document.visibilityState === 'visible') syncPermission();
    };
    window.addEventListener('focus', onFocus);
    document.addEventListener('visibilitychange', onVisibility);
    if (typeof navigator !== 'undefined' && 'permissions' in navigator) {
      try {
        void navigator.permissions
          .query({ name: 'notifications' })
          .then((result) => {
            if (disposed) return;
            status = result;
            result.addEventListener('change', syncPermission);
            syncPermission();
          })
          .catch(() => undefined);
      } catch {
        // Some embedded browsers expose permissions.query but throw for notifications.
      }
    }
    return () => {
      disposed = true;
      status?.removeEventListener('change', syncPermission);
      window.removeEventListener('focus', onFocus);
      document.removeEventListener('visibilitychange', onVisibility);
    };
  }, [open]);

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

  const permissionHint =
    permission === 'unsupported'
      ? '当前浏览器不支持系统通知，可在收件箱查看'
      : permission === 'granted'
        ? '浏览器通知已开启，后台时弹出系统提醒'
        : '页面打开时实时提醒；关闭页面可在收件箱查看';

  return (
    <Drawer
      open={open}
      onClose={onClose}
      afterOpenChange={afterOpenChange}
      destroyOnHidden
      placement="right"
      size="min(94vw, 440px)"
      closable={{ placement: 'end' }}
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
      styles={{ body: { display: 'flex', flexDirection: 'column', overflow: 'hidden', padding: '12px 16px 8px', gap: 10 } }}
      footer={
        <div className="notif-permission-footer">
          <Typography.Text type="secondary" className="notif-permission-hint">
            {permissionHint}
          </Typography.Text>
          {(permission === 'default' || permission === 'denied') && (
            <Button
              size="small"
              onClick={() => void requestPermission()}
              disabled={permission === 'denied'}
            >
              {permission === 'denied' ? '权限已拒绝' : '开启通知'}
            </Button>
          )}
          {permission === 'granted' && (
            <Tag color="success" style={{ margin: 0 }}>
              已开启
            </Tag>
          )}
        </div>
      }
    >
      <ErrorBoundary
        compact
        title="面板内容渲染异常"
        description="可重试或关闭抽屉后继续其他操作。"
        resetKey={open}
        onClose={onClose}
      >
        {loading && notifications.length === 0 ? (
          <Flex vertical justify="center" flex={1} style={{ width: '100%' }}>
            <UiCardsSkeleton cards={3} rows={2} />
          </Flex>
        ) : error && notifications.length === 0 ? (
          <Flex vertical align="center" justify="center" flex={1} style={{ width: '100%' }}>
            <UiEmptyState
              compact
              tone="danger"
              icon={<CloseCircleOutlined />}
              title="加载通知失败"
              description={error}
              actions={
                <Button
                  icon={<ReloadOutlined />}
                  loading={refreshing}
                  onClick={() => void handleRefresh()}
                >
                  {UI_TEXT.retry}
                </Button>
              }
            />
          </Flex>
        ) : notifications.length === 0 ? (
          <Flex vertical align="center" justify="center" flex={1} style={{ width: '100%' }}>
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
                  {UI_TEXT.refresh}通知
                </Button>
              }
            />
          </Flex>
        ) : (
          <>
            {error && (
              <Alert
                type="error"
                showIcon
                title="刷新通知失败"
                description={error}
                action={
                  <Button
                    size="small"
                    loading={refreshing}
                    onClick={() => void handleRefresh()}
                  >
                    {UI_TEXT.retry}
                  </Button>
                }
              />
            )}
            <div className="notifications-scroll-region">
            <List
              className="notifications-list"
              dataSource={notifications}
              split={false}
              style={{ width: '100%' }}
              renderItem={(notification) => {
                const preview =
                  notification.body.length > 240
                    ? `${notification.body.slice(0, 240)}…`
                    : notification.body;
                const attachmentCount = notification.attachments?.length ?? 0;
                const failed = isFailureKind(notification.kind);
                return (
                  <List.Item key={notification.id} style={{ padding: '5px 0', border: 0 }}>
                    <Card
                      size="small"
                      hoverable
                      className={`notif-card${notification.read ? '' : ' is-unread'}`}
                      style={{ width: '100%' }}
                      styles={{ body: { padding: 12 } }}
                      onClick={() => void onOpenNotification(notification)}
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
                            {!notification.read && (
                              <span className="notif-unread-dot" aria-hidden="true" />
                            )}
                            <Tag
                              color={failed ? 'error' : 'processing'}
                              variant="filled"
                              style={{ margin: 0 }}
                            >
                              {kindLabel(notification.kind)}
                            </Tag>
                            <Typography.Text type="secondary" className="ui-text-meta">
                              {formatRelativeTime(notification.createdAt)}
                            </Typography.Text>
                          </Flex>
                          <Typography.Text strong className="notif-card-title">
                            {notification.title}
                          </Typography.Text>
                          <Typography.Paragraph
                            type="secondary"
                            ellipsis={{ rows: 3 }}
                            style={{ margin: 0, fontSize: 13 }}
                          >
                            {preview}
                          </Typography.Paragraph>
                          <Flex align="center" justify="space-between" gap={8} wrap="wrap">
                            <Typography.Text type="secondary" className="ui-text-meta">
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
                                  type="link"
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
                                  type="link"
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
                  </List.Item>
                );
              }}
            />
            {hasMore && onLoadMore && (
              <Button block loading={loadingMore} onClick={() => void onLoadMore()}>
                加载更多通知
              </Button>
            )}
            </div>
          </>
        )}
      </ErrorBoundary>
    </Drawer>
  );
}
