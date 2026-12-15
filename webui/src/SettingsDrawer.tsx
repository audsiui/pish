import { useState } from 'react';
import { AutoComplete, Button, Drawer, Select, Tooltip } from 'antd';
import {
  CompressOutlined,
  DeleteOutlined,
  ReloadOutlined,
  SettingOutlined,
} from '@ant-design/icons';
import { REASONING_OPTIONS } from './constants';
import { formatCost, formatTokens } from './format';
import type { ConversationDetail, ReasoningLevel, SkillInfo } from './types';

interface SettingsDrawerProps {
  open: boolean;
  onClose: () => void;
  detail: ConversationDetail | null;
  skills: SkillInfo[];
  models: string[];
  modelsLoading: boolean;
  modelsError: string | null;
  onRefreshModels: () => Promise<void>;
  onModelChange: (model: string) => Promise<void>;
  onReasoningChange: (level: ReasoningLevel) => Promise<void>;
  onCompact: () => Promise<void>;
  onDelete: () => void;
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
  onDelete,
}: SettingsDrawerProps) {
  const [compacting, setCompacting] = useState(false);
  const [modelEdit, setModelEdit] = useState<{ source: string; value: string } | null>(null);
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

  return (
    <Drawer
      open={open}
      onClose={onClose}
      placement="right"
      size="min(92vw, 380px)"
      rootClassName="settings-drawer"
      title={
        <span className="drawer-title">
          <SettingOutlined /> 会话设置
        </span>
      }
      styles={{ body: { padding: '8px 18px 28px' } }}
    >
      {!detail ? (
        <div className="settings-empty">请先选择一个会话。</div>
      ) : (
        <div className="settings-content">
          <section className="settings-section">
            <h3 className="settings-heading">模型与推理</h3>
            <label className="settings-field">
              <span className="settings-label">模型</span>
              <div className="settings-model-row">
                <AutoComplete
                  value={modelDraft}
                  options={modelOptions}
                  placeholder="选择或输入模型名"
                  size="large"
                  style={{ width: '100%' }}
                  onChange={(value) => setModelDraft(String(value))}
                  onSelect={(value) => {
                    setModelDraft(String(value));
                    if (String(value) !== detail.meta.model) {
                      void onModelChange(String(value));
                    }
                  }}
                />
                <Button
                  className="model-apply-btn"
                  size="large"
                  disabled={!modelDraft.trim() || modelDraft.trim() === detail.meta.model}
                  onClick={commitModel}
                >
                  应用
                </Button>
                <Tooltip title="从提供商 /models 刷新模型列表">
                  <Button
                    className="icon-btn"
                    type="text"
                    shape="circle"
                    icon={<ReloadOutlined />}
                    loading={modelsLoading}
                    aria-label="刷新模型列表"
                    onClick={() => void onRefreshModels()}
                  />
                </Tooltip>
              </div>
              <span className="settings-hint">
                支持搜索/直接输入任意模型名；只影响当前会话，不修改全局默认值。
              </span>
              {modelsError && (
                <span className="settings-hint settings-error-hint">
                  模型列表获取失败，已保留当前配置模型：{modelsError}
                </span>
              )}
            </label>
            <label className="settings-field">
              <span className="settings-label">思考等级</span>
              <Select
                value={detail.settings.reasoning}
                options={REASONING_OPTIONS}
                size="large"
                style={{ width: '100%' }}
                onChange={(value) => void onReasoningChange(value as ReasoningLevel)}
              />
            </label>
          </section>

          <section className="settings-section">
            <h3 className="settings-heading">会话用量</h3>
            <div className="usage-grid">
              <div className="usage-card">
                <span className="usage-label">输入 tokens</span>
                <span className="usage-value">{formatTokens(detail.usage.promptTokens)}</span>
              </div>
              <div className="usage-card">
                <span className="usage-label">输出 tokens</span>
                <span className="usage-value">{formatTokens(detail.usage.completionTokens)}</span>
              </div>
              <div className="usage-card">
                <span className="usage-label">合计</span>
                <span className="usage-value">{formatTokens(detail.usage.totalTokens)}</span>
              </div>
              <div className="usage-card">
                <span className="usage-label">估算费用</span>
                <span className="usage-value">{formatCost(detail.usage.costUsd)}</span>
              </div>
            </div>
          </section>

          <section className="settings-section">
            <h3 className="settings-heading">可用技能（共享）</h3>
            <div className="skill-list">
              {skills.length === 0 ? (
                <div className="settings-hint">暂无技能。</div>
              ) : (
                skills.map((skill) => (
                  <div className="skill-item" key={skill.name}>
                    <code className="skill-name">{skill.name}</code>
                    <span className="skill-desc">{skill.description}</span>
                  </div>
                ))
              )}
            </div>
            <span className="settings-hint">
              技能与记忆由所有渠道共享；会话列表、消息历史与队列相互隔离。
            </span>
          </section>

          <section className="settings-section">
            <h3 className="settings-heading">会话操作</h3>
            <div className="settings-actions">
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
            </div>
            <div className="settings-meta">
              <span>会话 ID</span>
              <code>{detail.meta.id}</code>
            </div>
          </section>

          <div className="proto-note">
            WebUI 通过本地 WebSocket 网关连接 pish daemon；会话列表与 Telegram
            隔离，技能、记忆、预设与模型配置由所有渠道共享。
          </div>
        </div>
      )}
    </Drawer>
  );
}
