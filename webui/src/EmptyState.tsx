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
    key: 'structure',
    label: '梳理一下当前项目的结构',
    description: '阅读目录与入口文件，说明各模块的职责',
    icon: <BulbOutlined />,
    prompt: '梳理一下当前项目的结构',
  },
  {
    key: 'review',
    label: '审查最近的代码改动',
    description: '检查未提交或近期的变更，找出潜在 bug 与风险',
    icon: <ThunderboltOutlined />,
    prompt: '审查最近的代码改动',
  },
  {
    key: 'weekly',
    label: '把最近的改动整理成周报',
    description: '汇总近期提交与变更，输出结构清晰的中文周报',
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
        title="试试这些（点击填入输入框，可修改后发送）"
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
