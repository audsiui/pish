import { act, renderHook, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { useComposerAttachments } from './useComposerAttachments';
import type { GatewayBackend } from '../gatewayBackend';
import type { AttachmentInfo } from '../types';

function attachment(id: string, name: string): AttachmentInfo {
  return {
    id,
    kind: 'file',
    mime: 'text/plain',
    name,
    size: 1,
    url: `/api/attachments/${id}`,
  };
}

function makeFile(name: string): File {
  return new File(['content'], name, { type: 'text/plain' });
}

interface PendingUpload {
  name: string;
  signal?: AbortSignal;
  resolve: (value: AttachmentInfo) => void;
}

function setup() {
  const uploads: PendingUpload[] = [];
  const uploadAttachment = vi.fn(
    (_conversationId: string, file: File, signal?: AbortSignal) =>
      new Promise<AttachmentInfo>((resolve, reject) => {
        uploads.push({ name: file.name, signal, resolve });
        signal?.addEventListener('abort', () => reject(new Error('aborted')));
      }),
  );
  const backend = { uploadAttachment } as unknown as GatewayBackend;
  const message = { error: vi.fn(), warning: vi.fn() };
  const { result, unmount } = renderHook(() =>
    useComposerAttachments({ backend, activeId: 'c1', message }),
  );
  return { result, uploads, uploadAttachment, message, unmount };
}

describe('useComposerAttachments batched uploads', () => {
  it('continues with the remaining files after cancelling the current one', async () => {
    const { result, uploads, uploadAttachment } = setup();
    let batch!: Promise<void>;
    act(() => {
      batch = result.current.handleFiles([
        makeFile('one.txt'),
        makeFile('two.txt'),
        makeFile('three.txt'),
      ]);
    });

    await waitFor(() => expect(uploads).toHaveLength(1));
    expect(uploads[0]!.name).toBe('one.txt');
    expect(result.current.activeUploadTasks.map((task) => task.name)).toEqual(['one.txt']);

    act(() => {
      result.current.cancelUploadTask(result.current.activeUploadTasks[0]!);
    });
    // Cancelling the in-flight file must not abort the rest of the batch.
    await waitFor(() => expect(uploads).toHaveLength(2));
    expect(uploads.map((item) => item.name)).toEqual(['one.txt', 'two.txt']);

    await act(async () => {
      uploads[1]!.resolve(attachment('att-two', 'two.txt'));
    });
    await waitFor(() => expect(uploads).toHaveLength(3));
    expect(uploads[2]!.name).toBe('three.txt');

    await act(async () => {
      uploads[2]!.resolve(attachment('att-three', 'three.txt'));
      await batch;
    });

    expect(uploadAttachment).toHaveBeenCalledTimes(3);
    expect(result.current.getStagedAttachments('c1').map((item) => item.id)).toEqual([
      'att-two',
      'att-three',
    ]);
    expect(result.current.activeUploadTasks).toEqual([]);
  });

  it('stops the whole batch when the conversation is cleared', async () => {
    const { result, uploads, uploadAttachment } = setup();
    let batch!: Promise<void>;
    act(() => {
      batch = result.current.handleFiles([
        makeFile('one.txt'),
        makeFile('two.txt'),
        makeFile('three.txt'),
      ]);
    });

    await waitFor(() => expect(uploads).toHaveLength(1));
    act(() => {
      result.current.clearConversationAttachments('c1');
    });
    await act(async () => {
      await batch;
    });

    expect(uploadAttachment).toHaveBeenCalledTimes(1);
    expect(result.current.getStagedAttachments('c1')).toEqual([]);
    expect(result.current.activeUploadTasks).toEqual([]);
  });
});
