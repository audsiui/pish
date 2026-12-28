import { App as AntdApp } from 'antd';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { AssistantTurn } from './AssistantTurn';
import type { AssistantMessage, ClarifyPart, ReasoningPart, ToolPart } from './types';

vi.mock('./Markdown', () => ({
  Markdown: ({ text }: { text: string }) =>
    text.includes('[link]') ? <a href="#preview-link">link</a> : <span>{text}</span>,
}));

function clarifyPart(overrides: Partial<ClarifyPart> = {}): ClarifyPart {
  return {
    kind: 'clarify',
    clarifyId: 'clarify-1',
    question: 'Pick one option',
    multiSelect: false,
    index: 1,
    total: 1,
    state: 'pending',
    selected: [],
    choices: [{ label: 'Option A' }, { label: 'Option B' }],
    ...overrides,
  };
}

function messageWith(part: AssistantMessage['parts'][number]): AssistantMessage {
  return {
    id: 'a1',
    role: 'assistant',
    state: 'completed',
    at: '2026-01-01T00:00:00Z',
    parts: [part],
  };
}

function renderTurn(
  message: AssistantMessage,
  onAnswer: (id: string, values: string[]) => Promise<void> = vi.fn(async () => undefined),
  readOnly = false,
) {
  return {
    onAnswer,
    ...render(
      <AntdApp>
        <AssistantTurn message={message} onClarifyAnswer={onAnswer} readOnly={readOnly} />
      </AntdApp>,
    ),
  };
}

describe('ClarifyCard', () => {
  it('shows a non-interactive readonly transcript for historical questions', () => {
    renderTurn(messageWith(clarifyPart()), vi.fn(), true);
    expect(screen.getByText('历史待回答（只读）')).toBeTruthy();
    expect(screen.getByText('Pick one option')).toBeTruthy();
    expect(screen.getByText('Option A')).toBeTruthy();
    expect(screen.queryAllByRole('radio')).toHaveLength(0);
    expect(screen.queryByRole('button', { name: '提交所选' })).toBeNull();
    expect(screen.queryByRole('button', { name: '跳过' })).toBeNull();
  });

  it('keeps the selected option and retries the same answer after a failure', async () => {
    const onAnswer = vi
      .fn<(id: string, values: string[]) => Promise<void>>()
      .mockRejectedValueOnce(new Error('network down'))
      .mockResolvedValueOnce(undefined);
    const view = renderTurn(messageWith(clarifyPart()), onAnswer);
    const scrollArea = view.container.querySelector<HTMLElement>('.clarify-card-scroll');
    expect(scrollArea).toBeTruthy();
    scrollArea!.scrollTop = 120;

    const radios = screen.getAllByRole('radio');
    fireEvent.click(radios[0]!);
    fireEvent.click(screen.getByRole('button', { name: '提交所选' }));

    await waitFor(() => expect(onAnswer).toHaveBeenCalledTimes(1));
    expect(onAnswer).toHaveBeenLastCalledWith('clarify-1', ['Option A']);
    await waitFor(() => expect(screen.getByText('提交回答失败')).toBeTruthy());
    expect(screen.getByText('network down')).toBeTruthy();
    // The scroll area jumps back to the error Alert at the top.
    expect(scrollArea!.scrollTop).toBe(0);
    // Selection stays on Option A and the failed request can be retried.
    expect((screen.getAllByRole('radio')[0] as HTMLInputElement).checked).toBe(true);

    const retryButton = screen
      .getAllByRole('button')
      .find((button) => button.textContent?.replace(/\s+/g, '') === '重试');
    expect(retryButton).toBeTruthy();
    fireEvent.click(retryButton!);
    await waitFor(() => expect(onAnswer).toHaveBeenCalledTimes(2));
    expect(onAnswer).toHaveBeenLastCalledWith('clarify-1', ['Option A']);
    await waitFor(() => expect(screen.queryByText('提交回答失败')).toBeNull());
  });

  it('selects an option by clicking anywhere on the non-interactive row with a visible selected state', async () => {
    const onAnswer = vi.fn(async () => undefined);
    renderTurn(
      messageWith(
        clarifyPart({
          choices: [
            { label: 'Option A', description: 'Details A' },
            { label: 'Option B', description: 'Details B' },
          ],
        }),
      ),
      onAnswer,
    );

    const row = screen.getByText('Option A').closest('.clarify-choice');
    expect(row).toBeTruthy();
    expect(row!.className).not.toContain('is-selected');

    fireEvent.click(row!);
    expect(row!.className).toContain('is-selected');
    expect((screen.getAllByRole('radio')[0] as HTMLInputElement).checked).toBe(true);

    fireEvent.click(screen.getByRole('button', { name: '提交所选' }));
    await waitFor(() => expect(onAnswer).toHaveBeenCalledWith('clarify-1', ['Option A']));
  });

  it('toggles multi-select rows once per click without double-firing from the checkbox', async () => {
    const onAnswer = vi.fn(async () => undefined);
    renderTurn(
      messageWith(clarifyPart({ multiSelect: true })),
      onAnswer,
    );

    const row = screen.getByText('Option A').closest('.clarify-choice');
    expect(row).toBeTruthy();
    fireEvent.click(row!);
    expect(row!.className).toContain('is-selected');
    expect((screen.getAllByRole('checkbox')[0] as HTMLInputElement).checked).toBe(true);

    // Clicking the real checkbox label area toggles exactly once (row handler ignores the control).
    const label = screen.getAllByRole('checkbox')[0]!.closest('label');
    expect(label).toBeTruthy();
    fireEvent.click(label!);
    expect((screen.getAllByRole('checkbox')[0] as HTMLInputElement).checked).toBe(false);
    expect(row!.className).not.toContain('is-selected');

    // Clicking the control input also toggles once, then the label restores it.
    fireEvent.click(screen.getAllByRole('checkbox')[0]!);
    expect((screen.getAllByRole('checkbox')[0] as HTMLInputElement).checked).toBe(true);
    fireEvent.click(label!);
    expect((screen.getAllByRole('checkbox')[0] as HTMLInputElement).checked).toBe(false);

    fireEvent.click(screen.getByText('Option B').closest('.clarify-choice')!);
    fireEvent.click(screen.getByRole('button', { name: /提交所选/ }));
    await waitFor(() => expect(onAnswer).toHaveBeenCalledWith('clarify-1', ['Option B']));
  });

  it('leaves interactive markdown links clickable without selecting the whole row', () => {
    renderTurn(
      messageWith(
        clarifyPart({
          choices: [{ label: 'Option A', preview: '[link]' }, { label: 'Option B' }],
        }),
      ),
    );
    const link = screen.getByRole('link', { name: 'link' });
    const row = link.closest('.clarify-choice');
    expect(row).toBeTruthy();
    fireEvent.click(link);
    expect(row!.className).not.toContain('is-selected');
  });

  it('shows settled answers as read-only without submission controls', () => {
    renderTurn(
      messageWith(
        clarifyPart({
          state: 'settled',
          reason: 'answered',
          detail: 'Option A',
        }),
      ),
    );
    expect(screen.getByText('已回答：Option A')).toBeTruthy();
    expect(screen.queryAllByRole('radio')).toHaveLength(0);
    expect(screen.queryByRole('button', { name: '提交所选' })).toBeNull();
    expect(screen.queryByRole('button', { name: '跳过' })).toBeNull();
  });
});

