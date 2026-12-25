import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ConversationSidebar } from './ConversationSidebar';
import type { ConversationMeta, SearchHit } from './types';

function conversation(running: boolean, id = 'c1'): ConversationMeta {
  return {
    id,
    title: id === 'c1' ? 'Background conversation' : `Conversation ${id}`,
    model: 'model',
    createdAt: '2026-01-01T00:00:00Z',
    updatedAt: '2026-01-01T00:00:00Z',
    preview: 'working',
    running,
  };
}

function baseProps() {
  return {
    conversations: [conversation(false)],
    activeId: null as string | null,
    view: 'chat' as const,
    onSelectView: vi.fn(),
    onSelect: vi.fn(),
    onNew: vi.fn(),
    onMenu: vi.fn(),
    themeMode: 'light' as const,
    onThemeModeChange: vi.fn(),
    onLogout: vi.fn(),
    onSearch: vi.fn(async (): Promise<SearchHit[]> => []),
    onSelectSearchHit: vi.fn(),
    draftConversationIds: new Set<string>(),
    hasMore: false,
    loadingMore: false,
    onLoadMore: vi.fn(),
  };
}

function renderSidebar(item: ConversationMeta) {
  return render(<ConversationSidebar {...baseProps()} conversations={[item]} />);
}

describe('ConversationSidebar running mark', () => {
  it('removes the blue running mark when the conversation becomes idle', () => {
    const { container, rerender } = renderSidebar(conversation(true));
    expect(container.querySelector('.conv-running-mark')).not.toBeNull();

    rerender(<ConversationSidebar {...baseProps()} conversations={[conversation(false)]} />);
    expect(container.querySelector('.conv-running-mark')).toBeNull();
  });
});

describe('ConversationSidebar navigation, theme cycle and selection', () => {
  it('renders a three-state space group with exactly one active item', () => {
    const onSelectView = vi.fn();
    const onClose = vi.fn();
    const { container, rerender } = render(
      <ConversationSidebar {...baseProps()} onSelectView={onSelectView} onClose={onClose} />,
    );

    const group = screen.getByRole('group', { name: '空间切换' });
    const items = within(group).getAllByRole('button');
    expect(items.map((el) => el.textContent)).toEqual(['会话', expect.stringContaining('计划任务'), '设置']);
    expect(group.querySelectorAll('.sidebar-nav-item.is-active')).toHaveLength(1);
    expect(container.querySelector('.ant-segmented')).toBeNull();

    fireEvent.click(within(group).getByRole('button', { name: '设置' }));
    expect(onSelectView).toHaveBeenCalledWith('settings');
    expect(onClose).toHaveBeenCalled();

    rerender(<ConversationSidebar {...baseProps()} view="settings" onSelectView={onSelectView} />);
    expect(group.querySelectorAll('.sidebar-nav-item.is-active')).toHaveLength(1);
    const settingsBtn = within(group).getByRole('button', { name: '设置' });
    expect(settingsBtn.getAttribute('aria-current')).toBe('page');
    expect(settingsBtn.classList.contains('is-active')).toBe(true);
    expect(within(group).getByRole('button', { name: '会话' }).getAttribute('aria-current')).toBeNull();
    // No footer settings button anymore.
    expect(document.querySelector('.sidebar-foot')?.textContent ?? '').not.toContain('设置');
    expect(container.querySelector('.theme-mode-group')).toBeNull();
  });

  it('cycles theme light -> dark -> system -> light from the single footer button', () => {
    const onThemeModeChange = vi.fn();
    const { rerender } = render(
      <ConversationSidebar {...baseProps()} themeMode="light" onThemeModeChange={onThemeModeChange} />,
    );
    const btn = screen.getByRole('button', { name: '主题：浅色（点击切换）' });
    fireEvent.click(btn);
    expect(onThemeModeChange).toHaveBeenLastCalledWith('dark');

    rerender(<ConversationSidebar {...baseProps()} themeMode="dark" onThemeModeChange={onThemeModeChange} />);
    fireEvent.click(screen.getByRole('button', { name: '主题：深色（点击切换）' }));
    expect(onThemeModeChange).toHaveBeenLastCalledWith('system');

    rerender(<ConversationSidebar {...baseProps()} themeMode="system" onThemeModeChange={onThemeModeChange} />);
    fireEvent.click(screen.getByRole('button', { name: '主题：跟随系统（点击切换）' }));
    expect(onThemeModeChange).toHaveBeenLastCalledWith('light');
    expect(onThemeModeChange).toHaveBeenCalledTimes(3);
  });

  it('only highlights the active conversation row in chat view', () => {
    const { container, rerender } = render(
      <ConversationSidebar {...baseProps()} activeId="c1" view="chat" />,
    );
    expect(container.querySelector('.conv-row.is-active')).not.toBeNull();
    expect(container.querySelector('.conv-row-main')?.getAttribute('aria-current')).toBe('true');

    rerender(<ConversationSidebar {...baseProps()} activeId="c1" view="settings" />);
    expect(container.querySelector('.conv-row.is-active')).toBeNull();
    expect(container.querySelector('.conv-row-main')?.getAttribute('aria-current')).toBeNull();

    rerender(<ConversationSidebar {...baseProps()} activeId="c1" view="cron" />);
    expect(container.querySelector('.conv-row.is-active')).toBeNull();
  });

  it('keeps the create button available in loading, error, empty and search states', () => {
    const { container, rerender } = render(
      <ConversationSidebar {...baseProps()} conversations={[]} loading />,
    );
    expect(container.querySelector('.conv-create-btn')).not.toBeNull();

    rerender(<ConversationSidebar {...baseProps()} conversations={[]} loading={false} error="network" />);
    expect(container.querySelector('.conv-create-btn')).not.toBeNull();

    rerender(<ConversationSidebar {...baseProps()} conversations={[]} loading={false} />);
    expect(container.querySelector('.conv-create-btn')).not.toBeNull();

    fireEvent.change(screen.getByLabelText('搜索会话与消息'), { target: { value: 'abc' } });
    expect(container.querySelector('.conv-create-btn')).not.toBeNull();
  });
});

