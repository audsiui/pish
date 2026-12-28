import { useRef, useState, type ReactNode } from 'react';
import {
  Alert,
  App as AntdApp,
  AutoComplete,
  Button,
  Card,
  Collapse,
  Drawer,
  Flex,
  Progress,
  Select,
  Tag,
  Tooltip,
  Typography,
} from 'antd';
import {
  ApartmentOutlined,
  CompressOutlined,
  DeleteOutlined,
  InfoCircleOutlined,
  ReloadOutlined,
  SettingOutlined,
} from '@ant-design/icons';
import { ErrorBoundary } from './ErrorBoundary';
import { UiEmptyState } from './UiPrimitives';
import { ContextUsageCard } from './ContextUsageCard';
import { REASONING_FALLBACK_LABELS, REASONING_OPTIONS } from './constants';
import { settingsOptionLabel } from './messages';
import {
  cacheHitRate,
  formatCacheHitRate,
  formatCost,
  formatTokens,
} from './format';
import type { ConversationDetail, ReasoningLevel } from './types';

interface SettingsDrawerProps {
  open: boolean;
  onClose: () => void;
  detail: ConversationDetail | null;
  models: string[];
  modelsLoading: boolean;
  modelsError: string | null;
  onRefreshModels: (refresh?: boolean) => Promise<void>;
  onModelChange: (model: string) => Promise<boolean | void>;
  onReasoningChange: (level: ReasoningLevel) => Promise<boolean | void>;
  onCompact: () => Promise<void>;
  onDelete: () => void;
  onOpenGlobalSettings?: (section?: 'config' | 'models') => void;
}

function UsageCard({
  label,
  value,
  sub,
  children,
}: {
  label: string;
  value: string;
  sub?: string;
  children?: ReactNode;
}) {
  return (
    <div className="session-metric-box">
      <Typography.Text type="secondary" className="ui-text-meta">
        {label}
      </Typography.Text>
      <Typography.Text strong className="session-metric-value" style={{ fontSize: 16, lineHeight: 1.35 }}>
        {value}
      </Typography.Text>
      {sub ? (
        <Typography.Text type="secondary" className="ui-text-meta">
          {sub}
        </Typography.Text>
      ) : null}
      {children}
    </div>
  );
}

