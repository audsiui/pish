import { render } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { ConversationSidebar } from './ConversationSidebar';
import type { ConversationMeta } from './types';

function conversation(running: boolean): ConversationMeta {
  return {
    id: 'c1',
    title: 'Background conversation',
    model: 'model',
    createdAt: '2026-01-01T00:00:00Z',
    updatedAt: '2026-01-01T00:00:00Z',
    preview: 'working',
    running,
  };
}

function renderSidebar(item: ConversationMeta) {
  return render(
    <ConversationSidebar
      conversations={[item]}
      activeId={null}
      view="chat"
      onSelectView={vi.fn()}
      onSelect={vi.fn()}
      onNew={vi.fn()}
      onMenu={vi.fn()}
      themeMode="light"
      onThemeModeChange={vi.fn()}
      onLogout={vi.fn()}
      onSearch={vi.fn(async () => [])}
      onSelectSearchHit={vi.fn()}
      draftConversationIds={new Set()}
      hasMore={false}
      loadingMore={false}
      onLoadMore={vi.fn()}
    />,
  );
}

describe('ConversationSidebar running mark', () => {
  it('removes the blue running mark when the conversation becomes idle', () => {
    const { container, rerender } = renderSidebar(conversation(true));
    expect(container.querySelector('.conv-running-mark')).not.toBeNull();

    rerender(
      <ConversationSidebar
        conversations={[conversation(false)]}
        activeId={null}
        view="chat"
        onSelectView={vi.fn()}
        onSelect={vi.fn()}
        onNew={vi.fn()}
        onMenu={vi.fn()}
        themeMode="light"
        onThemeModeChange={vi.fn()}
        onLogout={vi.fn()}
        onSearch={vi.fn(async () => [])}
        onSelectSearchHit={vi.fn()}
        draftConversationIds={new Set()}
        hasMore={false}
        loadingMore={false}
        onLoadMore={vi.fn()}
      />,
    );
    expect(container.querySelector('.conv-running-mark')).toBeNull();
  });
});
