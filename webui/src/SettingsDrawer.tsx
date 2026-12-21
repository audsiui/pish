import { useState, type ReactNode } from 'react';
import {
  Alert,
  AutoComplete,
  Button,
  Card,
  Drawer,
  Flex,
  Input,
  List,
  Progress,
  Select,
  Space,
  Tag,
  Tooltip,
  Typography,
  theme,
} from 'antd';
import { motion } from 'motion/react';
import {
  ApartmentOutlined,
  ArrowRightOutlined,
  CompressOutlined,
  DeleteOutlined,
  ExperimentOutlined,
  InfoCircleOutlined,
  ReloadOutlined,
  SearchOutlined,
  SettingOutlined,
} from '@ant-design/icons';
import { UiEmptyState } from './UiState';
import { ContextUsageCard } from './ContextUsageCard';
import { REASONING_FALLBACK_LABELS, REASONING_OPTIONS } from './constants';
import {
  cacheHitRate,
  formatCacheHitRate,
  formatCost,
  formatTokens,
} from './format';
import type { ConversationDetail, ReasoningLevel, SkillInfo } from './types';

interface SettingsDrawerProps {
  open: boolean;
  onClose: () => void;
  detail: ConversationDetail | null;
  skills: SkillInfo[];
  models: string[];
  modelsLoading: boolean;
  modelsError: string | null;
  onRefreshModels: (refresh?: boolean) => Promise<void>;
  onModelChange: (model: string) => Promise<void>;
  onReasoningChange: (level: ReasoningLevel) => Promise<void>;
  onCompact: () => Promise<void>;
  onOpenSkills: () => void;
  onDelete: () => void;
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
    <Card
      size="small"
      style={{ flex: '1 1 30%', minWidth: 128 }}
      styles={{ body: { padding: '10px 12px' } }}
    >
      <Flex vertical gap={4}>
        <Typography.Text type="secondary" style={{ fontSize: 12 }}>
          {label}
        </Typography.Text>
        <Typography.Text strong style={{ fontSize: 18, lineHeight: 1.3 }}>
          {value}
        </Typography.Text>
        {sub ? (
          <Typography.Text type="secondary" style={{ fontSize: 12 }}>
            {sub}
          </Typography.Text>
        ) : null}
        {children}
      </Flex>
    </Card>
  );
}

