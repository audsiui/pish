import { App as AntdApp } from 'antd';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { AssistantTurn } from './AssistantTurn';
import type { AssistantMessage, ClarifyPart } from './types';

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

function messageWith(part: ClarifyPart): AssistantMessage {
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
