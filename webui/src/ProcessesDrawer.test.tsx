import { App as AntdApp } from 'antd';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { ProcessesDrawer } from './ProcessesDrawer';
import type { GatewayBackend } from './gatewayBackend';
import type { BackgroundProcessInfo } from './types';

function proc(id: string, overrides: Partial<BackgroundProcessInfo> = {}): BackgroundProcessInfo {
  return {
    id,
    command: id === 'p1' ? 'pnpm dev --host 0.0.0.0' : 'tail -f app.log',
    status: 'running',
    pid: id === 'p1' ? 1111 : 2222,
    startedAt: '2026-01-01T00:00:00Z',
    exitCode: null,
    ...overrides,
  } as BackgroundProcessInfo;
}

function renderDrawer(selectedId: string | null, onSelect = vi.fn()) {
  const items = [proc('p1'), proc('p2')];
  const backend = {
    getProcessLog: vi.fn(async (_cid: string, id: string) => ({
      process: items.find((p) => p.id === id) ?? items[0]!,
      output: 'log line hello world',
      truncated: false,
    })),
    killProcess: vi.fn(async (_cid: string, id: string) => ({
      process: proc(id, { status: 'killed' }),
    })),
    writeProcess: vi.fn(async () => ({})),
    closeProcessStdin: vi.fn(async () => ({})),
  };
  render(
    <AntdApp>
      <ProcessesDrawer
        open
        onClose={vi.fn()}
        conversationId="conv-1"
        processes={items}
        runningCount={2}
        selectedId={selectedId}
        onSelect={onSelect}
        onRefresh={vi.fn(async () => undefined)}
        backend={backend as unknown as GatewayBackend}
      />
    </AntdApp>,
  );
  return { backend, onSelect };
}

describe('ProcessesDrawer list and detail views', () => {
  it('renders roster cards in list view and calls onSelect with clicked process id', () => {
    const { onSelect } = renderDrawer(null);
    const cards = document.querySelectorAll('.process-roster-card');
    expect(cards).toHaveLength(2);
    expect(screen.queryByRole('button', { name: /返回进程列表/ })).toBeNull();
    fireEvent.click(cards[1]!);
    expect(onSelect).toHaveBeenCalledWith('p2');
  });

  it('shows detail header, async logs and returns to list on back click', async () => {
    const { onSelect } = renderDrawer('p1');
    const back = screen.getByRole('button', { name: '返回进程列表' });
    expect(back).toBeTruthy();
    expect(screen.getByRole('button', { name: '刷新日志' })).toBeTruthy();
    await screen.findByText('log line hello world');
    expect(document.querySelector('.process-log-stage .process-log-output')).not.toBeNull();
    fireEvent.click(back);
    expect(onSelect).toHaveBeenCalledWith(null);
  });

  it('asks for confirmation before killing a process in detail view', async () => {
    const { backend } = renderDrawer('p1');
    await screen.findByText('log line hello world');
    fireEvent.click(screen.getByRole('button', { name: /终止进程/ }));
    await waitFor(() => expect(screen.getByText('将立即结束该进程树。')).toBeTruthy());
    expect(backend.killProcess).not.toHaveBeenCalled();
  });
});
