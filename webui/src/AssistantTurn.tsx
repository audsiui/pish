import { memo, useEffect, useRef, useState, type ReactNode } from 'react';
import {
  Alert,
  App as AntdApp,
  Avatar,
  Button,
  Card,
  Checkbox,
  Collapse,
  Flex,
  Input,
  Radio,
  Spin,
  Tabs,
  Tag,
  Tooltip,
  Typography,
  theme,
} from 'antd';
import { Think } from '@ant-design/x';
import {
  CheckCircleFilled,
  ClockCircleOutlined,
  CloseCircleFilled,
  CodeOutlined,
  CopyOutlined,
  DeleteOutlined,
  EditOutlined,
  FileTextOutlined,
  LineHeightOutlined,
  LoadingOutlined,
  PaperClipOutlined,
  QuestionCircleOutlined,
  ReadOutlined,
  ReloadOutlined,
  SearchOutlined,
  SyncOutlined,
  ThunderboltOutlined,
} from '@ant-design/icons';
import { AttachmentGrid } from './AttachmentGrid';
import { Markdown } from './Markdown';
import { ToolInputCard } from './ToolInputCard';
import {
  formatCacheHitRate,
  formatCost,
  formatDurationMs,
  formatTokens,
} from './format';
import { useNow } from './hooks/useNow';
import { describeError } from './utils/errors';
import { LOCALE, TERMS, retryReasonLabel } from './messages';
import type {
  AssistantActivity,
  AssistantMessage,
  ClarifyChoiceInfo,
  ClarifyPart,
  ReasoningPart,
  TextPart,
  ToolPart,
} from './types';

const TOOL_META: Record<string, { label: string; icon: ReactNode }> = {
  terminal: { label: '运行命令', icon: <CodeOutlined /> },
  shell: { label: '运行命令', icon: <CodeOutlined /> },
  process: { label: TERMS.backgroundTerminal, icon: <ThunderboltOutlined /> },
  read_file: { label: '读取文件', icon: <ReadOutlined /> },
  write_file: { label: '写入文件', icon: <FileTextOutlined /> },
  patch: { label: '修改文件', icon: <EditOutlined /> },
  list_files: { label: '列出文件', icon: <FileTextOutlined /> },
  search_files: { label: '搜索文件', icon: <SearchOutlined /> },
  view_image: { label: '查看图片', icon: <FileTextOutlined /> },
  send_file: { label: '发送文件', icon: <PaperClipOutlined /> },
  session_search: { label: '搜索会话', icon: <SearchOutlined /> },
  session_delete: { label: '删除会话', icon: <DeleteOutlined /> },
  delegate_task: { label: '委派任务', icon: <ThunderboltOutlined /> },
  cronjob_manage: { label: '计划任务', icon: <ClockCircleOutlined /> },
  todo_list: { label: '任务清单', icon: <CheckCircleFilled /> },
  memory: { label: '更新记忆', icon: <FileTextOutlined /> },
  memory_search: { label: '搜索记忆', icon: <SearchOutlined /> },
  memory_view: { label: '读取记忆', icon: <ReadOutlined /> },
  memory_list: { label: '记忆列表', icon: <ReadOutlined /> },
  memory_manage: { label: '管理记忆库', icon: <EditOutlined /> },
  skill_view: { label: '查看技能', icon: <ReadOutlined /> },
  skills_list: { label: '技能列表', icon: <ReadOutlined /> },
  skill_manage: { label: '管理技能', icon: <EditOutlined /> },
  clarify: { label: '提问确认', icon: <QuestionCircleOutlined /> },
};