function toolPart(callId: string, overrides: Partial<ToolPart> = {}): ToolPart {
  return {
    kind: 'tool',
    callId,
    name: 'terminal',
    arguments: '{"command":"echo hi"}',
    status: 'error',
    index: 1,
    total: 2,
    output: { text: `failure from ${callId}`, truncated: false, totalChars: 20 },
    ...overrides,
  } as ToolPart;
}

describe('ToolCard expansion and header', () => {
  it('renders the argument summary inside the antd 6 collapse title', () => {
    const { container } = renderTurn({
      ...messageWith(toolPart('summary')),
      state: 'completed',
    });
    const header = container.querySelector('.tool-card .ant-collapse-header');
    const title = header?.querySelector('.ant-collapse-title');
    expect(header).toBeTruthy();
    expect(title).toBeTruthy();
    expect(title?.parentElement).toBe(header);
    expect(title?.querySelector('.tool-card-summary')?.textContent).toBe('echo hi');
    expect(container.querySelector('.ant-collapse-header-text')).toBeNull();
  });

  it('renders the antd 6 collapse panel and body classes styled by the tool card', () => {
    const { container } = renderTurn({
      ...messageWith(toolPart('collapse')),
      state: 'completed',
    });
    const item = container.querySelector('.tool-card .ant-collapse-item-active');
    expect(item?.querySelector('.ant-collapse-panel-active')).toBeTruthy();
    expect(item?.querySelector('.ant-collapse-body')).toBeTruthy();
    expect(container.querySelector('.ant-collapse-content-box')).toBeNull();
  });

  it('auto-expands only the last failed tool while keeping manual toggles working', () => {
    const message: AssistantMessage = {
      ...messageWith(toolPart('t1')),
      parts: [toolPart('t1'), toolPart('t2')],
    };
    const { container } = renderTurn(message);
    const items = Array.from(container.querySelectorAll('.tool-card .ant-collapse-item'));
    expect(items).toHaveLength(2);
    expect(items[0]!.classList.contains('ant-collapse-item-active')).toBe(false);
    expect(items[1]!.classList.contains('ant-collapse-item-active')).toBe(true);
    expect(container.querySelector('.tool-card code.ui-text-meta')).toBeNull();

    fireEvent.click(items[0]!.querySelector('.ant-collapse-header')!);
    expect(items[0]!.classList.contains('ant-collapse-item-active')).toBe(true);
    expect(items[1]!.classList.contains('ant-collapse-item-active')).toBe(true);

    fireEvent.click(items[1]!.querySelector('.ant-collapse-header')!);
    expect(items[1]!.classList.contains('ant-collapse-item-active')).toBe(false);
  });
});

