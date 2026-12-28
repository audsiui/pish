import { render } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { EmptyState } from './EmptyState';

describe('EmptyState prompts', () => {
  it('renders the antd X prompt classes targeted by the empty-state styles', () => {
    render(<EmptyState onPrompt={vi.fn()} />);

    const item = document.querySelector('.empty-prompts .ant-prompts-item');
    expect(item).toBeTruthy();
    expect(item?.querySelector('.ant-prompts-content')).toBeTruthy();
    expect(item?.querySelector('.ant-prompts-label')?.textContent).toBe(
      '梳理一下当前项目的结构',
    );
    expect(item?.querySelector('.ant-prompts-desc')?.textContent).toBe(
      '阅读目录与入口文件，说明各模块的职责',
    );
    expect(document.querySelector('.ant-prompts-item-content')).toBeNull();
  });
});
