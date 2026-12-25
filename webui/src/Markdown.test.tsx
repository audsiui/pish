import { App as AntdApp } from 'antd';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { Markdown } from './Markdown';

describe('Markdown image preview', () => {
  it('renders allowed images as native img.md-image and opens the portal preview with Escape support', async () => {
    render(
      <AntdApp>
        <Markdown text="![示例图](https://example.com/a.png)" />
      </AntdApp>,
    );

    const image = await waitFor(
      () => {
        const node = document.querySelector<HTMLImageElement>('img.md-image');
        if (!node) throw new Error('markdown image not rendered yet');
        return node;
      },
      { timeout: 10000 },
    );
    expect(image.getAttribute('src')).toBe('https://example.com/a.png');
    expect(image.getAttribute('alt')).toBe('示例图');
    expect(image.getAttribute('referrerpolicy')).toBe('no-referrer');

    fireEvent.click(image);
    const dialog = await screen.findByRole('dialog', { name: '示例图' });
    expect(dialog.parentElement).toBe(document.body);
    expect(dialog.classList.contains('md-image-preview-overlay')).toBe(true);
    expect(document.body.style.overflow).toBe('hidden');
    const previewImage = dialog.querySelector<HTMLImageElement>('img.md-image-preview-full');
    expect(previewImage?.getAttribute('src')).toBe('https://example.com/a.png');
    expect(previewImage?.getAttribute('referrerpolicy')).toBe('no-referrer');

    fireEvent.keyDown(window, { key: 'Escape' });
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    expect(document.body.style.overflow).not.toBe('hidden');
  });

  it('closes the image preview from the close button or backdrop click', async () => {
    render(
      <AntdApp>
        <Markdown text="![图](/api/attachments/b.png)" />
      </AntdApp>,
    );
    const image = await screen.findByAltText('图', {}, { timeout: 10000 });
    fireEvent.click(image);
    const close = await screen.findByRole('button', { name: '关闭图片预览' });
    fireEvent.click(close);
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());

    fireEvent.click(screen.getByAltText('图'));
    const overlay = await screen.findByRole('dialog', { name: '图' });
    fireEvent.click(overlay);
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  });

  it('allows /api/ attachment images and rejects relative URLs while keeping unsafe URLs blocked', async () => {
    render(
      <AntdApp>
        <Markdown text={'![本地附件](/api/attachments/a.png)\n\n![相对路径](./local.png)\n\n![不安全](javascript:alert(1))'} />
      </AntdApp>,
    );

    await waitFor(
      () => {
        const node = document.querySelector<HTMLImageElement>('img.md-image');
        if (!node) throw new Error('markdown image not rendered yet');
        return node;
      },
      { timeout: 10000 },
    );
    const images = Array.from(document.querySelectorAll<HTMLImageElement>('img.md-image'));
    expect(images).toHaveLength(1);
    expect(images[0].getAttribute('src')).toBe('/api/attachments/a.png');
    expect(images[0].tagName).toBe('IMG');
    expect(images[0].closest('.md-image-root')).toBeNull();
    expect(screen.getByText('相对路径')).toBeTruthy();
    expect(screen.getByText('不安全')).toBeTruthy();
  });

  it('keeps inline images inside <p> as phrasing <img> elements without nesting console errors', async () => {
    const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const { container } = render(
      <AntdApp>
        <Markdown text="前文 ![内联图](https://example.com/in.png) 后文继续" />
      </AntdApp>,
    );
    const image = await screen.findByAltText('内联图', {}, { timeout: 10000 });
    const paragraph = image.closest('p');
    expect(paragraph).toBeTruthy();
    expect(paragraph?.tagName).toBe('P');
    expect(image.tagName).toBe('IMG');
    expect(paragraph?.querySelector('div')).toBeNull();
    expect(paragraph?.textContent).toContain('前文');
    expect(paragraph?.textContent).toContain('后文继续');
    expect(container.querySelectorAll('p')).toHaveLength(1);
    expect(errorSpy.mock.calls.some((args) => String(args[0]).includes('cannot be a descendant'))).toBe(false);
    errorSpy.mockRestore();
  });
});

