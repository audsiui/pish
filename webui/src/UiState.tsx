import type { CSSProperties, ReactNode } from 'react';
import { Avatar, Empty, Flex, Spin, Typography, theme } from 'antd';
import { motion } from 'motion/react';
import { BrandMark } from './BrandMark';
import { SKELETON_REVEAL_TRANSITION } from './motionUi';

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

export function UiSkeleton({
  width,
  height = 14,
  radius,
  className = '',
  style,
}: {
  width?: CSSProperties['width'];
  height?: CSSProperties['height'];
  radius?: CSSProperties['borderRadius'];
  className?: string;
  style?: CSSProperties;
}) {
  return (
    <span
      aria-hidden="true"
      className={`ui-skeleton ${className}`}
      style={{ width, height, borderRadius: radius, ...style }}
    >
      <motion.span
        className="ui-skeleton-shimmer"
        initial={{ x: '-100%' }}
        animate={{ x: '100%' }}
        transition={{ duration: 1.5, ease: 'easeInOut', repeat: Infinity }}
      />
    </span>
  );
}

/** Layout-matched placeholder while a conversation switches. */
export function UiChatSkeleton() {
  return (
    <motion.div
      className="ui-chat-skeleton"
      role="status"
      aria-live="polite"
      aria-label="正在加载会话"
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      transition={SKELETON_REVEAL_TRANSITION}
    >
      <div className="ui-chat-skel-row is-ai">
        <span className="ui-skeleton ui-chat-skel-avatar" />
        <div className="ui-chat-skel-bubble">
          <UiSkeleton width="34%" height={12} />
          <UiSkeleton width="94%" />
          <UiSkeleton width="86%" />
          <UiSkeleton width="58%" />
        </div>
      </div>
      <div className="ui-chat-skel-row is-user">
        <div className="ui-chat-skel-bubble is-user">
          <UiSkeleton width="100%" height={14} />
        </div>
      </div>
      <div className="ui-chat-skel-row is-ai">
        <span className="ui-skeleton ui-chat-skel-avatar" />
        <div className="ui-chat-skel-bubble">
          <UiSkeleton width="42%" height={12} />
          <UiSkeleton width="90%" />
          <UiSkeleton width="72%" />
        </div>
      </div>
    </motion.div>
  );
}

/** Stacked card placeholders matched to settings / empty-list layouts. */
export function UiCardsSkeleton({
  cards = 2,
  rows = 4,
  reveal = true,
  className = '',
}: {
  cards?: number;
  rows?: number;
  reveal?: boolean;
  className?: string;
}) {
  return (
    <motion.div
      className={`ui-cards-skeleton ${className}`}
      aria-hidden="true"
      initial={reveal ? { opacity: 0 } : false}
      animate={{ opacity: 1 }}
      transition={reveal ? SKELETON_REVEAL_TRANSITION : { duration: 0 }}
    >
      {Array.from({ length: cards }, (_, card) => (
        <div key={card} className="ui-skel-card">
          <UiSkeleton width={card === 0 ? '26%' : '18%'} height={15} />
          {Array.from({ length: rows }, (_, row) => (
            <div key={row} className="ui-skel-field">
              <UiSkeleton width="22%" height={11} />
              <UiSkeleton width={row % 3 === 2 ? '54%' : '64%'} height={11} />
            </div>
          ))}
        </div>
      ))}
    </motion.div>
  );
}

export function UiSettingsSkeleton() {
  return (
    <motion.div
      className="ui-settings-skeleton"
      aria-hidden="true"
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      transition={SKELETON_REVEAL_TRANSITION}
    >
      <div className="ui-skel-toolbar">
        <UiSkeleton width={280} height={32} radius={10} />
        <UiSkeleton width={168} height={30} radius={999} />
      </div>
      <UiCardsSkeleton cards={2} rows={5} reveal={false} />
    </motion.div>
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