export function SettingsDrawer({
  open,
  onClose,
  detail,
  models,
  modelsLoading,
  modelsError,
  onRefreshModels,
  onModelChange,
  onReasoningChange,
  onCompact,
  onDelete,
  onOpenGlobalSettings,
}: SettingsDrawerProps) {
  const { message, modal } = AntdApp.useApp();
  const [compacting, setCompacting] = useState(false);
  const [modelPending, setModelPending] = useState(false);
  const [reasoningPending, setReasoningPending] = useState(false);
  const modelRequestRef = useRef(0);
  const reasoningRequestRef = useRef(0);
  const [modelEdit, setModelEdit] = useState<{ source: string; value: string } | null>(null);
  const [modelListOpen, setModelListOpen] = useState(false);
  const modelSource = detail ? `${detail.meta.id}:${detail.meta.model}` : '';
  const modelDraft =
    detail && modelEdit?.source === modelSource ? modelEdit.value : (detail?.meta.model ?? '');
  const setModelDraft = (value: string) => {
    if (detail) setModelEdit({ source: modelSource, value });
  };

  const handleCompact = async () => {
    if (compacting) return;
    setCompacting(true);
    try {
      await onCompact();
    } finally {
      setCompacting(false);
    }
  };

  const submitModel = async (raw: string) => {
    if (!detail || modelPending) return;
    const model = raw.trim();
    if (!model || model === detail.meta.model) return;
    const requestId = ++modelRequestRef.current;
    setModelPending(true);
    try {
      const ok = await onModelChange(model);
      if (requestId === modelRequestRef.current && ok !== false) {
        message.success('模型已切换');
      }
    } catch {
      // The parent reports request failures via message.error.
    } finally {
      if (requestId === modelRequestRef.current) setModelPending(false);
    }
  };

  const commitModel = () => {
    void submitModel(modelDraft);
  };

  const modelDraftDirty =
    detail !== null &&
    modelDraft.trim().length > 0 &&
    modelDraft.trim() !== detail.meta.model;

  const requestCloseDrawer = () => {
    if (!modelDraftDirty) {
      onClose();
      return;
    }
    modal.confirm({
      title: '关闭会话设置？',
      content: `模型「${modelDraft.trim()}」尚未应用，关闭后这次修改将丢失。`,
      okText: '放弃并关闭',
      cancelText: '继续编辑',
      okButtonProps: { danger: true },
      centered: true,
      onOk: onClose,
    });
  };

  const submitReasoning = async (value: ReasoningLevel) => {
    if (!detail || reasoningPending) return;
    if (value === detail.settings.reasoning) return;
    const requestId = ++reasoningRequestRef.current;
    setReasoningPending(true);
    try {
      const ok = await onReasoningChange(value);
      if (requestId === reasoningRequestRef.current && ok !== false) {
        message.success('思考等级已更新');
      }
    } catch {
      // The parent reports request failures via message.error.
    } finally {
      if (requestId === reasoningRequestRef.current) setReasoningPending(false);
    }
  };

  const modelOptions = Array.from(
    new Set([...(detail ? [detail.meta.model] : []), ...models].filter(Boolean)),
  ).map((model) => ({ value: model, label: model }));

  const subagentUsage = detail?.subagentUsage;
  const combinedUsage = detail
    ? {
        promptTokens: detail.usage.promptTokens + (subagentUsage?.promptTokens ?? 0),
        completionTokens:
          detail.usage.completionTokens + (subagentUsage?.completionTokens ?? 0),
        totalTokens: detail.usage.totalTokens + (subagentUsage?.totalTokens ?? 0),
        cachedTokens: (detail.usage.cachedTokens ?? 0) + (subagentUsage?.cachedTokens ?? 0),
        costUsd: detail.usage.costUsd + (subagentUsage?.costUsd ?? 0),
      }
    : null;
  const cachedTokens = combinedUsage?.cachedTokens ?? 0;
  const cacheRate = combinedUsage
    ? cacheHitRate(cachedTokens, combinedUsage.promptTokens)
    : 0;
  const cacheRateLabel = combinedUsage
    ? formatCacheHitRate(cachedTokens, combinedUsage.promptTokens)
    : '0%';
  const hasSubagentUsage =
    (subagentUsage?.totalTokens ?? 0) > 0 || (subagentUsage?.promptTokens ?? 0) > 0;
  const subagentCached = subagentUsage?.cachedTokens ?? 0;
  const subagentRateLabel = subagentUsage
    ? formatCacheHitRate(subagentCached, subagentUsage.promptTokens)
    : '0%';
  const reasoningValue = detail
    ? REASONING_OPTIONS.some((option) => option.value === detail.settings.reasoning)
      ? detail.settings.reasoning
      : undefined
    : undefined;
  const reasoningPlaceholder =
    detail && !reasoningValue
      ? `当前：${REASONING_FALLBACK_LABELS[detail.settings.reasoning] ?? settingsOptionLabel(detail.settings.reasoning)}`
      : '选择思考强度';

  return (
    <Drawer
      open={open}
      onClose={requestCloseDrawer}
      destroyOnHidden
      placement="right"
      size="min(94vw, 600px)"
      closable={{ placement: 'end' }}
      rootClassName="settings-drawer"
      aria-label="会话设置"
      title={
        <Flex align="center" gap={8}>
          <SettingOutlined />
          <span>会话设置</span>
        </Flex>
      }
      styles={{ body: { padding: '14px 20px 28px' } }}
    >
      <ErrorBoundary
        compact
        title="面板内容渲染异常"
        description="可重试或关闭抽屉后继续其他操作。"
        resetKey={open}
        onClose={requestCloseDrawer}
      >
        {!detail ? (
          <Flex align="center" justify="center" style={{ minHeight: 240 }}>
            <UiEmptyState
              compact
              icon={<SettingOutlined />}
              title="还没有选择会话"
              description="在左侧会话列表中选择一个会话后，即可调整模型、思考等级与上下文。"
            />
          </Flex>
        ) : (
          <Flex vertical gap={14} className="settings-content">
            <Card
              size="small"
              className="settings-section"
              title={<Typography.Text strong>模型与推理</Typography.Text>}
              styles={{ body: { padding: 16 } }}
            >
              <Flex vertical gap={14}>
                <Flex vertical gap={8}>
                  <Flex align="center" gap={6}>
                    <Typography.Text strong>模型</Typography.Text>
                    <Tooltip
                      title="支持搜索或直接输入任意模型名；只影响当前会话，不修改全局默认值。"
                      trigger={['hover', 'focus', 'click']}
                    >
                      <button type="button" className="field-help-btn" aria-label="模型说明">
                        <InfoCircleOutlined />
                      </button>
                    </Tooltip>
                  </Flex>
                  <Flex align="center" gap={8} wrap={false}>
                    <AutoComplete
                      className="settings-model-input"
                      size="large"
                      aria-label="模型"
                      value={modelDraft}
                      options={modelOptions}
                      placeholder="选择或输入模型名"
                      disabled={modelPending}
                      style={{ flex: 1, minWidth: 0 }}
                      classNames={{ popup: { root: 'settings-model-popup' } }}
                      onOpenChange={setModelListOpen}
                      onChange={(value) => setModelDraft(String(value))}
                      onSelect={(value) => {
                        setModelDraft(String(value));
                        void submitModel(String(value));
                      }}
                      onKeyDown={(event) => {
                        if (event.key !== 'Enter' || event.nativeEvent.isComposing) return;
                        // Let an open suggestion list handle Enter through onSelect.
                        if (
                          modelListOpen &&
                          document.querySelector(
                            '.settings-model-popup .ant-select-item-option-active',
                          )
                        ) {
                          return;
                        }
                        event.preventDefault();
                        commitModel();
                      }}
                    />
                    <Button
                      type="primary"
                      style={{ flex: 'none' }}
                      loading={modelPending}
                      disabled={
                        !modelDraft.trim() ||
                        modelDraft.trim() === detail.meta.model ||
                        modelPending
                      }
                      onClick={commitModel}
                    >
                      应用
                    </Button>
                    <Tooltip title="从提供商 /models 刷新模型列表">
                      <Button
                        type="text"
                        shape="circle"
                        style={{ flex: 'none' }}
                        icon={<ReloadOutlined />}
                        loading={modelsLoading}
                        aria-label="刷新模型列表"
                        onClick={() => void onRefreshModels(true)}
                      />
                    </Tooltip>
                  </Flex>
                  <Typography.Text type="secondary" className="session-model-caption">
                    当前生效 <code title={detail.meta.model}>{detail.meta.model}</code>
                  </Typography.Text>
                  {modelsError && (
                    <Alert
                      type="warning"
                      showIcon
                      title="模型列表获取失败"
                      description={`已保留当前配置模型：${modelsError}`}
                    />
                  )}
                </Flex>
                <Flex vertical gap={8}>
                  <Flex align="center" gap={6}>
                    <Typography.Text strong>思考等级</Typography.Text>
                    <Tooltip
                      title="仅对支持 reasoning_effort 的模型生效；此处调整当前会话的思考强度。"
                      trigger={['hover', 'focus', 'click']}
                    >
                      <button
                        type="button"
                        className="field-help-btn"
                        aria-label="思考等级说明"
                      >
                        <InfoCircleOutlined />
                      </button>
                    </Tooltip>
                  </Flex>
                  <Select
                    aria-label="思考等级"
                    size="large"
                    value={reasoningValue}
                    options={REASONING_OPTIONS.map((option) => ({
                      value: option.value,
                      label: `${option.label}（${option.value}）`,
                    }))}
                    placeholder={reasoningPlaceholder}
                    loading={reasoningPending}
                    disabled={reasoningPending}
                    style={{ width: '100%' }}
                    onChange={(value) => void submitReasoning(value as ReasoningLevel)}
                  />
                </Flex>
                {onOpenGlobalSettings && (
                  <Button
                    type="link"
                    size="small"
                    className="session-settings-jump"
                    onClick={() => onOpenGlobalSettings('models')}
                  >
                    修改全局默认模型与价格 →
                  </Button>
                )}
              </Flex>
            </Card>

            <ContextUsageCard usage={detail.contextUsage} />
            {onOpenGlobalSettings && (
              <Button
                type="link"
                size="small"
                className="session-settings-jump session-context-jump"
                onClick={() => onOpenGlobalSettings('config')}
              >
                调整全局压缩与上下文阈值 →
              </Button>
            )}

            <Card
              size="small"
              className="settings-section session-usage-card"
              title={
                <Flex align="center" gap={8}>
                  <Typography.Text strong>会话用量</Typography.Text>
                  {hasSubagentUsage && (
                    <Tag variant="filled" style={{ margin: 0 }}>
                      含子代理
                    </Tag>
                  )}
                </Flex>
              }
              styles={{ body: { padding: 16 } }}
            >
              <Flex vertical gap={12}>
                <div className="session-metric-grid">
                  <UsageCard
                    label="输入 tokens"
                    value={formatTokens(combinedUsage?.promptTokens ?? 0)}
                  />
                  <UsageCard
                    label="输出 tokens"
                    value={formatTokens(combinedUsage?.completionTokens ?? 0)}
                  />
                  <UsageCard
                    label="合计 tokens"
                    value={formatTokens(combinedUsage?.totalTokens ?? 0)}
                  />
                  <UsageCard
                    label="缓存 tokens"
                    value={formatTokens(cachedTokens)}
                  />
                  <UsageCard label="缓存命中率" value={cacheRateLabel}>
                    <Progress
                      percent={Number(cacheRate.toFixed(1))}
                      showInfo={false}
                      size="small"
                      style={{ margin: 0 }}
                    />
                  </UsageCard>
                  <UsageCard
                    label="估算费用"
                    value={formatCost(combinedUsage?.costUsd ?? 0)}
                  />
                </div>
                {hasSubagentUsage && subagentUsage && (
                  <Collapse
                    size="small"
                    className="session-subagent-collapse"
                    items={[
                      {
                        key: 'subagent-usage',
                        label: (
                          <Flex align="center" gap={6} wrap>
                            <ApartmentOutlined aria-hidden="true" />
                            <span>子代理用量</span>
                            <Typography.Text type="secondary" className="ui-text-meta">
                              {formatTokens(subagentUsage.totalTokens)} tokens ·{' '}
                              {formatCost(subagentUsage.costUsd)}
                            </Typography.Text>
                          </Flex>
                        ),
                        children: (
                          <div className="session-metric-grid">
                            <UsageCard
                              label="输入 tokens"
                              value={formatTokens(subagentUsage.promptTokens)}
                            />
                            <UsageCard
                              label="输出 tokens"
                              value={formatTokens(subagentUsage.completionTokens)}
                            />
                            <UsageCard
                              label="合计 tokens"
                              value={formatTokens(subagentUsage.totalTokens)}
                            />
                            <UsageCard
                              label="缓存 tokens"
                              value={formatTokens(subagentCached)}
                              sub={`命中率 ${subagentRateLabel}`}
                            />
                            <UsageCard
                              label="估算费用"
                              value={formatCost(subagentUsage.costUsd)}
                            />
                          </div>
                        ),
                      },
                    ]}
                  />
                )}
              </Flex>
            </Card>

            <Card
              size="small"
              className="settings-section"
              title={<Typography.Text strong>会话操作</Typography.Text>}
              styles={{ body: { padding: 16 } }}
            >
              <Flex vertical gap={10}>
                <Button
                  block
                  icon={<CompressOutlined />}
                  loading={compacting}
                  onClick={() => void handleCompact()}
                >
                  压缩上下文
                </Button>
                <div className="session-danger-separator">
                  <Flex vertical gap={10}>
                    <Button
                      block
                      danger
                      icon={<DeleteOutlined />}
                      onClick={onDelete}
                    >
                      删除会话
                    </Button>
                    <Flex align="center" gap={8} style={{ minWidth: 0 }}>
                      <Typography.Text type="secondary" className="ui-text-meta" style={{ flex: 'none' }}>
                        会话 ID
                      </Typography.Text>
                      <Typography.Text
                        code
                        copyable={{ text: detail.meta.id }}
                        className="ui-text-meta"
                        style={{ overflowWrap: 'anywhere', minWidth: 0 }}
                      >
                        {detail.meta.id}
                      </Typography.Text>
                    </Flex>
                  </Flex>
                </div>
              </Flex>
            </Card>

          </Flex>
        )}
      </ErrorBoundary>
    </Drawer>
  );
}
