import { useMemo } from 'react';
import { Badge, Button, Card, Flex, Tag, Typography, theme } from 'antd';
import {
  CloseOutlined,
  CodeOutlined,
  DownOutlined,
  LoadingOutlined,
  UpOutlined,
} from '@ant-design/icons';
import { useDockStripState } from './hooks/useDockStripState';
import { useNow } from './hooks/useNow';
import {
  formatProcessRunningTime,
  isProcessRunning,
  processStatusColor,
  processStatusLabel,
} from './processFormat';
import type { BackgroundProcessInfo } from './types';

interface ProcessStripProps {
  conversationId?: string | null;
  processes: BackgroundProcessInfo[];
  onOpenAll: () => void;
  onSelect: (process: BackgroundProcessInfo) => void;
}

const MAX_STRIP_ROWS = 3;

export function ProcessStrip({
  conversationId = null,
  processes,
  onOpenAll,
  onSelect,
}: ProcessStripProps) {
  const { token } = theme.useToken();
  const running = useMemo(
    () => processes.filter((item) => isProcessRunning(item.status)),
    [processes],
  );
  const runningIds = useMemo(() => running.map((item) => item.id), [running]);
  const strip = useDockStripState('process', conversationId, runningIds);
  const now = useNow(running.length > 0 && !strip.dismissed);
  if (running.length === 0 || strip.dismissed) return null;
  const expanded = !strip.collapsed;
  const shown = expanded ? running.slice(0, MAX_STRIP_ROWS) : [];

  return (
    <Card
      size="small"
      className="process-strip"
      styles={{ body: { padding: '6px 8px' } }}
    >
      <Flex vertical gap={expanded ? 6 : 0}>
        <Flex align="center" gap={8} className="dock-strip-summary" style={{ minWidth: 0 }}>
          <Flex align="center" gap={6} className="dock-strip-title" style={{ minWidth: 0, flex: 1 }}>
            <Badge
              count={running.length}
              size="small"
              color={token.colorPrimary}
              offset={[2, -2]}
            >
              <CodeOutlined style={{ color: token.colorPrimary }} />
            </Badge>
            <Typography.Text
              strong
              ellipsis
              style={{ flex: 1, fontSize: 12, minWidth: 0 }}
            >
              后台终端运行中
            </Typography.Text>
          </Flex>
          <Button
            type="text"
            size="small"
            icon={expanded ? <UpOutlined /> : <DownOutlined />}
            aria-label={expanded ? '收起后台终端列表' : '展开后台终端列表'}
            aria-expanded={expanded}
            onClick={strip.toggleCollapsed}
          />
          <Button
            type="link"
            size="small"
            className="dock-strip-all"
            style={{ paddingInline: 4 }}
            onClick={onOpenAll}
          >
            查看全部 ({processes.length})
          </Button>
          <Button
            type="text"
            size="small"
            icon={<CloseOutlined />}
            aria-label="关闭后台终端悬浮条"
            title="关闭悬浮条（任务继续运行）"
            onClick={strip.dismiss}
          />
        </Flex>
        {expanded && (
          <Flex vertical gap={2} className="dock-strip-rows">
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
                      fontSize: 12,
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
                  <Typography.Text
                    type="secondary"
                    className="ui-text-meta"
                    style={{ flex: 'none', fontVariantNumeric: 'tabular-nums' }}
                  >
                    {formatProcessRunningTime(item.startedAt, now)}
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
        )}
      </Flex>
    </Card>
  );
}
