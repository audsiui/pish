import { App as AntdApp } from 'antd';
import { fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ProcessStrip } from './ProcessStrip';
import { SubagentStrip } from './SubagentStrip';
import type { BackgroundProcessInfo, SubagentInfo } from './types';

function subagent(
  id: string,
  status: string,
  options: { live?: boolean } = {},
): SubagentInfo {
  return {
    subagentId: id,
    delegationId: 'delegation',
    parentSessionId: 'parent',
    childSessionId: `child-${id}`,
    taskIndex: 0,
    goal: `Goal ${id}`,
    status,
    delegationStatus: 'running',
    createdAt: '2026-01-01T00:00:00Z',
    updatedAt: '2026-01-01T00:00:00Z',
    model: 'model',
    live: options.live
      ? {
          runningSeconds: 12,
          toolCount: 1,
          lastTool: 'read_file',
          lastToolPreview: '',
          lastText: '',
          requests: 1,
          iteration: 1,
          maxIterations: 4,
          contextTokens: 100,
          model: 'model',
          promptTokens: 10,
          completionTokens: 5,
          cachedTokens: 0,
          estimatedCostUsd: 0,
        }
      : null,
  };
}

function processInfo(id: string, status: string): BackgroundProcessInfo {
  return {
    id,
    command: `echo ${id}`,
    status,
    startedAt: '2026-01-01T00:00:00Z',
  };
}

function renderSubagents(
  subagents: SubagentInfo[],
  options: { conversationId?: string | null } = {},
) {
  const props = {
    conversationId: options.conversationId ?? 'c1',
    subagents,
    onOpenAll: vi.fn(),
    onSelect: vi.fn(),
  };
  const view = render(
    <AntdApp>
      <SubagentStrip {...props} />
    </AntdApp>,
  );
  return {
    ...view,
    props,
    rerenderWith: (next: SubagentInfo[], conversationId = props.conversationId) =>
      view.rerender(
        <AntdApp>
          <SubagentStrip {...props} conversationId={conversationId} subagents={next} />
        </AntdApp>,
      ),
  };
}

function renderProcesses(
  processes: BackgroundProcessInfo[],
  conversationId: string | null = 'c1',
) {
  const props = {
    conversationId,
    processes,
    onOpenAll: vi.fn(),
    onSelect: vi.fn(),
  };
  const view = render(
    <AntdApp>
      <ProcessStrip {...props} />
    </AntdApp>,
  );
  return {
    ...view,
    props,
    rerenderWith: (next: BackgroundProcessInfo[]) =>
      view.rerender(
        <AntdApp>
          <ProcessStrip {...props} processes={next} />
        </AntdApp>,
      ),
  };
}

afterEach(() => {
  window.localStorage.clear();
});

