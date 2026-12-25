import { useState } from 'react';
import { App as AntdApp } from 'antd';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { PricingEditor } from './PricingEditor';
import type { SettingsPricingEntry } from './types';

const INITIAL: SettingsPricingEntry[] = [
  { model: '', inputPerMillion: '0', outputPerMillion: '0', cachedInputPerMillion: '0' },
];

function Harness({ initial = INITIAL }: { initial?: SettingsPricingEntry[] }) {
  const [entries, setEntries] = useState(initial);
  return <PricingEditor entries={entries} onChange={setEntries} />;
}

describe('PricingEditor row identity', () => {
  it('keeps the same model input node and focus while typing every character', async () => {
    const user = userEvent.setup();
    render(
      <AntdApp>
        <Harness />
      </AntdApp>,
    );

    const input = screen.getByRole('combobox', { name: '模型名' }) as HTMLInputElement;
    await user.click(input);
    await user.type(input, 'claude-x');
    expect(input.value).toBe('claude-x');
    expect(screen.getByRole('combobox', { name: '模型名' })).toBe(input);
    expect(document.activeElement).toBe(input);
  });

  it('labels decimal inputs and keeps remaining row state after removal', async () => {
    const user = userEvent.setup();
    render(
      <AntdApp>
        <Harness
          initial={[
            { model: 'first', inputPerMillion: '1', outputPerMillion: '2', cachedInputPerMillion: '0.5' },
            { model: 'second', inputPerMillion: '3', outputPerMillion: '4', cachedInputPerMillion: '0' },
          ]}
        />
      </AntdApp>,
    );
    expect(document.querySelectorAll('input[inputmode="decimal"]')).toHaveLength(6);

    const secondInput = screen.getAllByRole('combobox', { name: '模型名' })[1] as HTMLInputElement;
    await user.click(screen.getByRole('button', { name: '删除模型 first' }));
    const remaining = screen.getByRole('combobox', { name: '模型名' }) as HTMLInputElement;
    expect(remaining).toBe(secondInput);
    expect(remaining.value).toBe('second');
  });

  it('keeps existing keys and new row focus stable across consecutive adds and deletes', async () => {
    const user = userEvent.setup();
    render(
      <AntdApp>
        <Harness />
      </AntdApp>,
    );

    const addButton = screen.getByRole('button', { name: '添加模型价格' });
    await user.click(addButton);
    await user.click(addButton);
    expect(screen.getAllByRole('combobox', { name: '模型名' })).toHaveLength(3);

    const secondInput = screen.getAllByRole('combobox', { name: '模型名' })[1] as HTMLInputElement;
    await user.click(secondInput);
    await user.type(secondInput, 'model-second');

    const thirdInput = screen.getAllByRole('combobox', { name: '模型名' })[2] as HTMLInputElement;
    await user.click(thirdInput);
    await user.type(thirdInput, 'model-third');
    expect(thirdInput.value).toBe('model-third');
    expect(document.activeElement).toBe(thirdInput);
    expect(screen.getAllByRole('combobox', { name: '模型名' })[1]).toBe(secondInput);
    expect(screen.getAllByRole('combobox', { name: '模型名' })[2]).toBe(thirdInput);

    await user.click(screen.getByRole('button', { name: '删除模型 1' }));
    const inputsAfterDelete = screen.getAllByRole('combobox', { name: '模型名' });
    expect(inputsAfterDelete).toHaveLength(2);
    expect(inputsAfterDelete[0]).toBe(secondInput);
    expect((inputsAfterDelete[0] as HTMLInputElement).value).toBe('model-second');
    expect(inputsAfterDelete[1]).toBe(thirdInput);
    expect((inputsAfterDelete[1] as HTMLInputElement).value).toBe('model-third');
  });
});
