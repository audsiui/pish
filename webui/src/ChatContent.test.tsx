import { App as AntdApp } from 'antd';
import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { ChatContent } from './ChatContent';
import type { GatewayBackend } from './gatewayBackend';
import type { SettingsSection } from './SettingsPage';
import type { ConversationDetail, PendingClarify } from './types';

vi.mock('./ChatBubbles', () => ({
  ChatBubbles: () => <div data-testid="bubbles" />,
}));

vi.mock('./TodoPanel', () => ({
  TodoPanel: () => <div data-testid="todo-panel" />,
}));

function pending(overrides: Partial<PendingClarify> = {}): PendingClarify {
  return {
    clarifyId: 'clarify-1',
    question: '  Which   option\n should I use?  ',
    ...overrides,
  } as PendingClarify;
}

function makeProps(
  options: {
    activeId?: string | null;
    pendingClarify?: PendingClarify | null;
    onScrollToClarify?: (id: string) => void;
  } = {},
) {
  const activeId = options.activeId === undefined ? 'c1' : options.activeId;
  const detail = {
    meta: { id: activeId ?? 'c1', title: 'Chat', model: 'm' },
    messages: [{ id: 'm1', role: 'user', text: 'hi', at: '2026-01-01T00:00:00Z' }],
    running: false,
    paused: false,
    queue: [],
    steers: [],
    todos: [],
    pendingClarify: options.pendingClarify ?? null,
  } as unknown as ConversationDetail;
  return {
    view: 'chat' as const,
    viewPaneKey: `chat:${activeId ?? 'none'}`,
    backend: {} as GatewayBackend,
    settingsSection: 'general' as SettingsSection,
    onSettingsSectionChange: vi.fn(),
    pendingCronRunId: null,
    onCronRunConsumed: vi.fn(),
    onRefreshNotifications: vi.fn(),
    onOpenChatView: vi.fn(),
    onCronError: vi.fn(),
    viewingSubagent: false,
    activeId,
    selectedSubagentId: null,
    subagentDetail: null,
    subagentLoading: false,
    subagentError: null,
    subagentHistoryLoading: false,
    onSubagentBack: vi.fn(),
    onOpenSubagents: vi.fn(),
    onSubagentRetry: vi.fn(),
    onLoadOlderSubagent: vi.fn(),
    booted: true,
    activeDetailError: null,
    detail,
    onRetryDetail: vi.fn(),
    onNewConversation: vi.fn(),
    onSendPrompt: vi.fn(),
    bubbleRole: {} as never,
    onClarifyAnswer: vi.fn(async () => undefined),
    canMutateMessages: false,
    onRewind: vi.fn(),
    onRetry: vi.fn(),
    hasMore: false,
    loadingHistory: false,
    onLoadOlder: vi.fn(),
    pendingClarify: options.pendingClarify ?? null,
    onScrollToClarify: options.onScrollToClarify ?? vi.fn(),
  };
}

describe('ChatContent clarify jump banner', () => {
  it('shows a one-line normalized summary and scrolls to the clarify card', () => {
    const onScrollToClarify = vi.fn();
    const { container } = render(
      <AntdApp>
        <ChatContent {...makeProps({ pendingClarify: pending(), onScrollToClarify })} />
      </AntdApp>,
    );
    expect(screen.getByText('有待回答的问题')).toBeTruthy();
    expect(container.querySelector('.clarify-jump-summary')?.textContent).toBe(
      'Which option should I use?',
    );
    expect(container.querySelector('.clarify-jump-banner .ant-alert-description')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: '前往回答' }));
    expect(onScrollToClarify).toHaveBeenCalledWith('clarify-1');
  });

  it('remembers dismissal per clarify id and active conversation', () => {
    const initial = makeProps({ pendingClarify: pending() });
    const view = render(
      <AntdApp>
        <ChatContent {...initial} />
      </AntdApp>,
    );
    fireEvent.click(screen.getByRole('button', { name: '关闭待回答问题提示' }));
    expect(screen.queryByText('有待回答的问题')).toBeNull();

    // Same clarify id in the same conversation stays hidden.
    view.rerender(
      <AntdApp>
        <ChatContent {...makeProps({ pendingClarify: pending() })} />
      </AntdApp>,
    );
    expect(screen.queryByText('有待回答的问题')).toBeNull();

    // A new clarify id appears again.
    view.rerender(
      <AntdApp>
        <ChatContent
          {...makeProps({
            pendingClarify: pending({ clarifyId: 'clarify-2', question: 'New question?' }),
          })}
        />
      </AntdApp>,
    );
    expect(screen.getByText('有待回答的问题')).toBeTruthy();
    expect(view.container.querySelector('.clarify-jump-summary')?.textContent).toBe(
      'New question?',
    );

    // Switching conversations isolates the dismissed state.
    fireEvent.click(screen.getByRole('button', { name: '关闭待回答问题提示' }));
    expect(screen.queryByText('有待回答的问题')).toBeNull();
    view.rerender(
      <AntdApp>
        <ChatContent
          {...makeProps({
            activeId: 'c2',
            pendingClarify: pending({ clarifyId: 'clarify-2', question: 'New question?' }),
          })}
        />
      </AntdApp>,
    );
    expect(screen.getByText('有待回答的问题')).toBeTruthy();
  });
});
