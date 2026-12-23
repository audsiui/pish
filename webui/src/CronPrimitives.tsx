import type { ReactNode } from 'react';
import {
  Avatar,
  Card,
  Descriptions,
  Flex,
  Space,
  Tag,
  Typography,
  theme,
} from 'antd';
import {
  MessageOutlined,
  SyncOutlined,
  UnorderedListOutlined,
  UserOutlined,
} from '@ant-design/icons';
import { AnimatePresence, motion } from 'motion/react';
import { AttachmentGrid } from './AttachmentGrid';
import { AssistantTurn } from './AssistantTurn';
import { Markdown } from './Markdown';
import { EASE_OUT } from './motionUi';
import {
  deliveryTargetLabel,
  formatTime,
  jobStateLabel,
  jobStatusColor,
} from './cronFormat';
import type { ChatMessage, CronJobInfo } from './types';

async function noopClarifyAnswer(): Promise<void> {
  // Cron transcripts are read-only; any historical clarify card is settled.
}

export function MotionActionLabel({ text }: { text: string }) {
  return (
    <AnimatePresence mode="wait" initial={false}>
      <motion.span
        key={text}
        initial={{ opacity: 0, y: 2 }}
        animate={{ opacity: 1, y: 0 }}
        exit={{ opacity: 0, y: -2 }}
        transition={{ duration: 0.12, ease: EASE_OUT }}
        style={{ display: 'inline-block' }}
      >
        {text}
      </motion.span>
    </AnimatePresence>
  );
}

export function PaneHeader({
  icon,
  title,
  subtitle,
  action,
}: {
  icon: ReactNode;
  title: string;
  subtitle?: string;
  action?: ReactNode;
}) {
  const { token } = theme.useToken();
  return (
    <Flex
      align="center"
      justify="space-between"
      gap={12}
      style={{ padding: '14px 16px 10px', flex: 'none' }}
    >
      <Flex align="center" gap={10} style={{ minWidth: 0 }}>
        <Avatar
          shape="square"
          size={36}
          icon={icon}
          style={{
            flex: 'none',
            background: token.colorPrimaryBg,
            color: token.colorPrimary,
            borderRadius: token.borderRadiusLG,
            fontSize: 17,
          }}
        />
        <Flex vertical gap={2} style={{ minWidth: 0 }}>
          <Typography.Text strong ellipsis style={{ fontSize: 15 }}>
            {title}
          </Typography.Text>
          {subtitle && (
            <Typography.Text type="secondary" ellipsis className="ui-text-meta">
              {subtitle}
            </Typography.Text>
          )}
        </Flex>
      </Flex>
      {action}
    </Flex>
  );
}

export function PaneState({ children }: { children: ReactNode }) {
  return (
    <Flex
      flex={1}
      align="center"
      justify="center"
      style={{ minHeight: 0, overflowY: 'auto', padding: '8px 16px 16px' }}
    >
      {children}
    </Flex>
  );
}

export function JobDetailCard({ job }: { job: CronJobInfo }) {
  const items = [
    { key: 'schedule', label: '调度', children: job.schedule || '—' },
    {
      key: 'next',
      label: '下次运行',
      children: job.nextRunAt ? formatTime(job.nextRunAt) : '—',
    },
    { key: 'deliver', label: '投递目标', children: deliveryTargetLabel(job.deliver) },
    ...(job.skills && job.skills.length > 0
      ? [{ key: 'skills', label: '技能', children: job.skills.join(' / ') }]
      : []),
    ...(job.noAgent
      ? [{ key: 'mode', label: '执行方式', children: '脚本任务' }]
      : []),
  ];
  return (
    <Card
      size="small"
      className="cron-job-detail"
      title={
        <Space size={8} wrap>
          <Typography.Text strong>任务请求</Typography.Text>
          {job.running ? (
            <Tag
              color="processing"
              variant="filled"
              icon={<SyncOutlined spin />}
              style={{ margin: 0 }}
            >
              运行中
            </Tag>
          ) : (
            <Tag color={jobStatusColor(job.state)} variant="filled" style={{ margin: 0 }}>
              {jobStateLabel(job.state)}
            </Tag>
          )}
        </Space>
      }
      styles={{ body: { padding: 16 } }}
    >
      <Flex vertical gap={12}>
        <Descriptions size="small" column={{ xs: 1, sm: 2 }} colon={false} items={items} />
        <Flex vertical gap={6}>
          <Typography.Text type="secondary" className="ui-text-meta" style={{ fontWeight: 600 }}>
            完整请求
          </Typography.Text>
          {job.prompt ? (
            <Typography.Paragraph
              style={{
                margin: 0,
                whiteSpace: 'pre-wrap',
                overflowWrap: 'anywhere',
              }}
            >
              {job.prompt}
            </Typography.Paragraph>
          ) : !job.script && !job.noAgent ? (
            <Typography.Text type="secondary">（无提示词）</Typography.Text>
          ) : null}
          {job.script && (
            <Flex vertical gap={6}>
              <Typography.Text type="secondary" className="ui-text-meta" style={{ fontWeight: 600 }}>
                脚本
              </Typography.Text>
              <pre className="cron-job-script">{job.script}</pre>
            </Flex>
          )}
        </Flex>
      </Flex>
    </Card>
  );
}

export function Transcript({ messages }: { messages: ChatMessage[] }) {
  const { token } = theme.useToken();
  return (
    <Flex vertical gap={12} className="cron-transcript">
      {messages.map((message) => {
        if (message.role === 'user') {
          return (
            <Card key={message.id} size="small" styles={{ body: { padding: 12 } }}>
              <Flex vertical gap={8}>
                <Space size={6}>
                  <Avatar
                    shape="square"
                    size={20}
                    icon={<UserOutlined />}
                    style={{ background: token.colorFillTertiary, color: token.colorTextSecondary }}
                  />
                  <Typography.Text type="secondary" className="ui-text-meta">
                    用户
                  </Typography.Text>
                </Space>
                <Typography.Paragraph style={{ margin: 0, whiteSpace: 'pre-wrap' }}>
                  {message.text}
                </Typography.Paragraph>
                <AttachmentGrid attachments={message.attachments} compact />
              </Flex>
            </Card>
          );
        }
        if (message.role === 'system') {
          return (
            <Card key={message.id} size="small" styles={{ body: { padding: 12 } }}>
              <Flex vertical gap={8}>
                <Space size={6}>
                  <Avatar
                    shape="square"
                    size={20}
                    icon={<UnorderedListOutlined />}
                    style={{ background: token.colorFillTertiary, color: token.colorTextSecondary }}
                  />
                  <Typography.Text type="secondary" className="ui-text-meta">
                    系统
                  </Typography.Text>
                </Space>
                <Markdown text={message.text} />
              </Flex>
            </Card>
          );
        }
        return (
          <Card key={message.id} size="small" styles={{ body: { padding: 12 } }}>
            <Flex vertical gap={8}>
              <Space size={6}>
                <Avatar
                  shape="square"
                  size={20}
                  icon={<MessageOutlined />}
                  style={{ background: token.colorPrimaryBg, color: token.colorPrimary }}
                />
                <Typography.Text type="secondary" className="ui-text-meta">
                  助手
                </Typography.Text>
              </Space>
              <AssistantTurn message={message} onClarifyAnswer={noopClarifyAnswer} readOnly />
            </Flex>
          </Card>
        );
      })}
    </Flex>
  );
}
