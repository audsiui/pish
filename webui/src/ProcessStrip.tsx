import { Badge, Button, Card, Flex, Space, Tag, Typography, theme } from 'antd';
import { CodeOutlined, LoadingOutlined } from '@ant-design/icons';
import {
  formatProcessRunningTime,
  isProcessRunning,
  processStatusColor,
  processStatusLabel,
} from './processFormat';
import type { BackgroundProcessInfo } from './types';

interface ProcessStripProps {
  processes: BackgroundProcessInfo[];
  onOpenAll: () => void;
  onSelect: (process: BackgroundProcessInfo) => void;
}

const MAX_STRIP_ROWS = 3;

export function ProcessStrip({ processes, onOpenAll, onSelect }: ProcessStripProps) {
  const { token } = theme.useToken();
  const running = processes.filter((item) => isProcessRunning(item.status));
  if (running.length === 0) return null;
  const shown = running.slice(0, MAX_STRIP_ROWS);

  return (
    <Card size="small" className="process-strip" styles={{ body: { padding: '8px 10px' } }}>
      <Flex vertical gap={6}>
        <Flex align="center" justify="space-between" gap={8}>
          <Space size={6}>
            <CodeOutlined style={{ color: token.colorPrimary }} />
            <Typography.Text strong style={{ fontSize: 12.5 }}>
              后台终端运行中
            </Typography.Text>
            <Badge count={running.length} size="small" color={token.colorPrimary} />
          </Space>
          <Button type="link" size="small" style={{ paddingInline: 4 }} onClick={onOpenAll}>
            查看全部 ({processes.length})
          </Button>
        </Flex>
        <Flex vertical gap={2}>
          {shown.map((item) => (
            <div
              key={item.id}
              className="process-strip-row"
              role="button"
              tabIndex={0}
              aria-label={`打开后台终端：${item.command}`}
              onClick={() => onSelect(item)}
              onKeyDown={(event) => {
                if (event.key === 'Enter' || event.key === ' ') {
                  event.preventDefault();
                  onSelect(item);
                }
              }}
            >
              <Flex align="center" gap={8} style={{ minWidth: 0 }}>
                <LoadingOutlined spin style={{ color: token.colorPrimary, flex: 'none' }} />
                <Typography.Text
                  strong
                  ellipsis={{ tooltip: item.command }}
                  style={{
                    flex: 1,
                    minWidth: 0,
                    fontSize: 12.5,
                    fontFamily: 'var(--font-mono)',
                  }}
                >
                  {item.command}
                </Typography.Text>
                <Tag
                  color={processStatusColor(item.status, item.exitCode)}
                  className="ui-text-meta"
                  style={{ margin: 0, flex: 'none' }}
                >
                  {processStatusLabel(item.status)}
                </Tag>
                <Typography.Text type="secondary" className="ui-text-meta" style={{ flex: 'none' }}>
                  {formatProcessRunningTime(item.startedAt)}
                </Typography.Text>
              </Flex>
              <Flex align="center" gap={6} style={{ minWidth: 0, paddingInlineStart: 22 }}>
                <Typography.Text
                  type="secondary"
                  ellipsis
                  className="ui-text-meta"
                  style={{ flex: 1, minWidth: 0 }}
                >
                  {item.id}
                  {item.pid != null ? ` · PID ${item.pid}` : ''}
                </Typography.Text>
              </Flex>
            </div>
          ))}
        </Flex>
        {running.length > shown.length && (
          <Button
            type="link"
            size="small"
            style={{ alignSelf: 'flex-start', paddingInline: 4 }}
            onClick={onOpenAll}
          >
            还有 {running.length - shown.length} 个运行中的后台终端…
          </Button>
        )}
      </Flex>
    </Card>
  );
}