describe('SubagentStrip', () => {
  it('ignores terminal rows even when they still carry live data and collapses by default', () => {
    const { rerenderWith } = renderSubagents([
      subagent('done', 'completed', { live: true }),
      subagent('live', 'running', { live: true }),
    ]);
    expect(screen.getByText('子代理运行中')).toBeTruthy();
    expect(screen.getByText('1')).toBeTruthy();
    expect(screen.queryByText('Goal live')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: '展开子代理列表' }));
    expect(screen.getByText('Goal live')).toBeTruthy();
    expect(screen.queryByText('Goal done')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: '收起子代理列表' }));
    expect(screen.queryByText('Goal live')).toBeNull();

    // Only terminal rows remain: the strip disappears entirely.
    rerenderWith([subagent('done', 'completed', { live: true })]);
    expect(screen.queryByText('子代理运行中')).toBeNull();
  });

  it('remembers collapse and dismiss per conversation and re-shows on new active ids', () => {
    const { props, unmount } = renderSubagents([subagent('a', 'running')]);
    fireEvent.click(screen.getByRole('button', { name: '展开子代理列表' }));
    expect(screen.getByText('Goal a')).toBeTruthy();
    unmount();

    const again = renderSubagents([subagent('a', 'running')], { conversationId: 'c1' });
    expect(screen.getByText('Goal a')).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: '关闭子代理悬浮条' }));
    expect(screen.queryByText('子代理运行中')).toBeNull();
    expect(props.onOpenAll).not.toHaveBeenCalled();

    // Dismissal is remembered for the same active set.
    again.unmount();
    const persisted = renderSubagents([subagent('a', 'running')], { conversationId: 'c1' });
    expect(screen.queryByText('子代理运行中')).toBeNull();

    // A new active id (same count) brings the reminder back.
    persisted.rerenderWith([subagent('b', 'running')]);
    expect(screen.getByText('子代理运行中')).toBeTruthy();

    // Another conversation keeps its own (not dismissed) state.
    persisted.unmount();
    renderSubagents([subagent('a', 'running')], { conversationId: 'c2' });
    expect(screen.getByText('子代理运行中')).toBeTruthy();
  });

  it('re-shows on remount when a new active id arrives and tolerates blocked storage', () => {
    const first = renderSubagents([subagent('a', 'running')], { conversationId: 'c1' });
    fireEvent.click(screen.getByRole('button', { name: '关闭子代理悬浮条' }));
    expect(screen.queryByText('子代理运行中')).toBeNull();
    expect(window.localStorage.getItem('pish:subagent-strip:dismissed:c1')).not.toBeNull();
    first.unmount();

    // Remounting with the same id stays dismissed, but a brand new id reappears
    // and clears the stale dismissed snapshot.
    const same = renderSubagents([subagent('a', 'running')], { conversationId: 'c1' });
    expect(screen.queryByText('子代理运行中')).toBeNull();
    same.unmount();
    const fresh = renderSubagents([subagent('b', 'running')], { conversationId: 'c1' });
    expect(screen.getByText('子代理运行中')).toBeTruthy();
    expect(window.localStorage.getItem('pish:subagent-strip:dismissed:c1')).toBeNull();
    fresh.unmount();

    const getItem = vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('storage blocked');
    });
    const setItem = vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('storage blocked');
    });
    const removeItem = vi.spyOn(Storage.prototype, 'removeItem').mockImplementation(() => {
      throw new Error('storage blocked');
    });
    try {
      renderSubagents([subagent('c', 'running')], { conversationId: 'c3' });
      expect(screen.getByText('子代理运行中')).toBeTruthy();
      fireEvent.click(screen.getByRole('button', { name: '展开子代理列表' }));
      expect(screen.getByText('Goal c')).toBeTruthy();
      fireEvent.click(screen.getByRole('button', { name: '关闭子代理悬浮条' }));
      expect(screen.queryByText('子代理运行中')).toBeNull();
    } finally {
      getItem.mockRestore();
      setItem.mockRestore();
      removeItem.mockRestore();
    }
  });

  it('keeps a stored dismissed snapshot when mounted with no active ids', () => {
    window.localStorage.setItem(
      'pish:subagent-strip:dismissed:c1',
      JSON.stringify({ ids: ['a'], count: 1 }),
    );
    const view = renderSubagents([], { conversationId: 'c1' });
    expect(window.localStorage.getItem('pish:subagent-strip:dismissed:c1')).not.toBeNull();
    view.unmount();
  });

  it('does not clear the destination conversation dismissal on an in-place switch', () => {
    window.localStorage.setItem(
      'pish:subagent-strip:dismissed:c2',
      JSON.stringify({ ids: ['b'], count: 1 }),
    );
    const view = renderSubagents([subagent('a', 'running')], { conversationId: 'c1' });
    view.rerenderWith([subagent('b', 'running')], 'c2');
    expect(window.localStorage.getItem('pish:subagent-strip:dismissed:c2')).not.toBeNull();
    expect(screen.queryByText('子代理运行中')).toBeNull();

    // A new id in the destination conversation still brings it back.
    view.rerenderWith([subagent('c', 'running')], 'c2');
    expect(screen.getByText('子代理运行中')).toBeTruthy();
    expect(window.localStorage.getItem('pish:subagent-strip:dismissed:c2')).toBeNull();
  });

  it('passes view-all and selection actions through', () => {
    const { props } = renderSubagents([subagent('a', 'running')]);
    fireEvent.click(screen.getByRole('button', { name: /查看全部/ }));
    expect(props.onOpenAll).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole('button', { name: '展开子代理列表' }));
    fireEvent.click(screen.getByRole('button', { name: '切换到子代理：Goal a' }));
    expect(props.onSelect).toHaveBeenCalledTimes(1);
  });
});

describe('ProcessStrip', () => {
  it('filters by status, collapses by default and re-shows on new process ids', () => {
    const { unmount } = renderProcesses([
      processInfo('p-done', 'exited'),
      processInfo('p-live', 'running'),
    ]);
    expect(screen.getByText('后台终端运行中')).toBeTruthy();
    expect(screen.queryByText('echo p-live')).toBeNull();
    expect(screen.queryByText('echo p-done')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: '展开后台终端列表' }));
    expect(screen.getByText('echo p-live')).toBeTruthy();
    expect(screen.queryByText('echo p-done')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: '关闭后台终端悬浮条' }));
    expect(screen.queryByText('后台终端运行中')).toBeNull();
    unmount();

    const persisted = renderProcesses([
      processInfo('p-done', 'exited'),
      processInfo('p-live', 'running'),
    ]);
    expect(screen.queryByText('后台终端运行中')).toBeNull();

    // Running count growing (a second running process) re-shows the strip.
    persisted.rerenderWith([
      processInfo('p-done', 'exited'),
      processInfo('p-live', 'running'),
      processInfo('p-live-2', 'running'),
    ]);
    expect(screen.getByText('后台终端运行中')).toBeTruthy();
    expect(screen.getByText('2')).toBeTruthy();
    persisted.unmount();
  });

  it('clears a stale dismissed snapshot on mount when a new id appears', () => {
    const first = renderProcesses([processInfo('p-a', 'running')]);
    fireEvent.click(screen.getByRole('button', { name: '关闭后台终端悬浮条' }));
    first.unmount();

    renderProcesses([processInfo('p-b', 'running')]);
    expect(screen.getByText('后台终端运行中')).toBeTruthy();
    expect(window.localStorage.getItem('pish:process-strip:dismissed:c1')).toBeNull();
  });
});
