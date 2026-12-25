import { forwardRef, memo, useEffect, useRef, useState, type ComponentProps, type KeyboardEvent as ReactKeyboardEvent } from 'react';
import type { TextAreaRef } from 'antd/es/input/TextArea';
import { Button, Input, Segmented } from 'antd';
import { Sender } from '@ant-design/x';
import { PaperClipOutlined, SendOutlined, StopOutlined } from '@ant-design/icons';
import { getDraft, setDraft, subscribeDraft } from './draftStore';
interface ComposerInputProps {
  conversationId: string;
  pendingClarify: boolean;
  running: boolean;
  touchInput: boolean;
  hasStagedAttachments: boolean;
  uploading: number;
  steerDefault: boolean;
  prefill: { text: string; seq: number } | null;
  onPrefillConsumed: () => void;
  onSteerDefaultChange: (steer: boolean) => void;
  onSend: (
    raw: string,
    clearAfter?: boolean,
    delivery?: 'steer' | 'queue',
  ) => Promise<boolean>;
  onStop?: () => void | Promise<void>;
  stopping?: boolean;
  onFiles: (files: FileList | File[]) => Promise<void> | void;
}

const ComposerTextArea = forwardRef<TextAreaRef, ComponentProps<typeof Input.TextArea>>(
  function ComposerTextArea(props, ref) {
    return (
      <Input.TextArea
        {...props}
        ref={ref}
        id="pish-composer-input"
        aria-label="给 pish 发消息"
        aria-keyshortcuts="Control+/"
      />
    );
  },
);