const ActivityStatus = memo(function ActivityStatus({
  activity,
}: {
  activity: AssistantActivity;
}) {
  const { token } = theme.useToken();
  const now = useNow(true);
  const elapsedSeconds = Math.max(0, Math.floor((now - activity.startedAtMs) / 1000));
  let icon: ReactNode = <LoadingOutlined spin style={{ color: token.colorPrimary }} />;
  let label: string;
  let meta = '';

  switch (activity.kind) {
    case 'waiting':
      label = '正在等待模型响应…';
      meta = elapsedSeconds >= 2 ? `已等待 ${elapsedSeconds} 秒` : '';
      break;
    case 'retrying': {
      icon = <SyncOutlined spin style={{ color: token.colorWarning }} />;
      const reason = retryReasonLabel(activity.reason);
      const attempts = `第 ${activity.attempt}/${activity.maxAttempts} 次尝试`;
      label =
        activity.reason === 'truncated'
          ? `回复被截断，正在续写（${attempts}）`
          : activity.reason === 'empty_response'
            ? `模型返回空回复，准备重试（${attempts}）`
            : `模型请求失败（${reason}），准备重试（${attempts}）`;
      const remainingMs = activity.startedAtMs + activity.delayMs - now;
      meta =
        activity.delayMs > 0 && remainingMs > 0
          ? `${Math.ceil(remainingMs / 1000)} 秒后重试`
          : '正在重试…';
      break;
    }
    case 'compacting': {
      const phaseLabel = activity.phase === 'post_tool' ? '工具结果后' : '发送请求前';
      label = '正在压缩上下文…';
      meta = `${phaseLabel} · 约 ${formatTokens(activity.beforeTokens)} tokens · 已用 ${elapsedSeconds} 秒`;
      break;
    }
  }

  return (
    <Flex
      align="center"
      wrap="wrap"
      gap={8}
      className={`ai-activity ai-activity-${activity.kind}`}
      role="status"
      aria-live="polite"
    >
      <span className="ai-activity-icon" aria-hidden="true">
        {icon}
      </span>
      <Typography.Text type="secondary" className="ai-activity-label">
        {label}
      </Typography.Text>
      {meta && (
        <Typography.Text type="secondary" className="ai-activity-meta" aria-hidden="true">
          {meta}
        </Typography.Text>
      )}
    </Flex>
  );
});

const ReasoningBlock = memo(function ReasoningBlock({ part }: { part: ReasoningPart }) {
  const [expanded, setExpanded] = useState(part.streaming);
  const wasStreaming = useRef(part.streaming);
  const userToggledRef = useRef(false);
  const wrapperRef = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (wasStreaming.current && !part.streaming && !userToggledRef.current) {
      setExpanded(false);
    }
    wasStreaming.current = part.streaming;
  }, [part.streaming]);

  useEffect(() => {
    const trigger = wrapperRef.current?.querySelector<HTMLElement>(
      '.ant-think-status-wrapper',
    );
    if (!trigger) return;
    trigger.tabIndex = 0;
    trigger.setAttribute('role', 'button');
    trigger.setAttribute('aria-expanded', String(expanded));
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Enter' && event.key !== ' ') return;
      event.preventDefault();
      trigger.click();
    };
    trigger.addEventListener('keydown', onKeyDown);
    return () => trigger.removeEventListener('keydown', onKeyDown);
  }, [expanded, part.streaming]);

  const title = part.streaming
    ? '正在思考…'
    : part.durationMs != null
      ? `已思考 ${formatDurationMs(part.durationMs)}`
      : '已思考';
  return (
    <div ref={wrapperRef} className="reasoning-block-wrap">
      <Think
        className="reasoning-block"
        title={title}
        loading={part.streaming}
        blink={part.streaming}
        expanded={expanded}
        onExpand={(next) => {
          userToggledRef.current = true;
          setExpanded(next);
        }}
        destroyOnHidden={false}
      >
        <Typography.Paragraph
          className="reasoning-text"
          style={{ margin: 0, whiteSpace: 'pre-wrap', color: 'inherit' }}
        >
          {part.text || '…'}
        </Typography.Paragraph>
      </Think>
    </div>
  );
});

