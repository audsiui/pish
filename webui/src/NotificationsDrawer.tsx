import { useState } from 'react';
import { Button, Drawer } from 'antd';
import { BellOutlined, CheckOutlined, ReloadOutlined } from '@ant-design/icons';
import { formatRelativeTime } from './format';
import type { NotificationInfo } from './types';

interface NotificationsDrawerProps {
  open: boolean;
  onClose: () => void;
  notifications: NotificationInfo[];
  unreadCount: number;
  onRefresh: () => Promise<void> | void;
  onMarkRead: (notification: NotificationInfo) => Promise<void> | void;
  onMarkAll: () => Promise<void> | void;
  onOpenNotification: (notification: NotificationInfo) => Promise<void> | void;
}

function kindLabel(kind: string): string {
  if (kind === 'cron_failure' || kind.startsWith('cron_failure')) return '定时任务失败';
  if (kind.startsWith('cron_')) return '定时任务结果';
  return kind;
}

export function NotificationsDrawer({
  open,
  onClose,
  notifications,
  unreadCount,
  onRefresh,
  onMarkRead,
  onMarkAll,
  onOpenNotification,
}: NotificationsDrawerProps) {
  const [permission, setPermission] = useState<NotificationPermission | 'unsupported'>(
    typeof Notification === 'undefined' ? 'unsupported' : Notification.permission,
  );

  const requestPermission = async () => {
    if (typeof Notification === 'undefined') return;
    try {
      setPermission(await Notification.requestPermission());
    } catch {
      setPermission(Notification.permission);
    }
  };

  const extra = (
    <div className="notifications-drawer-actions">
      <Button
        type="text"
        size="small"
        icon={<ReloadOutlined />}
        aria-label="刷新通知"
        onClick={() => void onRefresh()}
      />
      <Button
        type="text"
        size="small"
        icon={<CheckOutlined />}
        disabled={unreadCount === 0}
        onClick={() => void onMarkAll()}
      >
        全部已读
      </Button>
    </div>
  );

  return (
    <Drawer
      open={open}
      onClose={onClose}
      placement="right"
      size="min(92vw, 400px)"
      rootClassName="notifications-drawer"
      title={
        <span className="drawer-title">
          <BellOutlined /> 通知
        </span>
      }
      extra={extra}
      styles={{ body: { padding: '8px 14px 20px' } }}
    >
      {notifications.length === 0 ? (
        <div className="notifications-empty">暂无通知</div>
      ) : (
        <div className="notifications-list">
          {notifications.map((notification) => {
            const preview =
              notification.body.length > 240
                ? `${notification.body.slice(0, 240)}…`
                : notification.body;
            const attachmentCount = notification.attachments?.length ?? 0;
            return (
              <div
                className={`notification-item ${notification.read ? '' : 'is-unread'}`}
                key={notification.id}
              >
                <button
                  type="button"
                  className="notification-item-main"
                  onClick={() => void onOpenNotification(notification)}
                >
                  <span className="notification-item-top">
                    {!notification.read && (
                      <span className="notification-unread-dot" aria-label="未读" />
                    )}
                    <span className="notification-kind">{kindLabel(notification.kind)}</span>
                    <span className="notification-time">
                      {formatRelativeTime(notification.createdAt)}
                    </span>
                  </span>
                  <span className="notification-title">{notification.title}</span>
                  <span className="notification-body">{preview}</span>
                  {attachmentCount > 0 && (
                    <span className="notification-meta">{attachmentCount} 个附件</span>
                  )}
                </button>
                <div className="notification-item-actions">
                  {!notification.read && (
                    <Button
                      type="text"
                      size="small"
                      onClick={() => void onMarkRead(notification)}
                    >
                      标为已读
                    </Button>
                  )}
                  {notification.sourceRunId && (
                    <Button
                      size="small"
                      type="primary"
                      onClick={() => void onOpenNotification(notification)}
                    >
                      查看运行
                    </Button>
                  )}
                  {notification.sourceSessionId && (
                    <Button
                      size="small"
                      onClick={() => void onOpenNotification(notification)}
                    >
                      打开会话
                    </Button>
                  )}
                </div>
              </div>
            );
          })}
        </div>
      )}

      <div className="notifications-foot">
        {permission === 'unsupported' ? null : permission === 'granted' ? (
          <span>浏览器通知已开启</span>
        ) : (
          <Button
            size="small"
            onClick={() => void requestPermission()}
            disabled={permission === 'denied'}
          >
            {permission === 'denied' ? '浏览器通知权限已拒绝' : '开启浏览器通知'}
          </Button>
        )}
        <span>
          页面打开时实时提醒；关闭页面后未读保留在收件箱（不启用 Web Push）。
        </span>
      </div>
    </Drawer>
  );
}