export const ComposerInput = memo(function ComposerInput({
  conversationId,
  pendingClarify,
  running,
  touchInput,
  hasStagedAttachments,
  uploading,
  steerDefault,
  prefill,
  onPrefillConsumed,
  onSteerDefaultChange,
  onSend,
  onStop,
  stopping = false,
  onFiles,
}: ComposerInputProps) {
  const [input, setInput] = useState(() =>
    conversationId ? getDraft(conversationId) : '',
  );
  const [submitting, setSubmitting] = useState(false);
  const inputRef = useRef(input);
  const submittingRef = useRef(false);
  const focusedRef = useRef(false);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  useEffect(() => {
    if (!conversationId) return;
    return subscribeDraft(conversationId, (text) => {
      if (text === inputRef.current) return;
      if (focusedRef.current) {
        // Never silently overwrite text the user is actively editing (for
        // example a cross-tab storage update). Re-publish the local text as the
        // newest draft revision so the store and other tabs converge on it.
        if (inputRef.current.length === 0) {
          inputRef.current = text;
          setInput(text);
        } else {
          setDraft(conversationId, inputRef.current);
        }
        return;
      }
      inputRef.current = text;
      setInput(text);
    });
  }, [conversationId]);
  useEffect(() => {
    if (!prefill) return;
    // The recalled prompt is an external draft replacement (rewind); the
    // composer must adopt it even though it was not typed in this component.
    // eslint-disable-next-line react/set-state-in-effect
    setInput(prefill.text);
    inputRef.current = prefill.text;
    if (conversationId) setDraft(conversationId, prefill.text);
    onPrefillConsumed();
    window.requestAnimationFrame(() => {
      const inputElement = document.querySelector<HTMLTextAreaElement>(
        '.pish-sender textarea',
      );
      if (!inputElement) return;
      inputElement.focus();
      inputElement.setSelectionRange(inputElement.value.length, inputElement.value.length);
    });
  }, [prefill, conversationId, onPrefillConsumed]);

  const updateInput = (value: string) => {
    inputRef.current = value;
    setInput(value);
    if (conversationId) setDraft(conversationId, value);
  };

  const submit = async (raw: string, alternate = false) => {
    // A send is already in flight: ignore duplicate Enter / button clicks
    // instead of issuing a second request with the same or stale payload.
    if (submittingRef.current) return;
    const delivery = running
      ? (alternate ? !steerDefault : steerDefault)
        ? 'steer'
        : 'queue'
      : undefined;
    submittingRef.current = true;
    setSubmitting(true);
    try {
      const sent = await onSend(raw, true, delivery);
      // Only clear the draft if the user has not typed anything new while the
      // request was in flight; otherwise keep the fresh text for the next send.
      if (sent && inputRef.current === raw) {
        inputRef.current = '';
        setInput('');
        if (conversationId) setDraft(conversationId, '');
      }
    } finally {
      submittingRef.current = false;
      setSubmitting(false);
    }
  };

  const handleShortcut = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key === 'Escape' && running && onStop) {
      if (event.nativeEvent.isComposing) return;
      event.preventDefault();
      event.stopPropagation();
      void onStop();
      return;
    }
    if (!running || pendingClarify) return;
    if ((event.ctrlKey || event.metaKey) && event.key === 'Enter') {
      event.preventDefault();
      event.stopPropagation();
      void submit(input, true);
    }
  };

  const handleKeyDown = (event: ReactKeyboardEvent<Element>) => {
    if (!touchInput) return;
    if (
      event.key === 'Enter' &&
      !event.shiftKey &&
      !event.ctrlKey &&
      !event.metaKey &&
      !event.altKey
    ) {
      // On touch keyboards there is no Shift modifier; the return key should
      // insert a newline instead of sending. Use the send button to submit.
      return false;
    }
  };

  return (
    <>
      <input
        ref={fileInputRef}
        type="file"
        multiple
        hidden
        onChange={(event) => {
          if (event.target.files && event.target.files.length > 0) {
            void onFiles(event.target.files);
          }
          event.target.value = '';
        }}
      />
      <div
        onKeyDownCapture={handleShortcut}
        onFocusCapture={() => {
          focusedRef.current = true;
        }}
        onBlurCapture={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget as Node | null)) {
            focusedRef.current = false;
          }
        }}
      >
        <Sender
          className="pish-sender"
          components={{ input: ComposerTextArea }}
          value={input}
          onChange={updateInput}
          onSubmit={(value) => void submit(value)}
          onKeyDown={handleKeyDown}
          onPasteFile={(files) => void onFiles(files)}
          submitType="enter"
          autoSize={{ minRows: 1, maxRows: 5 }}
          placeholder={
            pendingClarify
              ? '请先回答上方的问题…'
              : running
                ? touchInput
                  ? steerDefault
                    ? '输入插话…'
                    : '输入排队消息…'
                  : steerDefault
                    ? '回合运行中，输入将作为插话在下一步生效…'
                    : '回合运行中，输入消息将进入队列…'
                : hasStagedAttachments
                  ? '添加说明，或直接发送附件…'
                  : '给 pish 发消息…'
          }
          disabled={pendingClarify}
          prefix={
            <Button
              className="attach-btn"
              type="text"
              shape="circle"
              icon={<PaperClipOutlined aria-hidden="true" />}
              aria-label="添加附件"
              disabled={pendingClarify}
              onClick={() => fileInputRef.current?.click()}
            />
          }
          suffix={(actionNode, info) => {
            const SendButton = info?.components?.SendButton;
            const hasDraft = input.trim().length > 0 || hasStagedAttachments;
            const showStop = running && Boolean(onStop);
            return (
              <>
                {running ? (
                  <Segmented
                    className="steer-mode-toggle"
                    size="small"
                    value={steerDefault ? 'steer' : 'queue'}
                    options={[
                      { label: '插话', value: 'steer' },
                      { label: '排队', value: 'queue' },
                    ]}
                    onChange={(value) => onSteerDefaultChange(value === 'steer')}
                  />
                ) : null}
                {showStop ? (
                  <Button
                    className="composer-stop-btn"
                    danger
                    shape="circle"
                    icon={<StopOutlined aria-hidden="true" />}
                    aria-label="停止生成"
                    title="停止生成（Esc）"
                    loading={stopping}
                    disabled={stopping}
                    onClick={() => void onStop?.()}
                  />
                ) : null}
                {showStop && !hasDraft ? null : SendButton ? (
                  <SendButton aria-label="发送" loading={submitting} />
                ) : (
                  actionNode
                )}
                {hasStagedAttachments && !input.trim() ? (
                  <Button
                    className="send-attachments-btn"
                    type="primary"
                    shape="circle"
                    icon={<SendOutlined aria-hidden="true" />}
                    aria-label="发送附件"
                    loading={uploading > 0}
                    disabled={uploading > 0 || pendingClarify}
                    onClick={() => void submit('')}
                  />
                ) : null}
              </>
            );
          }}
        />
      </div>
    </>
  );
});

