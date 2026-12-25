import { memo } from 'react';
import { Tooltip } from 'antd';
import { formatCompactTokens, formatTokens } from './format';
import { contextUsageAriaLabel, contextUsageView } from './contextUsage';
import type { ContextUsageInfo } from './types';

export const ContextUsageMeter = memo(function ContextUsageMeter({
  usage,
  onClick,
}: {
  usage: ContextUsageInfo;
  onClick?: () => void;
}) {
  const view = contextUsageView(usage);
  if (!view) return null;
  const approx = view.approximate ? '~' : '';
  const tooltip = (
    <div className="context-meter-tooltip">
      <div className="context-meter-tooltip-row">
        <span>已用</span>
        <b>
          {approx}
          {formatTokens(view.used)} / {formatTokens(view.limit)} tokens
        </b>
      </div>
      <div className="context-meter-tooltip-row">
        <span>自动压缩阈值</span>
        <b>{formatTokens(view.threshold)} tokens</b>
      </div>
      <div className="context-meter-tooltip-row">
        <span>{view.remainingToThreshold > 0 ? '距阈值还剩' : '状态'}</span>
        <b>
          {view.remainingToThreshold > 0
            ? `${formatTokens(view.remainingToThreshold)} tokens`
            : '下次请求前会自动压缩'}
        </b>
      </div>
      <div className="context-meter-tooltip-note">{view.sourceLabel}</div>
    </div>
  );

  const content = (
    <>
      <span className="context-meter-track" aria-hidden="true">
        <span
          className="context-meter-fill"
          style={{ transform: `scaleX(${Math.min(100, Math.max(0, view.fillPercent)) / 100})` }}
        />
        {view.thresholdPercent > 0 && view.thresholdPercent < 100 && (
          <span
            className="context-meter-threshold"
            style={{ left: `${view.thresholdPercent}%` }}
          />
        )}
      </span>
      <span className="context-meter-label">
        上下文 {approx}
        {view.percent}%
      </span>
      <span className="context-meter-count" aria-hidden="true">
        {formatCompactTokens(view.used)} / {formatCompactTokens(view.limit)}
      </span>
    </>
  );

  const ariaLabel = `${contextUsageAriaLabel(view)}，点击查看详情`;

  return (
    <Tooltip title={tooltip} mouseEnterDelay={0.2}>
      {onClick ? (
        <button
          type="button"
          className={`context-meter context-meter-${view.level}`}
          aria-label={ariaLabel}
          onClick={onClick}
        >
          {content}
        </button>
      ) : (
        <span
          className={`context-meter context-meter-${view.level}`}
          role="img"
          aria-label={ariaLabel}
        >
          {content}
        </span>
      )}
    </Tooltip>
  );
});