function hasToolInput(argumentsText: string): boolean {
  const trimmed = argumentsText.trim();
  if (!trimmed || trimmed === '{}') return false;
  try {
    const parsed: unknown = JSON.parse(trimmed);
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
      return Object.keys(parsed).length > 0;
    }
  } catch {
    // Partial streaming arguments still count as input once non-empty.
  }
  return true;
}

/** Short human-readable hint extracted from tool arguments for the collapsed header. */
function toolArgumentSummary(argumentsText: string): string {
  const trimmed = argumentsText.trim();
  if (!trimmed || trimmed === '{}') return '';
  let summary = '';
  try {
    const parsed: unknown = JSON.parse(trimmed);
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
      const record = parsed as Record<string, unknown>;
      if (Object.keys(record).length === 0) return '';
      const preferredKeys = [
        'command',
        'cmd',
        'path',
        'file_path',
        'filePath',
        'pattern',
        'query',
        'url',
        'goal',
        'target',
        'name',
        'description',
      ];
      for (const key of preferredKeys) {
        const value = record[key];
        if (typeof value === 'string' && value.trim()) {
          summary = value.trim();
          break;
        }
      }
    }
  } catch {
    // Arguments may still be streaming or non-JSON; fall back to the first line.
  }
  if (!summary) summary = trimmed.split(/\r?\n/)[0] ?? '';
  const singleLine = summary.replace(/\s+/g, ' ').trim();
  return singleLine.length > 80 ? `${singleLine.slice(0, 79)}…` : singleLine;
}

const ToolOutputBox = memo(function ToolOutputBox({
  output,
  status,
  wrap = true,
}: {
  output: NonNullable<ToolPart['output']>;
  status: ToolPart['status'];
  wrap?: boolean;
}) {
  return (
    <div className={`tool-output-box${status === 'error' ? ' is-error' : ''}`}>
      <pre className={`tool-output-code${wrap ? '' : ' is-pre'}`} tabIndex={0}>
        {output.text}
      </pre>
      {output.truncated && (
        <div className="tool-output-footer">
          输出过长，仅显示前 {output.text.length.toLocaleString(LOCALE)} 字符（共{' '}
          {output.totalChars.toLocaleString(LOCALE)} 字符），复制按钮只复制可见节选
        </div>
      )}
    </div>
  );
});

