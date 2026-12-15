import type { ReactNode } from 'react';
import { Button, Flex, Typography } from 'antd';
import { Prompts, Welcome } from '@ant-design/x';
import type { PromptsItemType } from '@ant-design/x';
import {
  BulbOutlined,
  FileTextOutlined,
  PlusOutlined,
  ThunderboltOutlined,
} from '@ant-design/icons';
import { BrandMark } from './BrandMark';

interface PromptAction {
  key: string;
  label: string;
  description: string;
  icon: ReactNode;
  prompt: string;
}

const PROMPT_ACTIONS: PromptAction[] = [
  {
    key: 'clarify',
    label: '帮我选一个下一步方案',
    description: '体验 Clarify 选择卡片',
    icon: <BulbOutlined />,
    prompt: '帮我选一个下一步方案',
  },
  {
    key: 'queue',
    label: '总结一下 daemon 的队列设计',
    description: '体验推理、工具调用与流式输出',
    icon: <ThunderboltOutlined />,
    prompt: '总结一下 daemon 的队列设计',
  },
  {
    key: 'weekly',
    label: '把最近的改动整理成周报',
    description: '体验 Markdown、表格与代码块',
    icon: <FileTextOutlined />,
    prompt: '把最近的改动整理成周报',
  },
];

export function EmptyState({ onPrompt }: { onPrompt: (prompt: string) => void }) {
  const items: PromptsItemType[] = PROMPT_ACTIONS.map((action) => ({
    key: action.key,
    label: action.label,
    description: action.description,
    icon: action.icon,
  }));

  return (
    <Flex vertical align="center" gap={18} className="empty-state">
      <Welcome
        variant="borderless"
        icon={<BrandMark size={64} />}
        title="有什么可以帮你？"
        description="WebUI 会话独立于 Telegram；技能、记忆、模型与预设完全共享。"
      />
      <Prompts
        className="empty-prompts"
        title="试试这些"
        vertical
        items={items}
        onItemClick={({ data }) => {
          const action = PROMPT_ACTIONS.find((item) => item.key === data.key);
          if (action) onPrompt(action.prompt);
        }}
      />
      <Typography.Text type="secondary" style={{ fontSize: 12 }}>
        发送「帮我选一个下一步方案」可以体验 Clarify 选择卡片
      </Typography.Text>
    </Flex>
  );
}

export function NoConversation({ onNew }: { onNew: () => void }) {
  return (
    <Flex vertical align="center" gap={18} className="empty-state">
      <Welcome
        variant="borderless"
        icon={<BrandMark size={64} />}
        title="开始一个新的会话"
        description="WebUI 会话列表与 Telegram 完全隔离，共享技能与记忆。"
        extra={
          <Button type="primary" size="large" icon={<PlusOutlined />} onClick={onNew}>
            新建会话
          </Button>
        }
      />
    </Flex>
  );
}
