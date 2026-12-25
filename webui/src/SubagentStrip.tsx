import { useMemo } from 'react';
import { Badge, Button, Card, Flex, Tag, Typography, theme } from 'antd';
import {
  ApartmentOutlined,
  CloseOutlined,
  DownOutlined,
  LoadingOutlined,
  UpOutlined,
} from '@ant-design/icons';
import { useDockStripState } from './hooks/useDockStripState';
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
  conversationId?: string | null;
  subagents: SubagentInfo[];
  onOpenAll: () => void;
  onSelect: (subagent: SubagentInfo) => void;
}

const MAX_STRIP_ROWS = 3;

export function SubagentStrip({
  conversationId = null,
  subagents,
  onOpenAll,
  onSelect,
}: SubagentStripProps) {
  const { token } = theme.useToken();
  const active = useMemo(
    () => subagents.filter((item) => isSubagentActive(item.status)),
    [subagents],
  );
  const activeIds = useMemo(() => active.map((item) => item.subagentId), [active]);
  const strip = useDockStripState('subagent', conversationId, activeIds);
  if (active.length === 0 || strip.dismissed) return null;
  const expanded = !strip.collapsed;
  const shown = expanded ? active.slice(0, MAX_STRIP_ROWS) : [];

  return (
    <Card
      size="small"
      className="subagent-strip"
      styles={{ body: { padding: '6px 8px' } }}
    >
      <Flex vertical gap={expanded ? 6 : 0}>
        <Flex align="center" gap={8} className="dock-strip-summary" style={{ minWidth: 0 }}>
          <Flex align="center" gap={6} className="dock-strip-title" style={{ minWidth: 0, flex: 1 }}>
            <Badge
              count={active.length}
              size="small"
              color={token.colorPrimary}
              offset={[2, -2]}
            >
              <ApartmentOutlined style={{ color: token.colorPrimary }} />
            </Badge>
            <Typography.Text
              strong
              ellipsis
              style={{ flex: 1, fontSize: 12.5, minWidth: 0 }}
            >
              子代理运行中
            </Typography.Text>
          </Flex>
          <Button
            type="text"
            size="small"
            icon={expanded ? <UpOutlined /> : <DownOutlined />}
            aria-label={expanded ? '收起子代理列表' : '展开子代理列表'}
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
            查看全部 ({subagents.length})
          </Button>
          <Button
            type="text"
            size="small"
            icon={<CloseOutlined />}
            aria-label="关闭子代理悬浮条"
            title="关闭悬浮条（任务继续运行）"
            onClick={strip.dismiss}
          />
        </Flex>
        {expanded && (
          <Flex vertical gap={2} className="dock-strip-rows">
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
        )}
      </Flex>
    </Card>
  );
}
