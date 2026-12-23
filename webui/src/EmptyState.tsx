import type { ReactNode } from 'react';
import { Button, Flex } from 'antd';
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
    description: '给出几个可选方案并说明推荐理由',
    icon: <BulbOutlined />,
    prompt: '帮我选一个下一步方案',
  },
  {
    key: 'queue',
    label: '总结一下 daemon 的队列设计',
    description: '阅读代码并梳理队列与调度逻辑',
    icon: <ThunderboltOutlined />,
    prompt: '总结一下 daemon 的队列设计',
  },
  {
    key: 'weekly',
    label: '把最近的改动整理成周报',
    description: '整理近期提交与变更，输出周报草稿',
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
        icon={<BrandMark size={64} decorative />}
        title="有什么可以帮你？"
      />
      <Prompts
        className="empty-prompts"
        title="试试这些"
        items={items}
        onItemClick={({ data }) => {
          const action = PROMPT_ACTIONS.find((item) => item.key === data.key);
          if (action) onPrompt(action.prompt);
        }}
      />
    </Flex>
  );
}

export function NoConversation({ onNew }: { onNew: () => void }) {
  return (
    <Flex vertical align="center" gap={18} className="empty-state">
      <Welcome
        variant="borderless"
        icon={<BrandMark size={64} decorative />}
        title="开始一个新的会话"
        extra={
          <Button type="primary" size="large" icon={<PlusOutlined />} onClick={onNew}>
            新建会话
          </Button>
        }
      />
    </Flex>
  );
}
