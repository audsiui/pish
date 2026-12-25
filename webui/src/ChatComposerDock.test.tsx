import { App as AntdApp } from 'antd';
import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { ChatComposerDock } from './ChatComposerDock';
import type { ConversationDetail } from './types';

vi.mock('./ComposerInput', () => ({
  ComposerInput: () => <div data-testid="composer-input" />,
}));
vi.mock('./ContextUsageMeter', () => ({
  ContextUsageMeter: () => <div className="context-meter" />,
}));

function makeDetail(overrides: Partial<ConversationDetail> = {}): ConversationDetail {
  return {
    meta: { id: 'c1', title: 'Chat', model: 'm' },
    messages: [],
    running: true,
    paused: false,
    queue: [],
    steers: [],
    todos: [],
    pendingClarify: null,
    ...overrides,
  } as unknown as ConversationDetail;
}

function renderDock(detail: ConversationDetail, onSteerDefaultChange = vi.fn()) {
  render(
    <AntdApp>
      <ChatComposerDock
        detail={detail}
        activeId="c1"
        subagents={[]}
        processes={[]}
        activeStagedAttachments={[]}
        activeUploadTasks={[]}
        activeUploading={0}
        steerDefault
        runningSubagentCount={0}
        runningProcessCount={0}
        touchInput={false}
        composerPrefill={null}
        retryingPaused={false}
        discarding={false}
        onStop={vi.fn()}
        onOpenSubagents={vi.fn()}
        onSelectSubagent={vi.fn()}
        onOpenProcesses={vi.fn()}
        onSelectProcess={vi.fn()}
        onRecoveryRetry={vi.fn()}
        onStartDiscardUnknown={vi.fn()}
        onRemoveSteer={vi.fn()}
        onClearQueue={vi.fn()}
        onRemoveQueueItem={vi.fn()}
        onReplaceStagedAttachments={vi.fn()}
        onCancelUploadTask={vi.fn()}
        onRetryUploadTask={vi.fn()}
        onPreviewStaged={vi.fn()}
        onSteerDefaultChange={onSteerDefaultChange}
        onPrefillConsumed={vi.fn()}
        onSend={vi.fn(async () => true)}
        onFiles={vi.fn()}
        onOpenSettings={vi.fn()}
      />
    </AntdApp>,
  );
  return { onSteerDefaultChange };
}

describe('ChatComposerDock steer mode toggle and compact lists', () => {
  it('renders the steer/queue Segmented in composer-meta and toggles it', () => {
    const { onSteerDefaultChange } = renderDock(makeDetail());
    const toggle = document.querySelector('.composer-meta .steer-mode-toggle');
    expect(toggle).toBeTruthy();
    fireEvent.click(screen.getByText('排队'));
    expect(onSteerDefaultChange).toHaveBeenCalledWith(false);
  });

  it('uses lightweight queue indices instead of Avatar blocks', () => {
    renderDock(
      makeDetail({
        queue: [{ id: 'q1', text: 'queued message' }],
        steers: [{ id: 's1', kind: 'user', text: 'steer message' }],
      } as Partial<ConversationDetail>),
    );
    expect(document.querySelectorAll('.queue-index')).toHaveLength(2);
    expect(document.querySelector('.queue-strip .ant-avatar')).toBeNull();
  });
});
