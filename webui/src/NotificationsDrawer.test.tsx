import { App as AntdApp } from 'antd';
import { fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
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
  it('opens once from the title button via keyboard without nested card handlers', async () => {
    const user = userEvent.setup();
    const { onOpenNotification } = renderDrawer();
    const titleButton = screen.getByRole('button', { name: 'Task finished' });
    expect(titleButton.tagName).toBe('BUTTON');
    const card = titleButton.closest('.ant-card');
    expect(card).toBeTruthy();
    expect(card?.getAttribute('role')).toBeNull();
    expect(card?.getAttribute('tabindex')).toBeNull();

    titleButton.focus();
    await user.keyboard('{Enter}');
    expect(onOpenNotification).toHaveBeenCalledTimes(1);
    expect(onOpenNotification.mock.calls[0]?.[0]).toMatchObject({ id: 'n1' });
    await user.keyboard(' ');
    expect(onOpenNotification).toHaveBeenCalledTimes(2);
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
