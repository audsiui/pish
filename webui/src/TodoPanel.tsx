import { useMemo, useState } from 'react';
import { Button, Card, Flex, Progress, Tag, Tooltip, Typography, theme } from 'antd';
import {
  CheckCircleFilled,
  DownOutlined,
  MinusCircleOutlined,
  RightOutlined,
  SyncOutlined,
} from '@ant-design/icons';
import type { TodoInfo } from './types';

const STATUS_LABELS: Record<string, string> = {
  pending: '待办',
  in_progress: '进行中',
  completed: '已完成',
  cancelled: '已取消',
};

function depthsFor(todos: TodoInfo[]): Map<string, number> {
  const byId = new Map(todos.map((todo) => [todo.id, todo]));
  const depths = new Map<string, number>();
  for (const todo of todos) {
    let depth = 0;
    let parent = todo.parent ?? null;
    const seen = new Set<string>([todo.id]);
    while (parent && depth < 6) {
      const parentTodo = byId.get(parent);
      if (!parentTodo || seen.has(parentTodo.id)) break;
      seen.add(parentTodo.id);
      depth += 1;
      parent = parentTodo.parent ?? null;
    }
    depths.set(todo.id, depth);
  }
  return depths;
}

export function TodoPanel({
  todos,
  running,
}: {
  todos: TodoInfo[] | undefined;
  running: boolean;
}) {
  const { token } = theme.useToken();
  const visible = useMemo(
    () => (todos ?? []).filter((todo) => todo.status !== 'cancelled'),
    [todos],
  );
  // Remember a manual expand/collapse only for the current checklist (same
  // todo ids). A new checklist falls back to "expanded while running", while
  // an explicit user toggle is no longer overwritten by running state flips.
  const listKey = visible.map((todo) => todo.id).join('\u0000');
  const [pref, setPref] = useState<{ key: string; expanded: boolean } | null>(null);
  const expanded = pref && pref.key === listKey ? pref.expanded : running;
  const toggleExpanded = () =>
    setPref({ key: listKey, expanded: !expanded });
  const depths = useMemo(() => depthsFor(visible), [visible]);
  const completed = visible.filter((todo) => todo.status === 'completed').length;
  const allCompleted = visible.length > 0 && completed === visible.length;
  if (visible.length === 0) return null;
  // A finished checklist is history now; persisted todos stay hidden even if
  // a new turn is running, so old completed items never reappear above chat.
  if (allCompleted) return null;
  const inProgress = visible.find((todo) => todo.status === 'in_progress');
  const percent = Math.round((completed / visible.length) * 100);

  return (
    <Card
      size="small"
      className="todo-panel"
      styles={{ body: { padding: '8px 12px' } }}
      style={{
        margin: '0 0 10px',
        border: `1px solid ${token.colorBorderSecondary}`,
        borderRadius: token.borderRadiusLG,
        background: token.colorFillQuaternary,
        flex: 'none',
      }}
    >
      <Flex vertical gap={expanded ? 8 : 0}>
        <Flex align="center" gap={8} style={{ minWidth: 0 }}>
          <Button
            type="text"
            size="small"
            aria-label={expanded ? '收起任务清单' : '展开任务清单'}
            icon={expanded ? <DownOutlined /> : <RightOutlined />}
            onClick={toggleExpanded}
          />
          <Typography.Text strong style={{ fontSize: 13 }}>
            任务清单
          </Typography.Text>
          <Tag
            color={completed === visible.length ? 'success' : 'blue'}
            style={{ margin: 0 }}
          >
            {completed}/{visible.length}
          </Tag>
          {running && (
            <Tag icon={<SyncOutlined spin />} color="processing" style={{ margin: 0 }}>
              执行中
            </Tag>
          )}
          {inProgress && (
            <Typography.Text
              type="secondary"
              ellipsis
              title={inProgress.content}
              className="ui-text-meta"
              style={{ flex: 1, minWidth: 0 }}
            >
              {inProgress.content}
            </Typography.Text>
          )}
          {!inProgress && (
            <Progress
              percent={percent}
              size="small"
              showInfo={false}
              style={{ flex: 1, minWidth: 80 }}
            />
          )}
        </Flex>
        {expanded && (
          <Flex vertical gap={4} className="todo-panel-list">
            {visible.map((todo) => {
              const depth = depths.get(todo.id) ?? 0;
              const completedItem = todo.status === 'completed';
              const active = todo.status === 'in_progress';
              return (
                <Flex
                  key={todo.id}
                  align="center"
                  gap={6}
                  style={{ paddingLeft: depth * 16, minWidth: 0 }}
                >
                  <Tooltip title={STATUS_LABELS[todo.status] ?? todo.status}>
                    {completedItem ? (
                      <CheckCircleFilled style={{ color: token.colorSuccess, fontSize: 13 }} />
                    ) : active ? (
                      <SyncOutlined spin style={{ color: token.colorPrimary, fontSize: 13 }} />
                    ) : (
                      <MinusCircleOutlined
                        style={{ color: token.colorTextTertiary, fontSize: 13 }}
                      />
                    )}
                  </Tooltip>
                  <Typography.Text
                    ellipsis
                    title={todo.content}
                    strong={active}
                    type={completedItem ? 'secondary' : undefined}
                    delete={completedItem}
                    style={{ fontSize: 12.5, flex: 1, minWidth: 0 }}
                  >
                    {todo.content}
                  </Typography.Text>
                  {active && (
                    <Tag color="processing" style={{ margin: 0, flex: 'none' }}>
                      进行中
                    </Tag>
                  )}
                </Flex>
              );
            })}
          </Flex>
        )}
      </Flex>
    </Card>
  );
}