describe('ReasoningBlock', () => {
  it('does not collapse after streaming finishes when the user toggled it', () => {
    const reasoning = (streaming: boolean): ReasoningPart => ({
      kind: 'reasoning',
      text: 'step by step',
      streaming,
    });
    const message = messageWith(reasoning(true));
    const view = renderTurn(message);
    const trigger = view.container.querySelector<HTMLElement>('.ant-think-status-wrapper')!;
    expect(trigger.getAttribute('role')).toBe('button');
    expect(trigger.getAttribute('tabindex')).toBe('0');
    expect(trigger.getAttribute('aria-expanded')).toBe('true');

    // Collapse then re-expand manually so the user intent flag is set.
    fireEvent.click(trigger);
    expect(trigger.getAttribute('aria-expanded')).toBe('false');
    fireEvent.keyDown(trigger, { key: 'Enter' });
    expect(trigger.getAttribute('aria-expanded')).toBe('true');

    view.rerender(
      <AntdApp>
        <AssistantTurn
          message={{ ...message, state: 'completed', parts: [reasoning(false)] }}
          onClarifyAnswer={vi.fn()}
        />
      </AntdApp>,
    );
    expect(trigger.getAttribute('aria-expanded')).toBe('true');
  });
});

describe('ToolCard empty input, line diff and wrap toggle', () => {
  it('does not expose an input tab for empty {} arguments', () => {
    const part = toolPart('empty', {
      arguments: '{}',
      status: 'ok',
      output: { text: 'ok output', truncated: false, totalChars: 9 },
    });
    renderTurn({ ...messageWith(part), state: 'completed' });
    fireEvent.click(document.querySelector('.ant-collapse-header')!);
    expect(screen.queryByRole('tab', { name: '输入' })).toBeNull();
    expect(document.querySelector('.tool-input-card')).toBeNull();
  });

  it('renders patch edits as a single line diff and toggles wrap on tool output', () => {
    const patch = toolPart('p1', {
      name: 'patch',
      arguments: JSON.stringify({ path: 'src/a.ts', old: 'a\nb\nc', new: 'a\nB\nc' }),
      status: 'ok',
      output: undefined,
    });
    const view = renderTurn({ ...messageWith(patch), state: 'completed' });
    fireEvent.click(view.container.querySelector('.ant-collapse-header')!);
    expect(view.container.querySelectorAll('.tool-diff')).toHaveLength(1);
    expect(view.container.querySelector('.diff-row.is-removed .diff-text')?.textContent).toBe('b');
    expect(view.container.querySelector('.diff-row.is-added .diff-text')?.textContent).toBe('B');

    const outputPart = toolPart('o1', {
      arguments: '{}',
      status: 'ok',
      output: { text: 'line of output', truncated: false, totalChars: 13 },
    });
    const outView = renderTurn({ ...messageWith(outputPart), state: 'completed' });
    fireEvent.click(outView.container.querySelector('.ant-collapse-header')!);
    const toggle = outView.container.querySelector<HTMLButtonElement>('button[aria-label="切换代码换行"]')!;
    expect(toggle).toBeTruthy();
    expect(toggle.getAttribute('aria-pressed')).toBe('true');
    expect(outView.container.querySelector('.tool-output-code')?.classList.contains('is-pre')).toBe(false);
    fireEvent.click(toggle);
    expect(outView.container.querySelector('.tool-output-code')?.classList.contains('is-pre')).toBe(true);
  });
});