const ToolCard = memo(function ToolCard({
  part,
  autoExpandOnError = false,
}: {
  part: ToolPart;
  autoExpandOnError?: boolean;
}) {
  const { token } = theme.useToken();
  const { message: toast } = AntdApp.useApp();
  // `null` = follow status defaults: failed tool calls open on the output tab
  // so the error is visible immediately; explicit user toggles win afterwards.
  const [userOpen, setUserOpen] = useState<boolean | null>(null);
  const [userTab, setUserTab] = useState<'input' | 'output' | null>(null);
  const [copied, setCopied] = useState(false);
  const [wrapOutput, setWrapOutput] = useState(true);
  const meta = TOOL_META[part.name] ?? { label: part.name, icon: <ThunderboltOutlined /> };
  const statusLabel =
    part.status === 'running'
      ? '工具执行中'
      : part.status === 'ok'
        ? '工具执行成功'
        : '工具执行失败';
  const statusIcon = (
    <span className="tool-status-icon" role="img" aria-label={statusLabel}>
      {part.status === 'running' ? (
        <LoadingOutlined spin aria-hidden="true" style={{ color: token.colorPrimary }} />
      ) : part.status === 'ok' ? (
        <CheckCircleFilled aria-hidden="true" style={{ color: token.colorSuccess }} />
      ) : (
        <CloseCircleFilled aria-hidden="true" style={{ color: token.colorError }} />
      )}
    </span>
  );
  const duration = part.durationMs != null ? formatDurationMs(part.durationMs) : '';
  const argumentsText = part.arguments ?? '';
  const hasInput = hasToolInput(argumentsText);
  const attachments = part.attachments ?? [];
  const hasAttachments = attachments.length > 0;
  const output = part.output && part.output.text.length > 0 ? part.output : undefined;
  const hasOutput = Boolean(output);
  const hasOutputTab = hasOutput || hasAttachments;
  const hasDetail = hasInput || hasOutputTab;
  const isFailed = part.status === 'error';
  // Only the latest failed tool call auto-opens; explicit user toggles win.
  const open = userOpen ?? (isFailed && hasDetail && autoExpandOnError);
  const defaultTab: 'input' | 'output' =
    isFailed && hasOutput ? 'output' : hasInput ? 'input' : 'output';
  const effectiveTab: 'input' | 'output' =
    hasInput && hasOutputTab ? (userTab ?? defaultTab) : hasInput ? 'input' : 'output';
  const summary = toolArgumentSummary(argumentsText);

  const copyOutput = async () => {
    if (!output) return;
    try {
      await navigator.clipboard.writeText(output.text);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      toast.error('复制失败，请手动选择内容复制');
    }
  };

  const outputExtras = output ? (
    <Flex align="center" gap={4}>
      <Typography.Text type="secondary" className="ui-text-meta">
        {output.totalChars.toLocaleString(LOCALE)} 字符
      </Typography.Text>
      <Tooltip
        title={wrapOutput ? '当前：自动换行，点击切换横向滚动' : '当前：横向滚动，点击切换自动换行'}
      >
        <Button
          type="text"
          size="small"
          className="tool-output-copy tool-wrap-toggle"
          icon={<LineHeightOutlined />}
          aria-label="切换代码换行"
          aria-pressed={wrapOutput}
          onClick={() => setWrapOutput((value) => !value)}
        />
      </Tooltip>
      <Button
        type="text"
        size="small"
        className="tool-output-copy"
        icon={copied ? <CheckCircleFilled /> : <CopyOutlined />}
        title={output.truncated ? '仅复制当前可见的输出节选' : '复制完整输出'}
        onClick={() => void copyOutput()}
      >
        {copied ? '已复制' : output.truncated ? '复制节选' : '复制'}
      </Button>
    </Flex>
  ) : null;

  const outputPane = (
    <div className="tool-output-pane">
      {output && <ToolOutputBox output={output} status={part.status} wrap={wrapOutput} />}
      {hasAttachments && <AttachmentGrid attachments={attachments} />}
    </div>
  );

  const header = (
    <Flex align="center" gap={8} className="tool-card-header" style={{ minWidth: 0, width: '100%' }}>
      <Avatar
        shape="square"
        size={24}
        icon={meta.icon}
        style={{
          flex: 'none',
          background: token.colorFillTertiary,
          color: token.colorTextSecondary,
        }}
      />
      <Typography.Text
        strong
        title={part.name}
        className="tool-card-title"
        style={{ fontSize: 13, flex: 'none' }}
      >
        {part.status === 'running' ? `${meta.label}中…` : meta.label}
      </Typography.Text>
      {summary && summary !== part.name && (
        <Typography.Text
          type="secondary"
          ellipsis={{ tooltip: summary }}
          className="ui-text-meta tool-card-summary"
        >
          {summary}
        </Typography.Text>
      )}
      <Flex align="center" gap={6} style={{ marginLeft: 'auto', flex: 'none' }}>
        {duration && (
          <Typography.Text type="secondary" className="ui-text-meta">
            {duration}
          </Typography.Text>
        )}
        {statusIcon}
      </Flex>
    </Flex>
  );

  if (!hasDetail) {
    return (
      <Card
        size="small"
        className={`tool-card tool-${part.status}`}
        styles={{ body: { padding: '8px 10px' } }}
      >
        {header}
      </Card>
    );
  }

  let body: ReactNode;
  if (hasInput && hasOutputTab) {
    const outputLabel = (
      <span className="tool-tab-label">
        输出
        {part.status === 'error' && <span className="tool-tab-flag is-error">失败</span>}
        {output?.truncated && <span className="tool-tab-flag">已截断</span>}
      </span>
    );
    body = (
      <Tabs
        size="small"
        className="tool-detail-tabs"
        activeKey={effectiveTab}
        onChange={(key) => setUserTab(key === 'output' ? 'output' : 'input')}
        tabBarExtraContent={effectiveTab === 'output' ? outputExtras : null}
        items={[
          {
            key: 'input',
            label: '输入',
            children: (
              <ToolInputCard name={part.name} argumentsText={argumentsText} />
            ),
          },
          {
            key: 'output',
            label: outputLabel,
            children: outputPane,
          },
        ]}
      />
    );
  } else if (hasInput) {
    body = <ToolInputCard name={part.name} argumentsText={argumentsText} />;
  } else {
    body = (
      <div className="tool-output-pane">
        <div className="tool-output-header">
          <span className="tool-input-section-label">
            输出{part.status === 'error' ? '（失败）' : ''}
          </span>
          {outputExtras}
        </div>
        {output && <ToolOutputBox output={output} status={part.status} wrap={wrapOutput} />}
        {hasAttachments && <AttachmentGrid attachments={attachments} />}
      </div>
    );
  }

  return (
    <Collapse
      ghost
      size="small"
      className={`tool-card tool-${part.status}`}
      style={{
        border: `1px solid ${token.colorBorderSecondary}`,
        borderRadius: token.borderRadiusLG,
        background: token.colorFillQuaternary,
      }}
      activeKey={open ? ['input'] : []}
      onChange={(keys) => {
        const active = Array.isArray(keys) ? keys : [keys];
        setUserOpen(active.includes('input'));
      }}
      items={[
        {
          key: 'input',
          label: header,
          children: body,
        },
      ]}
    />
  );
});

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

