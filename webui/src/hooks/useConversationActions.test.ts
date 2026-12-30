import { act, renderHook, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { useComposerAttachments } from './useComposerAttachments';
import { useConversationActions } from './useConversationActions';
import type { ChatSessionController } from './useChatSession';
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

function makeSession(): ChatSessionController {
  return {
    activeId: 'c1',
    setActiveId: vi.fn(),
    activeIdRef: { current: 'c1' },
    detail: null,
    setDetail: vi.fn(),
    setLoadingHistory: vi.fn(),
    loadingHistory: false,
    setDiscarding: vi.fn(),
    discarding: false,
    setRetryingPaused: vi.fn(),
    retryingPaused: false,
    composerPrefillSeqRef: { current: 0 },
    setComposerPrefill: vi.fn(),
    conversations: [],
    setConversations: vi.fn(),
    conversationsHasMore: false,
    setConversationsHasMore: vi.fn(),
    conversationsRef: { current: [] },
    loadingMoreConversations: false,
    setLoadingMoreConversations: vi.fn(),
    setConversationsLoading: vi.fn(),
    setConversationsError: vi.fn(),
  } as unknown as ChatSessionController;
}

describe('useConversationActions send race', () => {
  it('keeps attachments uploaded while a send request is in flight', async () => {
    const uploads: Array<{ resolve: (value: AttachmentInfo) => void }> = [];
    const uploadAttachment = vi.fn(
      (_conversationId: string, _file: File, _signal?: AbortSignal) =>
        new Promise<AttachmentInfo>((resolve) => {
          uploads.push({ resolve });
        }),
    );
    let resolveSend:
      | ((value: { queued: boolean; steered: boolean; paused: boolean }) => void)
      | null = null;
    const sendMessage = vi.fn(
      (
        _conversationId: string,
        _text: string,
        _attachmentIds?: string[],
        _delivery?: 'steer' | 'queue',
        _submissionId?: string,
      ) =>
        new Promise<{ queued: boolean; steered: boolean; paused: boolean }>((resolve) => {
          resolveSend = resolve;
        }),
    );
    const backend = { uploadAttachment, sendMessage } as unknown as GatewayBackend;
    const message = {
      error: vi.fn(),
      success: vi.fn(),
      info: vi.fn(),
      warning: vi.fn(),
    };
    const modal = { confirm: vi.fn() };
    const session = makeSession();
    const setModels = vi.fn();

    const { result } = renderHook(() => {
      const attachments = useComposerAttachments({ backend, activeId: session.activeId, message });
      const actions = useConversationActions({
        backend,
        message,
        modal,
        session,
        attachments,
        setModels,
      });
      return { attachments, actions };
    });

    // Stage attachment A before sending.
    act(() => {
      void result.current.attachments.handleFiles([makeFile('a.txt')]);
    });
    await waitFor(() => expect(uploads).toHaveLength(1));
    await act(async () => {
      uploads[0]!.resolve(attachment('att-a', 'a.txt'));
    });
    await waitFor(() =>
      expect(result.current.attachments.getStagedAttachments('c1').map((item) => item.id)).toEqual([
        'att-a',
      ]),
    );

    let sendPromise!: Promise<boolean>;
    act(() => {
      sendPromise = result.current.actions.sendText('hello', true);
    });
    await waitFor(() => expect(sendMessage).toHaveBeenCalledTimes(1));
    expect(sendMessage.mock.calls[0]![2]).toEqual(['att-a']);
    expect(result.current.attachments.getStagedAttachments('c1').map((item) => item.id)).toEqual([
      'att-a',
    ]);

    // Attachment B finishes uploading while the send request is still pending.
    act(() => {
      void result.current.attachments.handleFiles([makeFile('b.txt')]);
    });
    await waitFor(() => expect(uploads).toHaveLength(2));
    await act(async () => {
      uploads[1]!.resolve(attachment('att-b', 'b.txt'));
    });
    await waitFor(() =>
      expect(result.current.attachments.getStagedAttachments('c1').map((item) => item.id)).toEqual([
        'att-a',
        'att-b',
      ]),
    );

    await act(async () => {
      resolveSend!({ queued: false, steered: false, paused: false });
      await sendPromise;
    });

    // Only the sent attachment is removed; B stays staged.
    expect(await sendPromise).toBe(true);
    const remaining = result.current.attachments.getStagedAttachments('c1');
    expect(remaining.map((item) => item.id)).toEqual(['att-b']);
    expect(remaining[0]!.name).toBe('b.txt');
  });
});
