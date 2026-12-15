import { useState, type ReactNode } from 'react';
import { Button, Input } from 'antd';
import { Think } from '@ant-design/x';
import {
  CheckCircleFilled,
  CheckOutlined,
  ClockCircleOutlined,
  CloseCircleFilled,
  CodeOutlined,
  CopyOutlined,
  DownOutlined,
  EditOutlined,
  FileTextOutlined,
  InfoCircleOutlined,
  LoadingOutlined,
  QuestionCircleOutlined,
  ReadOutlined,
  ThunderboltOutlined,
  WarningOutlined,
} from '@ant-design/icons';
import { AttachmentGrid } from './AttachmentGrid';
import { Markdown } from './Markdown';
import { formatCost, formatDurationMs, formatTokens } from './format';
import type {
  AssistantMessage,
  ClarifyPart,
  ReasoningPart,
  TextPart,
  ToolPart,
} from './types';

const TOOL_META: Record<string, { label: string; icon: ReactNode }> = {
  shell: { label: '运行命令', icon: <CodeOutlined /> },
  read_file: { label: '读取文件', icon: <ReadOutlined /> },
  write_file: { label: '写入文件', icon: <FileTextOutlined /> },
  clarify: { label: '提问确认', icon: <QuestionCircleOutlined /> },
};

function ReasoningBlock({ part }: { part: ReasoningPart }) {
  const title = part.streaming
    ? '正在思考…'
    : part.durationMs != null
      ? `已思考 ${formatDurationMs(part.durationMs)}`
      : '已思考';
  return (
    <Think
      key={part.streaming ? 'live' : 'done'}
      className="reasoning-block"
      title={title}
      loading={part.streaming}
      blink={part.streaming}
      defaultExpanded={part.streaming}
      destroyOnHidden={false}
    >
      <div className="reasoning-text">{part.text || '…'}</div>
    </Think>
  );
}

function ToolCard({ part }: { part: ToolPart }) {
  const [open, setOpen] = useState(false);
  const meta = TOOL_META[part.name] ?? { label: part.name, icon: <ThunderboltOutlined /> };
  const statusIcon =
    part.status === 'running' ? (
      <LoadingOutlined spin />
    ) : part.status === 'ok' ? (
      <CheckCircleFilled className="tool-ok" />
    ) : (
      <CloseCircleFilled className="tool-error" />
    );
  const duration = part.durationMs != null ? formatDurationMs(part.durationMs) : '';
  const hasPreview = Boolean(part.preview);

  return (
    <div className={`tool-card tool-${part.status}`}>
      <button
        type="button"
        className="tool-head"
        aria-expanded={hasPreview ? open : undefined}
        onClick={() => {
          if (hasPreview) setOpen((value) => !value);
        }}
      >
        <span className="tool-icon">{meta.icon}</span>
        <span className="tool-label">{part.status === 'running' ? `${meta.label}中…` : meta.label}</span>
        <code className="tool-name">{part.name}</code>
        <span className="tool-status">
          {duration && <span className="tool-duration">{duration}</span>}
          {statusIcon}
        </span>
        {hasPreview && (
          <DownOutlined className="tool-chevron" rotate={open ? 180 : 0} />
        )}
      </button>
      {open && part.preview && <pre className="tool-preview">{part.preview}</pre>}
    </div>
  );
}

function clarifySettledText(part: ClarifyPart): string {
  switch (part.reason) {
    case 'answered':
      return part.detail ? `已回答：${part.detail}` : '已回答';
    case 'skipped':
      return '已跳过（按默认方案继续）';
    case 'cancelled':
      return '已取消';
    case 'timed_out':
      return '已超时';
    default:
      return '已结束';
  }
}

