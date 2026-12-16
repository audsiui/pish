import type { ReactNode } from 'react';
import { Avatar, Empty, Flex, Spin, Typography, theme } from 'antd';
import { BrandMark } from './BrandMark';

type EmptyTone = 'neutral' | 'accent' | 'warning' | 'danger';

interface UiEmptyStateProps {
  icon: ReactNode;
  title: ReactNode;
  description?: ReactNode;
  extra?: ReactNode;
  actions?: ReactNode;
  compact?: boolean;
  tone?: EmptyTone;
  className?: string;
}

export function UiEmptyState({
  icon,
  title,
  description,
  extra,
  actions,
  compact = false,
  tone = 'accent',
  className,
}: UiEmptyStateProps) {
  const { token } = theme.useToken();
  const colorMap: Record<EmptyTone, string> = {
    neutral: token.colorTextSecondary,
    accent: token.colorPrimary,
    warning: token.colorWarning,
    danger: token.colorError,
  };
  const bgMap: Record<EmptyTone, string> = {
    neutral: token.colorFillTertiary,
    accent: token.colorPrimaryBg,
    warning: token.colorWarningBg,
    danger: token.colorErrorBg,
  };

  return (
    <Empty
      className={`ui-empty tone-${tone} ${compact ? 'is-compact' : ''} ${className ?? ''}`}
      image={
        <Avatar
          shape="square"
          size={compact ? 44 : 56}
          icon={icon}
          style={{
            background: bgMap[tone],
            color: colorMap[tone],
            borderRadius: token.borderRadiusLG,
            fontSize: compact ? 18 : 22,
          }}
        />
      }
      description={
        <Flex
          vertical
          align="center"
          gap={4}
          style={{ width: '100%', maxWidth: 420, margin: '0 auto' }}
        >
          <Typography.Text strong style={{ fontSize: compact ? 13.5 : 15 }}>
            {title}
          </Typography.Text>
          {description ? (
            <Typography.Text
              type="secondary"
              style={{ fontSize: compact ? 12 : 13, lineHeight: 1.6 }}
            >
              {description}
            </Typography.Text>
          ) : null}
        </Flex>
      }
    >
      {extra ? (
        <div style={{ width: '100%', maxWidth: 360, margin: '0 auto' }}>{extra}</div>
      ) : null}
      {actions ? (
        <Flex wrap="wrap" justify="center" gap={8}>
          {actions}
        </Flex>
      ) : null}
    </Empty>
  );
}

export function UiLoadingState({
  title,
  description,
  compact = false,
}: {
  title: string;
  description?: string;
  compact?: boolean;
}) {
  const { token } = theme.useToken();
  return (
    <Flex
      align="center"
      justify="center"
      gap={12}
      className={`ui-loading ${compact ? 'is-compact' : ''}`}
      role="status"
      aria-live="polite"
    >
      <Avatar
        shape="square"
        size={compact ? 36 : 44}
        icon={<BrandMark size={compact ? 22 : 28} />}
        style={{ background: token.colorPrimaryBg, borderRadius: token.borderRadiusLG }}
      />
      <Flex vertical gap={2}>
        <Flex align="center" gap={8}>
          <Typography.Text strong>{title}</Typography.Text>
          <Spin size="small" />
        </Flex>
        {description ? (
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            {description}
          </Typography.Text>
        ) : null}
      </Flex>
    </Flex>
  );
}
