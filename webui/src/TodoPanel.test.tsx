import { App as AntdApp } from 'antd';
import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { TodoPanel } from './TodoPanel';
import type { TodoInfo } from './types';

function todo(id: string, status: string): TodoInfo {
  return { id, content: `任务 ${id}`, status };
}

function renderPanel(todos: TodoInfo[], running: boolean) {
  return render(
    <AntdApp>
      <TodoPanel todos={todos} running={running} />
    </AntdApp>,
  );
}

function rerenderPanel(
  view: ReturnType<typeof render>,
  todos: TodoInfo[],
  running: boolean,
) {
  view.rerender(
    <AntdApp>
      <TodoPanel todos={todos} running={running} />
    </AntdApp>,
  );
}

describe('TodoPanel', () => {
  it('does not keep an all-completed checklist pinned once the conversation is idle', () => {
    const { container } = renderPanel([todo('1', 'completed'), todo('2', 'completed')], false);
    expect(container.querySelector('.todo-panel')).toBeNull();
    expect(screen.queryByText('任务清单')).toBeNull();
  });

  it('does not re-show a persisted all-completed checklist during a new running turn', () => {
    const { container } = renderPanel([todo('1', 'completed')], true);
    expect(container.querySelector('.todo-panel')).toBeNull();
    expect(screen.queryByText('任务清单')).toBeNull();
    expect(screen.queryByText('执行中')).toBeNull();
  });

  it('starts collapsed for an incomplete historical checklist when idle and can be expanded', () => {
    renderPanel([todo('1', 'pending'), todo('2', 'in_progress')], false);
    expect(screen.getByText('任务清单')).toBeTruthy();
    expect(screen.getByText('0/2')).toBeTruthy();
    expect(screen.getByRole('button', { name: '展开任务清单' })).toBeTruthy();
    expect(screen.queryByText('任务 1')).toBeNull();

    fireEvent.click(screen.getByRole('button', { name: '展开任务清单' }));
    expect(screen.getByText('任务 1')).toBeTruthy();
    expect(screen.getAllByText('任务 2').length).toBeGreaterThan(0);

    fireEvent.click(screen.getByRole('button', { name: '收起任务清单' }));
    expect(screen.queryByText('任务 1')).toBeNull();
  });

  it('expands an incomplete checklist by default while running and syncs collapse with running state', () => {
    const view = renderPanel([todo('1', 'pending'), todo('2', 'in_progress')], true);
    expect(screen.getByText('执行中')).toBeTruthy();
    expect(screen.getByText('任务 1')).toBeTruthy();
    expect(screen.getByRole('button', { name: '收起任务清单' })).toBeTruthy();

    rerenderPanel(view, [todo('1', 'pending'), todo('2', 'in_progress')], false);
    expect(screen.getByRole('button', { name: '展开任务清单' })).toBeTruthy();
    expect(screen.queryByText('任务 1')).toBeNull();

    rerenderPanel(view, [todo('1', 'pending'), todo('2', 'in_progress')], true);
    expect(screen.getByRole('button', { name: '收起任务清单' })).toBeTruthy();
    expect(screen.getByText('任务 1')).toBeTruthy();
  });

  it('keeps a manual collapse when running flips for the same checklist', () => {
    const view = renderPanel([todo('1', 'pending'), todo('2', 'in_progress')], true);
    fireEvent.click(screen.getByRole('button', { name: '收起任务清单' }));
    expect(screen.queryByText('任务 1')).toBeNull();

    rerenderPanel(view, [todo('1', 'pending'), todo('2', 'in_progress')], false);
    rerenderPanel(view, [todo('1', 'pending'), todo('2', 'in_progress')], true);
    expect(screen.getByRole('button', { name: '展开任务清单' })).toBeTruthy();
    expect(screen.queryByText('任务 1')).toBeNull();
  });

  it('treats a cancelled-only checklist as empty', () => {
    const { container } = renderPanel([todo('1', 'cancelled')], false);
    expect(container.querySelector('.todo-panel')).toBeNull();
  });
});

describe('TodoPanel header/list deduplication', () => {
  it('shows active content once per state and drops the redundant trailing tag', () => {
    renderPanel([todo('1', 'pending'), todo('2', 'in_progress')], false);
    expect(screen.getAllByText('任务 2')).toHaveLength(1);
    fireEvent.click(screen.getByRole('button', { name: '展开任务清单' }));
    expect(screen.getAllByText('任务 2')).toHaveLength(1);
    expect(screen.queryByText('进行中', { selector: '.ant-tag' })).toBeNull();
  });
});
