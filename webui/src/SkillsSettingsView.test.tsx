import { App as AntdApp } from 'antd';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { SkillsSettingsView } from './SkillsSettingsView';
import type { GatewayBackend } from './gatewayBackend';
import type { SkillCatalogEntry, SkillDetail } from './types';

vi.mock('./Markdown', () => ({
  Markdown: ({ text }: { text: string }) => <span>{text}</span>,
}));

function catalogEntry(name: string): SkillCatalogEntry {
  return {
    key: name,
    name,
    description: `${name} description`,
    category: 'general',
    dirName: name,
    path: `/skills/${name}`,
    autoLoad: false,
    available: true,
    platforms: [],
    requiresTools: [],
    requiresToolsets: [],
    fallbackForTools: [],
    fallbackForToolsets: [],
    usage: { viewCount: 0, useCount: 0 },
  } as SkillCatalogEntry;
}

function skillDetail(name: string): SkillDetail {
  const content = `---\nname: ${name}\ndescription: ${name} description\n---\nBody`;
  return {
    key: name,
    name,
    description: `${name} description`,
    category: 'general',
    dirName: name,
    path: `/skills/${name}`,
    content,
    chars: content.length,
    autoLoad: false,
    available: true,
    platforms: [],
    requiresTools: [],
    requiresToolsets: [],
    fallbackForTools: [],
    fallbackForToolsets: [],
    files: [{ path: 'SKILL.md', group: '', bytes: content.length }],
    usage: { viewCount: 0, useCount: 0 },
  } as SkillDetail;
}

function findButton(label: string): HTMLElement {
  const match = screen
    .getAllByRole('button')
    .find((button) => button.textContent?.replace(/\s+/g, '') === label);
  if (!match) throw new Error(`button not found: ${label}`);
  return match;
}

describe('SkillsSettingsView create flow', () => {
  it('warns with a toast when catalog refresh fails after create and does not set createError', async () => {
    const listSkillCatalog = vi
      .fn()
      .mockResolvedValueOnce([catalogEntry('skill-one')])
      .mockRejectedValueOnce(new Error('catalog refresh failed'));
    const createSkill = vi.fn(async (params: { name: string }) => skillDetail(params.name));
    const getSkill = vi.fn(async (name: string) => skillDetail(name));
    const backend = {
      listSkillCatalog,
      createSkill,
      getSkill,
      getSkillFile: vi.fn(),
      saveSkill: vi.fn(),
      deleteSkill: vi.fn(),
      updateSettings: vi.fn(),
    } as unknown as GatewayBackend;

    render(
      <AntdApp>
        <SkillsSettingsView backend={backend} onOpenRuntime={vi.fn()} />
      </AntdApp>,
    );
    await waitFor(() => expect(document.querySelector('.skills-workbench')).toBeTruthy());

    fireEvent.click(findButton('新建技能'));
    const nameInput = await screen.findByLabelText('技能名称');
    fireEvent.change(nameInput, { target: { value: 'new-skill' } });
    fireEvent.change(screen.getByLabelText('技能描述'), {
      target: { value: 'A brand new skill' },
    });
    fireEvent.change(screen.getByLabelText('技能正文'), {
      target: { value: '## Steps\n- do it' },
    });

    fireEvent.click(findButton('创建技能'));
    await waitFor(() => expect(createSkill).toHaveBeenCalledTimes(1));
    expect(createSkill.mock.calls[0]?.[0]).toMatchObject({
      name: 'new-skill',
      content: expect.stringContaining('A brand new skill'),
    });

    await screen.findByText('技能已创建，但刷新技能列表失败，请点击刷新重试');
    expect(listSkillCatalog).toHaveBeenCalledTimes(2);
    // The failure surfaces only through the catalog resource alert + toast,
    // never as a create/save error left on the hidden create form.
    expect(screen.queryByText('创建失败')).toBeNull();
    expect(screen.queryByText('校验失败')).toBeNull();
    expect(screen.queryByText('保存失败')).toBeNull();
  });
});