function ClarifyChoiceBody({
  choice,
  recommended,
}: {
  choice: ClarifyChoiceInfo;
  recommended: boolean;
}) {
  return (
    <Flex vertical gap={4} style={{ minWidth: 0 }}>
      <Flex align="center" gap={6} wrap>
        <div className="clarify-choice-label">
          <Markdown text={choice.label} />
        </div>
        {recommended && (
          <Tag color="blue" style={{ margin: 0 }}>
            推荐
          </Tag>
        )}
      </Flex>
      {choice.description && (
        <div className="clarify-choice-desc">
          <Markdown text={choice.description} />
        </div>
      )}
      {choice.preview && (
        <div className="clarify-choice-preview">
          <Markdown text={choice.preview} />
        </div>
      )}
    </Flex>
  );
}

function clarifyInteractiveTarget(target: EventTarget | null): boolean {
  return (
    target instanceof Element &&
    Boolean(
      target.closest(
        'a, button, input, textarea, select, summary, .md-table-wrap, [role="button"], [contenteditable="true"]',
      ),
    )
  );
}

const ClarifyCard = memo(function ClarifyCard({
  part,
  onAnswer,
  readOnly = false,
}: {
  part: ClarifyPart;
  onAnswer: (clarifyId: string, values: string[]) => Promise<void>;
  readOnly?: boolean;
}) {
  const { token } = theme.useToken();
  const [selected, setSelected] = useState<number[]>(part.selected ?? []);
  const [otherOpen, setOtherOpen] = useState(false);
  const [otherText, setOtherText] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [lastValues, setLastValues] = useState<string[] | null>(null);
  const cardScrollRef = useRef<HTMLDivElement | null>(null);
  const choices = part.choices ?? [];

  useEffect(() => {
    // A failed submit puts the error Alert at the top of the scroll area; bring
    // it into view even if the user had scrolled down through long choices.
    if (!error) return;
    const scrollArea = cardScrollRef.current;
    if (scrollArea) scrollArea.scrollTop = 0;
  }, [error]);

  if (part.state === 'settled') {
    const answered = part.reason === 'answered';
    return (
      <Card size="small" className={`clarify-card clarify-settled ${answered ? 'is-answered' : ''}`}>
        <Flex vertical gap={6}>
          <Flex align="center" gap={6}>
            {answered ? (
              <CheckCircleFilled style={{ color: token.colorSuccess }} />
            ) : (
              <ClockCircleOutlined style={{ color: token.colorTextTertiary }} />
            )}
            <Typography.Text strong>需要确认</Typography.Text>
            {part.total > 1 && (
              <Tag style={{ margin: 0 }}>
                {part.index}/{part.total}
              </Tag>
            )}
          </Flex>
          <div className="clarify-question">
            <Markdown text={part.question} />
          </div>
          <Typography.Text type={answered ? 'success' : 'secondary'}>
            {clarifySettledText(part)}
          </Typography.Text>
        </Flex>
      </Card>
    );
  }

  if (readOnly) {
    const recommendedFirst = choices.length > 1;
    return (
      <Card size="small" className="clarify-card clarify-readonly">
        <Flex vertical gap={10}>
          <Flex align="center" gap={6} wrap>
            <Avatar
              shape="square"
              size={24}
              icon={<QuestionCircleOutlined />}
              style={{ background: token.colorFillTertiary, color: token.colorTextSecondary }}
            />
            <Typography.Text strong>历史待回答（只读）</Typography.Text>
            {part.total > 1 && (
              <Tag style={{ margin: 0 }}>
                {part.index}/{part.total}
              </Tag>
            )}
          </Flex>
          <div className="clarify-question">
            <Markdown text={part.question} />
          </div>
          {choices.length > 0 && (
            <Flex vertical gap={8} role="group" aria-label="历史选项">
              {choices.map((choice, index) => (
                <div
                  key={`${index}-${choice.label}`}
                  className={`clarify-choice is-readonly${index === 0 && recommendedFirst ? ' is-recommended' : ''}`}
                >
                  <div className="clarify-choice-body">
                    <ClarifyChoiceBody
                      choice={choice}
                      recommended={index === 0 && recommendedFirst}
                    />
                  </div>
                </div>
              ))}
            </Flex>
          )}
          <Typography.Text type="secondary" className="ui-text-meta">
            这是只读转录中的历史问题，无法再提交回答。
          </Typography.Text>
        </Flex>
      </Card>
    );
  }

  const submit = async (values: string[]) => {
    if (busy) return;
    setBusy(true);
    setError(null);
    setLastValues(values);
    try {
      await onAnswer(part.clarifyId, values);
    } catch (err) {
      setError(describeError(err, '提交回答失败'));
    } finally {
      setBusy(false);
    }
  };

  const toggle = (index: number) => {
    setError(null);
    setSelected((prev) =>
      prev.includes(index) ? prev.filter((item) => item !== index) : [...prev, index],
    );
  };

  const selectSingle = (index: number) => {
    setError(null);
    setSelected([index]);
  };

  const submitSelected = () => {
    const values = selected.map((index) => choices[index]?.label ?? '').filter(Boolean);
    if (values.length > 0) void submit(values);
  };

  const submitOther = () => {
    const value = otherText.trim();
    if (!value) return;
    if (part.multiSelect) {
      const chosen = selected.map((index) => choices[index]?.label ?? '').filter(Boolean);
      void submit([...chosen, value]);
    } else {
      void submit([value]);
    }
  };

  /* eslint-disable jsx-a11y/click-events-have-key-events, jsx-a11y/no-static-element-interactions */
  const choiceNodes = choices.map((choice, index) => {
    const recommended = index === 0 && choices.length > 1;
    const isSelected = selected.includes(index);
    const selectChoice = () => {
      if (busy) return;
      if (part.multiSelect) toggle(index);
      else selectSingle(index);
    };
    const className = `clarify-choice${recommended ? ' is-recommended' : ''}${
      isSelected ? ' is-selected' : ''
    }${busy ? ' is-disabled' : ''}`;
    const choiceText = choice.label
      .replace(/[#*`>_~[\]]/g, '')
      .replace(/\s+/g, ' ')
      .trim()
      .slice(0, 80);
    const choiceAriaLabel = choiceText
      ? `选择选项 ${index + 1}：${choiceText}`
      : `选择选项 ${index + 1}`;
    return (
      <div
        key={`${index}-${choice.label}`}
        className={className}
        onClick={(event) => {
          if (
            clarifyInteractiveTarget(event.target) ||
            (event.target instanceof Element &&
              Boolean(event.target.closest('.clarify-choice-control')))
          ) {
            return;
          }
          selectChoice();
        }}
      >
        <div className="clarify-choice-control">
          {part.multiSelect ? (
            <Checkbox
              checked={isSelected}
              disabled={busy}
              aria-label={choiceAriaLabel}
              onChange={() => toggle(index)}
            />
          ) : (
            <Radio value={index} disabled={busy} aria-label={choiceAriaLabel} />
          )}
        </div>
        <div className="clarify-choice-body">
          <ClarifyChoiceBody choice={choice} recommended={recommended} />
        </div>
      </div>
    );
  });
  /* eslint-enable jsx-a11y/click-events-have-key-events, jsx-a11y/no-static-element-interactions */

  return (
    <Card size="small" className="clarify-card clarify-pending" data-clarify-id={part.clarifyId}>
      <div className="clarify-card-inner">
        <div className="clarify-card-scroll" ref={cardScrollRef}>
          <div className="clarify-card-head">
            <Flex vertical gap={8}>
              <Flex align="center" gap={6}>
                <Avatar
                  shape="square"
                  size={24}
                  icon={<QuestionCircleOutlined />}
                  style={{ background: token.colorPrimaryBg, color: token.colorPrimary }}
                />
                <Typography.Text strong>需要你的确认</Typography.Text>
                {part.total > 1 && (
                  <Tag style={{ margin: 0 }}>
                    {part.index}/{part.total}
                  </Tag>
                )}
              </Flex>
              <div className="clarify-question">
                <Markdown text={part.question} />
              </div>
            </Flex>
            {error && (
              <Alert
                type="error"
                showIcon
                title="提交回答失败"
                description={error}
                action={
                  <Button
                    size="small"
                    disabled={busy || lastValues === null}
                    onClick={() => {
                      if (lastValues) void submit(lastValues);
                    }}
                  >
                    重试
                  </Button>
                }
              />
            )}
          </div>
          {choices.length > 0 &&
            (part.multiSelect ? (
              <div className="clarify-card-choices" role="group" aria-label="选项">
                <Flex vertical gap={8}>{choiceNodes}</Flex>
              </div>
            ) : (
              <Radio.Group
                className="clarify-card-choices"
                disabled={busy}
                value={selected.length > 0 ? selected[0] : undefined}
                style={{ width: '100%' }}
                onChange={(event) => {
                  const index = Number(event.target.value);
                  if (Number.isInteger(index)) selectSingle(index);
                }}
              >
                <Flex vertical gap={8} role="group" aria-label="选项">
                  {choiceNodes}
                </Flex>
              </Radio.Group>
            ))}
        </div>
        <div className="clarify-card-actions">
          {choices.length > 0 && (
            <Button
              block
              type="primary"
              size="large"
              loading={busy}
              disabled={selected.length === 0}
              onClick={submitSelected}
            >
              {part.multiSelect
                ? `提交所选${selected.length > 0 ? `（${selected.length}）` : ''}`
                : '提交所选'}
            </Button>
          )}
          {otherOpen && (
            <Flex gap={8}>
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
            </Flex>
          )}
          <Flex gap={8}>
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
          </Flex>
        </div>
      </div>
    </Card>
  );
});

const UsageFooter = memo(function UsageFooter({ message }: { message: AssistantMessage }) {
  const { message: toast } = AntdApp.useApp();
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
      toast.error('复制失败，请手动选择内容复制');
    }
  };

  const cachedTokens = usage.cachedTokens ?? 0;
  const cacheRateLabel = formatCacheHitRate(cachedTokens, usage.promptTokens);
  return (
    <Flex align="center" justify="space-between" gap={8} className="ai-footer">
      <Typography.Text
        type="secondary"
        className="ai-usage ui-text-meta"
        title={`本回合用量：输入 ${formatTokens(usage.promptTokens)}，缓存命中 ${formatTokens(
          cachedTokens,
        )}（${cacheRateLabel}），输出 ${formatTokens(
          usage.completionTokens,
        )}，估算 ${formatCost(usage.costUsd)}`}
      >
        {formatTokens(usage.promptTokens)} 输入 · 缓存 {formatTokens(cachedTokens)}（
        {cacheRateLabel}） · {formatTokens(usage.completionTokens)} 输出 ·{' '}
        {formatCost(usage.costUsd)}
      </Typography.Text>
      {message.state === 'completed' && text.trim() && (
        <Button
          type="text"
          size="small"
          className="ai-copy-btn"
          icon={copied ? <CheckCircleFilled /> : <CopyOutlined />}
          onClick={() => void copy()}
        >
          {copied ? '已复制' : '复制'}
        </Button>
      )}
    </Flex>
  );
});

