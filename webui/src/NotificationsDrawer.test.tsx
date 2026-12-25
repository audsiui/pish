import { App as AntdApp } from 'antd';
import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi, type Mock } from 'vitest';
import { NotificationsDrawer } from './NotificationsDrawer';
import type { NotificationInfo } from './types';

function notification(overrides: Partial<NotificationInfo> = {}): NotificationInfo {
  return {
    id: 'n1',
    title: 'Task finished',
    body: 'The scheduled run completed successfully.',
    kind: 'cron_done',
    channel: 'webui',
    createdAt: '2026-01-01T00:00:00Z',
    target: 'run',
    read: false,
    sourceRunId: 'run-1',
    ...overrides,
  } as NotificationInfo;
}

type NotificationHandler = (notification: NotificationInfo) => void | Promise<void>;

function renderDrawer(
  overrides: Partial<NotificationInfo> = {},
  handlers: {
    onOpenNotification?: Mock<NotificationHandler>;
    onMarkRead?: Mock<NotificationHandler>;
  } = {},
) {
  const onOpenNotification = handlers.onOpenNotification ?? vi.fn<NotificationHandler>(() => undefined);
  const onMarkRead = handlers.onMarkRead ?? vi.fn<NotificationHandler>(() => undefined);
  render(
    <AntdApp>
      <NotificationsDrawer
        open
        onClose={vi.fn()}
        notifications={[notification(overrides)]}
        unreadCount={1}
        onRefresh={vi.fn()}
        onMarkRead={onMarkRead}
        onMarkAll={vi.fn()}
        onOpenNotification={onOpenNotification}
      />
    </AntdApp>,
  );
  return { onOpenNotification, onMarkRead };
}

describe('NotificationsDrawer card interaction', () => {
  it('renders a non-interactive title inside the clickable card without nested buttons', async () => {
    const { onOpenNotification } = renderDrawer();
    const card = document.querySelector('.notifications-list .ant-card') as HTMLElement;
    expect(card).toBeTruthy();
    // No nested interactive title button: single click target on the card itself.
    expect(card.querySelectorAll('button.card-title-action')).toHaveLength(0);
    const title = screen.getByText('Task finished');
    expect(title.tagName).not.toBe('BUTTON');
    expect(title.closest('.notif-card-title')).not.toBeNull();

    fireEvent.click(title);
    expect(onOpenNotification).toHaveBeenCalledTimes(1);
    expect(onOpenNotification.mock.calls[0]?.[0]).toMatchObject({ id: 'n1' });
    expect(screen.getByRole('button', { name: /查看运行/ }).classList.contains('ant-btn-link')).toBe(true);
  });

  it('places the browser notification permission bar in the drawer footer instead of a card', () => {
    renderDrawer();
    expect(document.querySelector('.notifications-foot')).toBeNull();
    const footer = document.querySelector('.ant-drawer-footer .notif-permission-footer');
    expect(footer).toBeTruthy();
    expect(footer?.querySelector('.ant-card')).toBeNull();
    // Load-more button (if shown) belongs to the scrolling region, not the footer.
    expect(document.querySelector('.ant-drawer-footer button')?.textContent ?? '').not.toContain('加载更多');
  });

  it('renders an accent dot instead of a Badge for unread items only', () => {
    const { unmount } = render(
      <AntdApp>
        <NotificationsDrawer
          open
          onClose={vi.fn()}
          notifications={[notification({ id: 'u1', read: false })]}
          unreadCount={1}
          onRefresh={vi.fn()}
          onMarkRead={vi.fn()}
          onMarkAll={vi.fn()}
          onOpenNotification={vi.fn()}
        />
      </AntdApp>,
    );
    expect(document.querySelector('.ant-badge-dot')).toBeNull();
    expect(document.querySelectorAll('.notif-unread-dot')).toHaveLength(1);
    expect(document.querySelector('.notif-card.is-unread')).toBeTruthy();
    unmount();

    renderDrawer({ read: true });
    expect(document.querySelector('.notif-unread-dot')).toBeNull();
    expect(document.querySelector('.notif-card.is-unread')).toBeNull();
  });

  it('clicking the card and action buttons triggers each action once', () => {
    const { onOpenNotification, onMarkRead } = renderDrawer();
    const card = document.querySelector('.notifications-list .ant-card');
    expect(card).toBeTruthy();
    fireEvent.click(card!);
    expect(onOpenNotification).toHaveBeenCalledTimes(1);

    const markRead = screen
      .getAllByRole('button')
      .find((button) => button.textContent?.replace(/\s+/g, '') === '标为已读');
    expect(markRead).toBeTruthy();
    fireEvent.click(markRead!);
    expect(onMarkRead).toHaveBeenCalledTimes(1);
    // The mark-read click stops propagation and does not also open the item.
    expect(onOpenNotification).toHaveBeenCalledTimes(1);

    const viewRun = screen
      .getAllByRole('button')
      .find((button) => button.textContent?.replace(/\s+/g, '') === '查看运行');
    expect(viewRun).toBeTruthy();
    fireEvent.click(viewRun!);
    expect(onOpenNotification).toHaveBeenCalledTimes(2);
  });
});
