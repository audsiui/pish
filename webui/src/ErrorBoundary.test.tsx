import { App as AntdApp } from 'antd';
import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { ErrorBoundary } from './ErrorBoundary';

function Bomb({ message }: { message: string }): never {
  throw new Error(message);
}

describe('ErrorBoundary', () => {
  it('truncates long compact details and offers a close action', () => {
    const onClose = vi.fn();
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const longDetail = 'x'.repeat(300);
    render(
      <AntdApp>
        <ErrorBoundary compact description="描述" onClose={onClose}>
          <Bomb message={longDetail} />
        </ErrorBoundary>
      </AntdApp>,
    );
    expect(screen.queryByText(longDetail)).toBeNull();
    const detailSpan = screen.getByTitle(longDetail);
    expect(detailSpan.textContent).toContain('…');
    fireEvent.click(screen.getByRole('button', { name: '关闭' }));
    expect(onClose).toHaveBeenCalledTimes(1);
    vi.restoreAllMocks();
  });

  it('keeps full root details inside a collapsible block and centers on screen', () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const { container } = render(
      <ErrorBoundary>
        <Bomb message="root-detail-stack" />
      </ErrorBoundary>,
    );
    expect(container.querySelector('.login-screen > .center-state')).toBeTruthy();
    const details = container.querySelector('details');
    expect(details).toBeTruthy();
    expect(details?.textContent).toContain('查看错误详情');
    expect(details?.querySelector('pre')?.textContent).toBe('root-detail-stack');
    vi.restoreAllMocks();
  });
});
