import { render } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { SettingsFieldControl } from './SettingsFieldControl';
import { settingsFieldId } from './settingsConfigModel';
import type { SettingsField } from './types';

function field(key: string, kind: SettingsField['kind'], extra: Partial<SettingsField> = {}): SettingsField {
  return {
    key,
    group: 'g',
    label: `Label ${key}`,
    description: 'desc',
    kind,
    value: '',
    nullable: false,
    secret: kind === 'secret',
    configured: false,
    envOverridden: false,
    restartRequired: false,
    ...extra,
  } as SettingsField;
}

function renderControl(f: SettingsField, invalid = false) {
  const props = {
    field: f,
    current: f.value,
    dirty: false,
    models: ['gpt-x'],
    modelsLoading: false,
    modelsError: null,
    restartLocked: false,
    invalid,
    pendingClear: false,
    onChange: vi.fn(),
    onRefreshModels: vi.fn(),
    onClearSecret: vi.fn(),
    onCancelClearSecret: vi.fn(),
  };
  return render(
    <>
      <p id={`${settingsFieldId(f.key)}-desc`}>说明</p>
      <p id={`${settingsFieldId(f.key)}-models`}>模型状态</p>
      {invalid && <p id={`${settingsFieldId(f.key)}-error`}>校验错误</p>}
      <SettingsFieldControl {...props} />
    </>,
  );
}

function expectErrorAndValidDescribedBy(container: HTMLElement, controlId: string) {
  expect(
    container.querySelector('.ant-select-status-error, .ant-input-status-error'),
  ).not.toBeNull();
  const el = container.querySelector(`#${controlId}`);
  const selectRoot = el?.closest('.ant-select');
  const describedBy = (
    el?.getAttribute('aria-describedby') ||
    selectRoot?.getAttribute('aria-describedby') ||
    ''
  )
    .split(/\s+/)
    .filter(Boolean);
  expect(describedBy).toContain(`${controlId}-error`);
  for (const id of describedBy) {
    expect(document.getElementById(id)).not.toBeNull();
  }
}

describe('SettingsFieldControl error states and bool alignment', () => {
  it('marks model Select, regular Select, password Input and text Input with error status and real error id', () => {
    for (const f of [
      field('model', 'text', { value: 'gpt-x' }),
      field('reasoning_effort', 'select', { options: ['auto', 'low'], value: 'auto' }),
      field('api_key', 'secret'),
      field('context_window', 'int', { value: '128000' }),
    ]) {
      const { container, unmount } = renderControl(f, true);
      expectErrorAndValidDescribedBy(container, settingsFieldId(f.key));
      unmount();
    }
  });

  it('shows scalar validation error only when dirty and does not reference nonexistent ids', () => {
    const f = field('context_window', 'int', { value: 'abc' });
    const { container } = render(
      <>
        <p id={`${settingsFieldId(f.key)}-desc`}>说明</p>
        <SettingsFieldControl
          field={f}
          current="abc"
          dirty
          models={[]}
          modelsLoading={false}
          modelsError={null}
          restartLocked={false}
          invalid={false}
          pendingClear={false}
          onChange={vi.fn()}
          onRefreshModels={vi.fn()}
          onClearSecret={vi.fn()}
          onCancelClearSecret={vi.fn()}
        />
      </>,
    );
    expect(container.querySelector('.ant-input-status-error')).not.toBeNull();
    const input = container.querySelector('input');
    const ids = (input?.getAttribute('aria-describedby') ?? '').split(/\s+/).filter(Boolean);
    expect(ids).toContain(`${settingsFieldId(f.key)}-issue`);
    expect(ids).not.toContain(`${settingsFieldId(f.key)}-error`);
    for (const id of ids) expect(document.getElementById(id)).not.toBeNull();
  });

  it('renders bool switch without adjacent on/off label text', () => {
    const { container } = renderControl(field('memory_embedding', 'bool', { value: 'true' }));
    const wrap = container.querySelector('.settings-control-bool');
    expect(wrap?.querySelector('button[role="switch"]')).not.toBeNull();
    expect(wrap?.textContent).toBe('');
  });
});