function ClarifyCard({
  part,
  onAnswer,
}: {
  part: ClarifyPart;
  onAnswer: (clarifyId: string, values: string[]) => Promise<void>;
}) {
  const [selected, setSelected] = useState<number[]>(part.selected ?? []);
  const [otherOpen, setOtherOpen] = useState(false);
  const [otherText, setOtherText] = useState('');
  const [busy, setBusy] = useState(false);

  if (part.state === 'settled') {
    const answered = part.reason === 'answered';
    return (
      <div className={`clarify-card clarify-settled ${answered ? 'is-answered' : ''}`}>
        <div className="clarify-head">
          {answered ? <CheckCircleFilled /> : <ClockCircleOutlined />}
          <span>需要确认</span>
          {part.total > 1 && (
            <span className="clarify-step">
              {part.index}/{part.total}
            </span>
          )}
        </div>
        <div className="clarify-question">{part.question}</div>
        <div className="clarify-result">{clarifySettledText(part)}</div>
      </div>
    );
  }

  const submit = async (values: string[]) => {
    if (busy) return;
    setBusy(true);
    try {
      await onAnswer(part.clarifyId, values);
    } finally {
      setBusy(false);
    }
  };

  const toggle = (index: number) => {
    setSelected((prev) =>
      prev.includes(index) ? prev.filter((item) => item !== index) : [...prev, index],
    );
  };

  const submitSelected = () => {
    const values = selected
      .map((index) => part.choices?.[index] ?? '')
      .filter(Boolean);
    if (values.length > 0) void submit(values);
  };

  const submitOther = () => {
    const value = otherText.trim();
    if (!value) return;
    if (part.multiSelect) {
      const chosen = selected.map((index) => part.choices?.[index] ?? '').filter(Boolean);
      void submit([...chosen, value]);
    } else {
      void submit([value]);
    }
  };

  return (
    <div className="clarify-card">
      <div className="clarify-head">
        <span className="clarify-icon">
          <QuestionCircleOutlined />
        </span>
        <span>需要你的确认</span>
        {part.total > 1 && (
          <span className="clarify-step">
            {part.index}/{part.total}
          </span>
        )}
      </div>
      <div className="clarify-question">{part.question}</div>
      {part.choices && part.choices.length > 0 && (
        <div className="clarify-choices" role="group" aria-label="选项">
          {part.choices.map((choice, index) => {
            const isSelected = selected.includes(index);
            return (
              <button
                key={choice}
                type="button"
                disabled={busy}
                className={`clarify-choice ${isSelected ? 'is-selected' : ''} ${
                  part.multiSelect ? 'is-multi' : 'is-single'
                }`}
                onClick={() => {
                  if (part.multiSelect) {
                    toggle(index);
                  } else {
                    void submit([choice]);
                  }
                }}
              >
                {part.multiSelect && (
                  <span className="clarify-checkbox" aria-hidden="true">
                    {isSelected ? <CheckOutlined /> : null}
                  </span>
                )}
                <span className="clarify-choice-label">{choice}</span>
              </button>
            );
          })}
        </div>
      )}
      {part.multiSelect && (
        <Button
          block
          type="primary"
          size="large"
          className="clarify-submit"
          loading={busy}
          disabled={selected.length === 0}
          onClick={submitSelected}
        >
          提交所选{selected.length > 0 ? `（${selected.length}）` : ''}
        </Button>
      )}
      {otherOpen && (
        <div className="clarify-other">
          <Input
            value={otherText}
            onChange={(event) => setOtherText(event.target.value)}
            placeholder="输入你的回答…"
            size="large"
            autoFocus
            onPressEnter={submitOther}
            disabled={busy}
          />
          <Button
            type="primary"
            size="large"
            loading={busy}
            disabled={!otherText.trim()}
            onClick={submitOther}
          >
            发送
          </Button>
        </div>
      )}
      <div className="clarify-actions">
        <Button
          type="text"
          icon={<EditOutlined />}
          onClick={() => setOtherOpen((value) => !value)}
          disabled={busy}
        >
          {otherOpen ? '收起' : '其他…'}
        </Button>
        <Button type="text" onClick={() => void submit([])} disabled={busy}>
          跳过
        </Button>
      </div>
    </div>
  );
}

function UsageFooter({ message }: { message: AssistantMessage }) {
  const [copied, setCopied] = useState(false);
  const usage = message.usage;
  if (!usage || message.state === 'streaming') return null;

  const text = message.parts
    .filter((part): part is TextPart => part.kind === 'text')
    .map((part) => part.text)
    .join('\n\n');

  const copy = async () => {
    if (!text.trim()) return;
    try {
      await navigator.clipboard.writeText(text);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      // ignore clipboard errors in the mock prototype
    }
  };

  return (
    <div className="ai-footer">
      <span className="ai-usage" title="本回合用量">
        {formatTokens(usage.promptTokens)} 输入 · {formatTokens(usage.completionTokens)} 输出 ·{' '}
        {formatCost(usage.costUsd)}
      </span>
      {message.state === 'completed' && text.trim() && (
        <Button
          type="text"
          size="small"
          className="ai-copy-btn"
          icon={copied ? <CheckOutlined /> : <CopyOutlined />}
          onClick={() => void copy()}
        >
          {copied ? '已复制' : '复制'}
        </Button>
      )}
    </div>
  );
}

export function AssistantTurn({
  message,
  onClarifyAnswer,
}: {
  message: AssistantMessage;
  onClarifyAnswer: (clarifyId: string, values: string[]) => Promise<void>;
}) {
  return (
    <div className={`ai-turn ai-state-${message.state}`}>
      {message.parts.map((part, index) => {
        if (part.kind === 'reasoning') {
          return <ReasoningBlock key={`reasoning-${index}`} part={part} />;
        }
        if (part.kind === 'tool') {
          return <ToolCard key={`tool-${part.callId}`} part={part} />;
        }
        if (part.kind === 'notice') {
          return (
            <div key={`notice-${index}`} className={`inline-notice notice-${part.tone}`}>
              {part.tone === 'info' ? <InfoCircleOutlined /> : <WarningOutlined />}
              <span>{part.text}</span>
            </div>
          );
        }
        if (part.kind === 'clarify') {
          return (
            <ClarifyCard
              key={`clarify-${part.clarifyId}`}
              part={part}
              onAnswer={onClarifyAnswer}
            />
          );
        }
        const isLast = index === message.parts.length - 1;
        return (
          <Markdown
            key={`text-${index}`}
            text={part.text}
            streaming={isLast && message.state === 'streaming'}
          />
        );
      })}
      {message.state === 'streaming' && message.parts.length === 0 && (
        <div className="ai-waiting">
          <span className="typing-dots" aria-hidden="true">
            <i />
            <i />
            <i />
          </span>
          <span>正在准备回复…</span>
        </div>
      )}
      <AttachmentGrid attachments={message.attachments} />
      <UsageFooter message={message} />
    </div>
  );
}