describe('ConversationSidebar search interactions', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  const hit: SearchHit = {
    sessionId: 'c2',
    messageId: 'm1',
    conversationTitle: 'Matched conv',
    role: 'user',
    snippet: 'hello match',
  } as SearchHit;

  it('keeps previous results while refreshing, preserves query on hit click, and clears on Escape without bubbling', async () => {
    let resolveSecond: ((hits: SearchHit[]) => void) | undefined;
    const onSearch = vi
      .fn()
      .mockResolvedValueOnce([hit])
      .mockImplementationOnce(
        () =>
          new Promise<SearchHit[]>((resolve) => {
            resolveSecond = resolve;
          }),
      );
    const onSelectSearchHit = vi.fn();
    const { container } = render(
      <ConversationSidebar {...baseProps()} onSearch={onSearch} onSelectSearchHit={onSelectSearchHit} />,
    );

    const input = screen.getByLabelText('搜索会话与消息');
    fireEvent.change(input, { target: { value: 'hello' } });
    await waitFor(() => expect(screen.queryByText('hello match')).not.toBeNull(), { timeout: 2000 });

    // Trigger a second search; existing hits should stay visible in a dimmed, non-interactive list.
    fireEvent.change(input, { target: { value: 'hello world' } });
    await waitFor(() => expect(container.querySelector('.search-results.is-refreshing')).not.toBeNull(), {
      timeout: 2000,
    });
    expect(screen.queryByText('hello match')).not.toBeNull();
    expect(screen.queryByText('搜索中…')).toBeNull();

    // Resolve refresh, then click a hit: query is kept.
    await act(async () => {
      resolveSecond?.([hit]);
    });
    fireEvent.click(screen.getByRole('button', { name: /Matched conv/ }));
    expect(onSelectSearchHit).toHaveBeenCalledWith(hit);
    expect((input as HTMLInputElement).value).toBe('hello world');
    expect(screen.queryByText('hello match')).not.toBeNull();

    // Escape clears search and stops propagation (so a parent drawer does not close).
    const parentKeyDown = vi.fn();
    document.addEventListener('keydown', parentKeyDown);
    fireEvent.keyDown(input, { key: 'Escape' });
    document.removeEventListener('keydown', parentKeyDown);
    expect((input as HTMLInputElement).value).toBe('');
    expect(parentKeyDown).not.toHaveBeenCalled();
  });
});