describe('Markdown links, local paths and code highlight', () => {
  it('opens external links in a new tab', async () => {
    render(
      <AntdApp>
        <Markdown text="[官网](https://example.com/docs)" />
      </AntdApp>,
    );
    const link = await screen.findByRole('link', { name: '官网' }, { timeout: 10000 });
    expect(link.getAttribute('href')).toBe('https://example.com/docs');
    expect(link.getAttribute('target')).toBe('_blank');
    expect(link.getAttribute('rel')).toContain('noopener');
  });

  it('renders inline span[role=button] local links without duplicate path hints and copies by click/Enter', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    const longHref = './src/settings/deep/very-long-config-file-name.ts';
    render(
      <AntdApp>
        <Markdown
          text={`[说明](./README.md) 与 [theme.ts](webui/src/theme.ts) 以及 [配置文件](${longHref})`}
        />
      </AntdApp>,
    );

    await screen.findByText('./README.md', {}, { timeout: 10000 });
    const localLinks = Array.from(document.querySelectorAll<HTMLElement>('span.md-link-local'));
    expect(localLinks).toHaveLength(3);
    for (const el of localLinks) {
      expect(el.tagName).toBe('SPAN');
      expect(el.getAttribute('role')).toBe('button');
      expect(el.getAttribute('tabindex')).toBe('0');
    }

    // Label + Chinese text gets a truncated JS hint and margin-separated code element.
    const labelLink = localLinks[0];
    expect(labelLink.textContent).toContain('说明');
    expect(labelLink.querySelector('.md-link-href')?.textContent).toBe('./README.md');
    expect(labelLink.getAttribute('title')).toBe('路径：./README.md（点击复制）');

    // Filename label matching href suffix does not append the full path.
    const fileLink = localLinks[1];
    expect(fileLink.textContent).toBe('theme.ts');
    expect(fileLink.querySelector('.md-link-href')).toBeNull();
    expect(fileLink.getAttribute('title')).toBe('路径：webui/src/theme.ts（点击复制）');

    // Long non-label path is shortened in JS to an ellipsis + last 31 chars.
    const longLink = localLinks[2];
    const expectedHint = `…${longHref.slice(-31)}`;
    expect(expectedHint).toHaveLength(32);
    expect(longLink.querySelector('.md-link-href')?.textContent).toBe(expectedHint);
    expect(longLink.textContent).toBe(`配置文件${expectedHint}`);

    fireEvent.click(labelLink);
    await waitFor(() => expect(writeText).toHaveBeenCalledWith('./README.md'));

    fireEvent.keyDown(fileLink, { key: 'Enter' });
    await waitFor(() => expect(writeText).toHaveBeenCalledWith('webui/src/theme.ts'));

    fireEvent.keyDown(fileLink, { key: ' ', repeat: true });
    expect(writeText).not.toHaveBeenCalledWith(' ');

    fireEvent.keyDown(fileLink, { key: ' ' });
    await waitFor(() => expect(writeText).toHaveBeenCalledTimes(3));
    expect(screen.getByRole('button', { name: /theme\.ts/ })).toBe(fileLink);
  });

  it('renders local image paths as reference chips without broken img tags', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    render(
      <AntdApp>
        <Markdown text="![预览](./out/chart.png)" />
      </AntdApp>,
    );
    const src = await screen.findByText('./out/chart.png', {}, { timeout: 10000 });
    expect(src.closest('.md-image-ref')).toBeTruthy();
    expect(document.querySelector('img')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: '复制图片路径：./out/chart.png' }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith('./out/chart.png'));
  });

  it('lazily highlights fenced code with an explicit language and keeps plain text otherwise', async () => {
    const md = "```ts\nconst answer: number = 42;\n```\n\n```\nplain words only\n```";
    const { container } = render(
      <AntdApp>
        <Markdown text={md} />
      </AntdApp>,
    );
    await waitFor(() => expect(container.querySelector('code.hljs')).toBeTruthy(), { timeout: 10000 });
    expect(container.querySelector('code.hljs .hljs-keyword')).toBeTruthy();
    const plainCodes = Array.from(container.querySelectorAll('.md-code pre code'));
    expect(plainCodes.some((node) => node.textContent === 'plain words only' && !node.classList.contains('hljs'))).toBe(true);
  });
});