export function SettingsDrawer({
  open,
  onClose,
  detail,
  skills,
  models,
  modelsLoading,
  modelsError,
  onRefreshModels,
  onModelChange,
  onReasoningChange,
  onCompact,
  onOpenSkills,
  onDelete,
}: SettingsDrawerProps) {
  const { token } = theme.useToken();
  const [compacting, setCompacting] = useState(false);
  const [modelEdit, setModelEdit] = useState<{ source: string; value: string } | null>(null);
  const [skillQuery, setSkillQuery] = useState('');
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

  const commitModel = () => {
    if (!detail) return;
    const model = modelDraft.trim();
    if (model && model !== detail.meta.model) {
      void onModelChange(model);
    }
  };

  const modelOptions = Array.from(
    new Set([...(detail ? [detail.meta.model] : []), ...models].filter(Boolean)),
  ).map((model) => ({ value: model, label: model }));

  const normalizedSkillQuery = skillQuery.trim().toLowerCase();
  const visibleSkills = normalizedSkillQuery
    ? skills.filter(
        (skill) =>
          skill.name.toLowerCase().includes(normalizedSkillQuery) ||
          skill.description.toLowerCase().includes(normalizedSkillQuery),
      )
    : skills;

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
  const subagentRate = subagentUsage
    ? cacheHitRate(subagentCached, subagentUsage.promptTokens)
    : 0;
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
      ? `当前：${REASONING_FALLBACK_LABELS[detail.settings.reasoning] ?? detail.settings.reasoning}`
      : '选择思考强度';

  return (
    <Drawer
      open={open}
      onClose={onClose}
      destroyOnHidden
      placement="right"
      size="min(94vw, 600px)"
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
                    <motion.button
                      type="button"
                      className="field-help-btn"
                      aria-label="模型说明"
                      whileTap={{ scale: 0.92 }}
                      transition={{ duration: 0.12, ease: [0.22, 1, 0.36, 1] }}
                    >
                      <InfoCircleOutlined />
                    </motion.button>
                  </Tooltip>
                </Flex>
                <AutoComplete
                  className="settings-model-input"
                  aria-label="模型"
                  value={modelDraft}
                  options={modelOptions}
                  placeholder="选择或输入模型名"
                  size="large"
                  style={{ width: '100%' }}
                  classNames={{ popup: { root: 'settings-model-popup' } }}
                  onChange={(value) => setModelDraft(String(value))}
                  onSelect={(value) => {
                    setModelDraft(String(value));
                    if (String(value) !== detail.meta.model) {
                      void onModelChange(String(value));
                    }
                  }}
                />
                <Flex align="center" justify="space-between" wrap="wrap" gap={8}>
                  <Flex align="baseline" gap={6} flex={1} style={{ minWidth: 220 }}>
                    <Typography.Text type="secondary" style={{ fontSize: 12, flex: 'none' }}>
                      当前生效
                    </Typography.Text>
                    <Typography.Text
                      code
                      title={detail.meta.model}
                      style={{
                        minWidth: 0,
                        whiteSpace: 'normal',
                        overflowWrap: 'anywhere',
                        fontSize: 12,
                      }}
                    >
                      {detail.meta.model}
                    </Typography.Text>
                  </Flex>
                  <Space size={6} style={{ flex: 'none' }}>
                    <Button
                      type="primary"
                      disabled={!modelDraft.trim() || modelDraft.trim() === detail.meta.model}
                      onClick={commitModel}
                    >
                      应用
                    </Button>
                    <Tooltip title="从提供商 /models 刷新模型列表">
                      <Button
                        type="text"
                        shape="circle"
                        icon={<ReloadOutlined />}
                        loading={modelsLoading}
                        aria-label="刷新模型列表"
                        onClick={() => void onRefreshModels(true)}
                      />
                    </Tooltip>
                  </Space>
                </Flex>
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
                    <motion.button
                      type="button"
                      className="field-help-btn"
                      aria-label="思考等级说明"
                      whileTap={{ scale: 0.92 }}
                      transition={{ duration: 0.12, ease: [0.22, 1, 0.36, 1] }}
                    >
                      <InfoCircleOutlined />
                    </motion.button>
                  </Tooltip>
                </Flex>
                <Select
                  aria-label="思考等级"
                  value={reasoningValue}
                  options={REASONING_OPTIONS}
                  placeholder={reasoningPlaceholder}
                  size="large"
                  style={{ width: '100%' }}
                  onChange={(value) => void onReasoningChange(value as ReasoningLevel)}
                />
              </Flex>
            </Flex>
          </Card>

          <ContextUsageCard usage={detail.contextUsage} />

          <Card
            size="small"
            className="settings-section"
            title={
              <Flex align="center" gap={8}>
                <Typography.Text strong>会话用量</Typography.Text>
                {hasSubagentUsage && (
                  <Tag color="processing" style={{ margin: 0 }}>
                    含子代理
                  </Tag>
                )}
              </Flex>
            }
            styles={{ body: { padding: 16 } }}
          >
            <Flex vertical gap={12}>
              <Flex wrap="wrap" gap={10}>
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
                  label="缓存命中"
                  value={formatTokens(cachedTokens)}
                  sub="tokens"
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
              </Flex>
              {hasSubagentUsage && subagentUsage && (
                <Card
                  size="small"
                  type="inner"
                  title={
                    <Flex align="center" gap={6}>
                      <ApartmentOutlined style={{ color: token.colorPrimary }} />
                      <Typography.Text strong>其中：子代理用量</Typography.Text>
                    </Flex>
                  }
                  styles={{ body: { padding: 12 } }}
                >
                  <Flex wrap="wrap" gap={10}>
                    <UsageCard
                      label="子代理输入"
                      value={formatTokens(subagentUsage.promptTokens)}
                    />
                    <UsageCard
                      label="子代理输出"
                      value={formatTokens(subagentUsage.completionTokens)}
                    />
                    <UsageCard
                      label="子代理合计"
                      value={formatTokens(subagentUsage.totalTokens)}
                    />
                    <UsageCard
                      label="子代理缓存命中"
                      value={formatTokens(subagentCached)}
                      sub={`命中率 ${subagentRateLabel}`}
                    >
                      <Progress
                        percent={Number(subagentRate.toFixed(1))}
                        showInfo={false}
                        size="small"
                        style={{ margin: 0 }}
                      />
                    </UsageCard>
                    <UsageCard
                      label="子代理费用"
                      value={formatCost(subagentUsage.costUsd)}
                    />
                  </Flex>
                </Card>
              )}
            </Flex>
          </Card>

          <Card
            size="small"
            className="settings-section"
            title={
              <Flex align="center" gap={8}>
                <Typography.Text strong>可用技能</Typography.Text>
                <Typography.Text type="secondary" style={{ fontSize: 12 }}>
                  {normalizedSkillQuery
                    ? `${visibleSkills.length}/${skills.length}`
                    : `${skills.length} 个`}
                </Typography.Text>
              </Flex>
            }
            extra={
              <Button
                type="link"
                size="small"
                style={{ padding: 0 }}
                onClick={onOpenSkills}
              >
                管理技能 <ArrowRightOutlined />
              </Button>
            }
            styles={{ body: { padding: 16 } }}
          >
            {skills.length === 0 ? (
              <UiEmptyState
                compact
                icon={<ExperimentOutlined />}
                title="暂无可用技能"
                description="在会话中创建技能后，共享技能列表会显示在这里。"
              />
            ) : (
              <Flex vertical gap={10}>
                <Input
                  allowClear
                  prefix={<SearchOutlined />}
                  placeholder="搜索技能名称或描述…"
                  value={skillQuery}
                  onChange={(event) => setSkillQuery(event.target.value)}
                  aria-label="搜索技能"
                />
                {visibleSkills.length === 0 ? (
                  <UiEmptyState
                    compact
                    icon={<SearchOutlined />}
                    title="没有匹配的技能"
                    description="换个关键词试试，或清空搜索查看全部技能。"
                    actions={
                      <Button size="small" onClick={() => setSkillQuery('')}>
                        清空搜索
                      </Button>
                    }
                  />
                ) : (
                  <div
                    className="scroll-stable"
                    style={{ maxHeight: 'min(38vh, 340px)', overflowY: 'auto', paddingRight: 4 }}
                  >
                    <List
                      size="small"
                      dataSource={visibleSkills}
                      split={false}
                      renderItem={(skill) => (
                        <List.Item style={{ padding: '5px 0', border: 0 }}>
                          <Card
                            size="small"
                            style={{ width: '100%' }}
                            styles={{ body: { padding: '8px 10px' } }}
                          >
                            <Flex vertical gap={2}>
                              <Typography.Text strong style={{ fontSize: 13 }}>
                                {skill.name}
                              </Typography.Text>
                              <Typography.Paragraph
                                type="secondary"
                                ellipsis={{ rows: 2 }}
                                style={{ margin: 0, fontSize: 12, lineHeight: 1.5 }}
                              >
                                {skill.description}
                              </Typography.Paragraph>
                            </Flex>
                          </Card>
                        </List.Item>
                      )}
                    />
                  </div>
                )}
              </Flex>
            )}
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
                size="large"
                icon={<CompressOutlined />}
                loading={compacting}
                onClick={() => void handleCompact()}
              >
                压缩上下文
              </Button>
              <Button
                block
                size="large"
                danger
                icon={<DeleteOutlined />}
                onClick={onDelete}
              >
                删除会话
              </Button>
              <Flex align="center" gap={8} style={{ minWidth: 0 }}>
                <Typography.Text type="secondary" style={{ fontSize: 12, flex: 'none' }}>
                  会话 ID
                </Typography.Text>
                <Typography.Text
                  code
                  style={{ fontSize: 12, overflowWrap: 'anywhere', minWidth: 0 }}
                >
                  {detail.meta.id}
                </Typography.Text>
              </Flex>
            </Flex>
          </Card>

        </Flex>
      )}
    </Drawer>
  );
}
