import { Badge, Button, Card, Flex, Space, Tag, Typography, theme } from 'antd';
import {
  ApartmentOutlined,
  LoadingOutlined,
} from '@ant-design/icons';
import {
  formatSubagentDuration,
  isSubagentActive,
  oneLineText,
  subagentActivity,
  subagentStatusColor,
  subagentStatusLabel,
} from './subagentFormat';
import type { SubagentInfo } from './types';

interface SubagentStripProps {
  subagents: SubagentInfo[];
  onOpenAll: () => void;
  onSelect: (subagent: SubagentInfo) => void;
}

const MAX_STRIP_ROWS = 3;

export function SubagentStrip({ subagents, onOpenAll, onSelect }: SubagentStripProps) {
  const { token } = theme.useToken();
  const active = subagents.filter(
    (item) => isSubagentActive(item.status) || Boolean(item.live),
  );
  if (active.length === 0) return null;
  const shown = active.slice(0, MAX_STRIP_ROWS);

  return (
    <Card size="small" className="subagent-strip" styles={{ body: { padding: '8px 10px' } }}>
      <Flex vertical gap={6}>
        <Flex align="center" justify="space-between" gap={8}>
          <Space size={6}>
            <ApartmentOutlined style={{ color: token.colorPrimary }} />
            <Typography.Text strong style={{ fontSize: 12.5 }}>
              子代理运行中
            </Typography.Text>
            <Badge count={active.length} size="small" color={token.colorPrimary} />
          </Space>
          <Button type="link" size="small" style={{ paddingInline: 4 }} onClick={onOpenAll}>
            查看全部 ({subagents.length})
          </Button>
        </Flex>
        <Flex vertical gap={2}>
          {shown.map((item) => {
            const live = item.live;
            const label = live?.lastTool
              ? `${live.lastTool}${live.lastToolPreview ? ` · ${live.lastToolPreview}` : ''}`
              : live?.lastText.trim()
                ? oneLineText(live.lastText, 120)
                : item.status === 'running'
                  ? '等待模型输出…'
                  : item.status === 'stopping'
                    ? '正在停止…'
                    : subagentActivity(item);
            return (
              <div
                key={item.subagentId}
                className="subagent-strip-row"
                role="button"
                tabIndex={0}
                aria-label={`切换到子代理：${item.goal}`}
                onClick={() => onSelect(item)}
                onKeyDown={(event) => {
                  if (event.key === 'Enter' || event.key === ' ') {
                    event.preventDefault();
                    onSelect(item);
                  }
                }}
              >
                <Flex align="center" gap={8} style={{ minWidth: 0 }}>
                  <LoadingOutlined
                    spin={item.status === 'running'}
                    style={{
                      color:
                        item.status === 'stopping' ? token.colorWarning : token.colorPrimary,
                      flex: 'none',
                    }}
                  />
                  <Typography.Text
                    strong
                    ellipsis={{ tooltip: item.goal }}
                    style={{ flex: 1, minWidth: 0, fontSize: 12.5 }}
                  >
                    {item.goal}
                  </Typography.Text>
                  <Tag
                    color={subagentStatusColor(item.status)}
                    className="ui-text-meta"
                    style={{ margin: 0, flex: 'none' }}
                  >
                    {subagentStatusLabel(item.status)}
                  </Tag>
                  {live && (
                    <Typography.Text
                      type="secondary"
                      className="ui-text-meta"
                  style={{ flex: 'none' }}
                    >
                      {formatSubagentDuration(live.runningSeconds)}
                    </Typography.Text>
                  )}
                </Flex>
                <Flex align="center" gap={6} style={{ minWidth: 0, paddingInlineStart: 22 }}>
                  <Typography.Text
                    type="secondary"
                    ellipsis={{ tooltip: label }}
                    className="ui-text-meta"
                    style={{ flex: 1, minWidth: 0 }}
                  >
                    {label}
                  </Typography.Text>
                  {live && live.maxIterations > 0 && (
                    <Typography.Text
                      type="secondary"
                      className="ui-text-meta"
                  style={{ flex: 'none' }}
                    >
                      第 {live.iteration}/{live.maxIterations} 轮
                    </Typography.Text>
                  )}
                </Flex>
              </div>
            );
          })}
        </Flex>
        {active.length > shown.length && (
          <Button
            type="link"
            size="small"
            style={{ alignSelf: 'flex-start', paddingInline: 4 }}
            onClick={onOpenAll}
          >
            还有 {active.length - shown.length} 个运行中的子代理…
          </Button>
        )}
      </Flex>
    </Card>
  );
}