export const AssistantTurn = memo(function AssistantTurn({
  message,
  onClarifyAnswer,
  onRetry,
  readOnly = false,
}: {
  message: AssistantMessage;
  onClarifyAnswer: (clarifyId: string, values: string[]) => Promise<void>;
  onRetry?: () => void;
  readOnly?: boolean;
}) {
  let lastErrorToolCallId: string | undefined;
  for (const part of message.parts) {
    if (part.kind === 'tool' && part.status === 'error') {
      lastErrorToolCallId = part.callId;
    }
  }
  return (
    <Flex vertical gap={8} className={`ai-turn ai-state-${message.state}`}>
      {message.parts.map((part, index) => {
        if (part.kind === 'reasoning') {
          return <ReasoningBlock key={`reasoning-${index}`} part={part} />;
        }
        if (part.kind === 'tool') {
          return (
            <ToolCard
              key={`tool-${part.callId}`}
              part={part}
              autoExpandOnError={part.callId === lastErrorToolCallId}
            />
          );
        }
        if (part.kind === 'notice') {
          return (
            <Alert
              key={`notice-${index}`}
              type={
                part.tone === 'info' ? 'info' : part.tone === 'error' ? 'error' : 'warning'
              }
              showIcon
              title={part.text}
            />
          );
        }
        if (part.kind === 'clarify') {
          return (
            <ClarifyCard
              key={`clarify-${part.clarifyId}`}
              part={part}
              onAnswer={onClarifyAnswer}
              readOnly={readOnly}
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
      {message.state === 'streaming' && message.activity && (
        <ActivityStatus activity={message.activity} />
      )}
      {message.state === 'streaming' && !message.activity && message.parts.length === 0 && (
        <Flex align="center" gap={8} className="ai-waiting">
          <Spin size="small" />
          <Typography.Text type="secondary">正在准备回复…</Typography.Text>
        </Flex>
      )}
      <AttachmentGrid attachments={message.attachments} />
      <UsageFooter message={message} />
      {onRetry && (message.state === 'failed' || message.state === 'interrupted') && (
        <Flex align="center" gap={8} wrap className="ai-recovery-actions">
          <Button size="small" icon={<ReloadOutlined />} onClick={onRetry}>
            重试
          </Button>
          <Typography.Text type="secondary" className="ui-text-meta">
            撤回上一条提问并重新发送
          </Typography.Text>
        </Flex>
      )}
    </Flex>
  );
});
