import { useState, type ReactNode } from 'react';
import { Alert, Button, Typography } from 'antd';
import {
  BellOutlined,
  DownOutlined,
  FileTextOutlined,
  InfoCircleOutlined,
  UpOutlined,
  WarningOutlined,
} from '@ant-design/icons';
import { Markdown } from './Markdown';
import type { NoticeTone } from './types';

interface ParsedNotice {
  title: string;
  body: string;
  icon: ReactNode;
}

function parseNotice(text: string, tone?: NoticeTone | null): ParsedNotice {
  const noticePrefix = '后台任务通知\n\n';
  if (text.startsWith(noticePrefix)) {
    return {
      title: '后台任务通知',
      body: text.slice(noticePrefix.length),
      icon: <BellOutlined />,
    };
  }
  const summaryPrefix = '上下文摘要（早期对话已压缩）\n\n';
  if (text.startsWith(summaryPrefix)) {
    return {
      title: '上下文摘要',
      body: text.slice(summaryPrefix.length),
      icon: <FileTextOutlined />,
    };
  }
  const reviewPrefix = '后台自审\n\n';
  if (text.startsWith(reviewPrefix)) {
    return {
      title: '后台自审',
      body: text.slice(reviewPrefix.length),
      icon: <InfoCircleOutlined />,
    };
  }
  if (tone === 'error') {
    return { title: '错误', body: text, icon: <WarningOutlined /> };
  }
  if (tone === 'warn') {
    return { title: '提示', body: text, icon: <WarningOutlined /> };
  }
  return { title: '系统消息', body: text, icon: <InfoCircleOutlined /> };
}

export function SystemNoticeCard({
  text,
  tone,
}: {
  text: string;
  tone?: NoticeTone | null;
}) {
  const [expanded, setExpanded] = useState(false);
  const parsed = parseNotice(text, tone);
  const collapsible = parsed.body.length > 800 || parsed.body.split('\n').length > 14;
  const alertType = tone === 'error' ? 'error' : tone === 'warn' ? 'warning' : 'info';

  return (
    <Alert
      className="system-notice-alert"
      type={alertType}
      variant="filled"
      showIcon
      icon={parsed.icon}
      title={
        <Typography.Text strong style={{ fontSize: 13.5 }}>
          {parsed.title}
        </Typography.Text>
      }
      action={
        collapsible ? (
          <Button
            type="link"
            size="small"
            aria-expanded={expanded}
            icon={expanded ? <UpOutlined /> : <DownOutlined />}
            onClick={() => setExpanded((value) => !value)}
            className="ui-text-meta"
            style={{ paddingInline: 0 }}
          >
            {expanded ? '收起' : '展开全部'}
          </Button>
        ) : undefined
      }
      description={
        parsed.body.trim() ? (
          <div
            className={`system-notice-body${collapsible && !expanded ? ' is-collapsed' : ''}`}
          >
            <Markdown text={parsed.body} />
          </div>
        ) : undefined
      }
    />
  );
}
