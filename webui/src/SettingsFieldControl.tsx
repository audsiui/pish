import {
  Button,
  Flex,
  Input,
  Select,
  Space,
  Spin,
  Switch,
  Tooltip,
  Typography,
} from 'antd';
import { ReloadOutlined } from '@ant-design/icons';
import { settingsOptionLabel } from './messages';
import { convertScalar, settingsFieldId } from './settingsConfigModel';
import type { SettingsField } from './types';

interface SettingsFieldControlProps {
  field: SettingsField;
  current: string;
  dirty: boolean;
  models: string[];
  modelsLoading: boolean;
  modelsError: string | null;
  restartLocked: boolean;
  invalid: boolean;
  pendingClear: boolean;
  onChange: (field: SettingsField, value: string) => void;
  onRefreshModels: () => void;
  onClearSecret: (key: string) => void;
  onCancelClearSecret: (key: string) => void;
}

function ModelControl({
  field,
  current,
  models,
  modelsLoading,
  modelsError,
  restartLocked,
  invalid,
  hasError,
  onChange,
  onRefreshModels,
}: Pick<
  SettingsFieldControlProps,
  | 'field'
  | 'current'
  | 'models'
  | 'modelsLoading'
  | 'modelsError'
  | 'restartLocked'
  | 'invalid'
  | 'onChange'
  | 'onRefreshModels'
> & { hasError: boolean }) {
  const controlId = settingsFieldId(field.key);
  const statusId = `${controlId}-models`;
  const describedBy = [
    field.key === 'model' ? `${controlId}-desc ${statusId}` : `${controlId}-desc`,
    invalid ? `${controlId}-error` : '',
  ]
    .filter(Boolean)
    .join(' ');
  const options = models.map((model) => ({ value: model, label: model }));
  if (current && !models.includes(current)) {
    options.unshift({
      value: current,
      label: `${current}（当前配置，不在 /models 列表中）`,
    });
  }
  const placeholder =
    field.key === 'model'
      ? modelsLoading
        ? '正在从提供商 /models 获取…'
        : '从提供商 /models 选择模型'
      : field.nullable
        ? '留空则沿用默认模型'
        : '从提供商 /models 选择模型';
  return (
    <Flex vertical gap={6} className="settings-control-stack">
      <Flex align="center" gap={8}>
        <Select
          id={controlId}
          aria-label={field.label}
          aria-describedby={describedBy}
          aria-invalid={hasError || undefined}
          status={hasError ? 'error' : undefined}
          value={current || undefined}
          options={options}
          placeholder={placeholder}
          allowClear={field.nullable}
          disabled={restartLocked}
          showSearch
          optionFilterProp="value"
          style={{ flex: 1, minWidth: 0 }}
          notFoundContent={modelsLoading ? <Spin size="small" /> : '没有匹配的模型'}
          onChange={(value) => onChange(field, value == null ? '' : String(value))}
        />
        <Tooltip title="从提供商 /models 刷新模型列表">
          <Button
            icon={<ReloadOutlined />}
            loading={modelsLoading}
            disabled={restartLocked}
            aria-label="从提供商 /models 刷新模型列表"
            onClick={onRefreshModels}
          />
        </Tooltip>
      </Flex>
      {field.key === 'model' && (
        <Typography.Text
          id={statusId}
          type={modelsError ? 'warning' : 'secondary'}
          className="ui-text-meta"
        >
          {modelsLoading
            ? '正在从提供商 /models 刷新模型列表…'
            : modelsError
              ? `从提供商 /models 获取失败：${modelsError}${models.length > 0 ? '（已保留上次列表）' : ''}`
              : models.length > 0
                ? `来自提供商 /models，共 ${models.length} 个模型`
                : '尚未获取提供商 /models 模型列表'}
        </Typography.Text>
      )}
    </Flex>
  );
}

export function SettingsFieldControl({
  field,
  current,
  dirty,
  models,
  modelsLoading,
  modelsError,
  restartLocked,
  invalid,
  pendingClear,
  onChange,
  onRefreshModels,
  onClearSecret,
  onCancelClearSecret,
}: SettingsFieldControlProps) {
  const controlId = settingsFieldId(field.key);
  const issue =
    field.kind === 'int' || field.kind === 'float'
      ? convertScalar(field, current).error
      : undefined;
  const showIssue = Boolean(issue && dirty);
  const issueId = `${controlId}-issue`;
  const hasError = Boolean(invalid || showIssue);
  const describedBy = [
    `${controlId}-desc`,
    invalid ? `${controlId}-error` : '',
    showIssue ? issueId : '',
  ]
    .filter(Boolean)
    .join(' ');

  if (
    field.key === 'model' ||
    field.key === 'vision_model' ||
    field.key === 'compression_model'
  ) {
    return (
      <ModelControl
        field={field}
        current={current}
        models={models}
        modelsLoading={modelsLoading}
        modelsError={modelsError}
        restartLocked={restartLocked}
        invalid={invalid}
        hasError={hasError}
        onChange={onChange}
        onRefreshModels={onRefreshModels}
      />
    );
  }
  if (field.kind === 'bool') {
    return (
      <Flex align="center" className="settings-control-bool">
        <Switch
          id={controlId}
          checked={current === 'true'}
          aria-label={field.label}
          aria-describedby={describedBy}
          disabled={restartLocked}
          onChange={(checked) => onChange(field, checked ? 'true' : 'false')}
        />
      </Flex>
    );
  }
  if (field.kind === 'select') {
    return (
      <Select
        id={controlId}
        value={current}
        aria-label={field.label}
        aria-describedby={describedBy}
        aria-invalid={hasError || undefined}
        status={hasError ? 'error' : undefined}
        disabled={restartLocked}
        style={{ width: '100%' }}
        options={(field.options ?? []).map((option) => ({
          value: option,
          label: settingsOptionLabel(option),
        }))}
        onChange={(next) => onChange(field, next)}
      />
    );
  }
  if (field.kind === 'secret') {
    const value = current;
    return (
      <Flex vertical gap={6} className="settings-control-stack">
        <Input.Password
          id={controlId}
          value={pendingClear ? '' : value}
          aria-label={field.label}
          aria-describedby={describedBy}
          aria-invalid={hasError || undefined}
          status={hasError ? 'error' : undefined}
          disabled={restartLocked}
          placeholder={
            pendingClear
              ? '保存后将清空'
              : field.configured
                ? '已设置（留空保持不变）'
                : '未设置'
          }
          style={{ width: '100%' }}
          onChange={(event) => onChange(field, event.target.value)}
        />
        {(field.configured && !pendingClear && !value && field.key !== 'api_key') ||
        pendingClear ? (
          <Space size={8} wrap className="settings-inline-actions">
            {field.configured && !pendingClear && !value && field.key !== 'api_key' && (
              <Button
                type="link"
                size="small"
                danger
                disabled={restartLocked}
                style={{ padding: 0 }}
                onClick={() => {
                  if (restartLocked) return;
                  onClearSecret(field.key);
                }}
              >
                清除
              </Button>
            )}
            {pendingClear && (
              <Button
                type="link"
                size="small"
                disabled={restartLocked}
                style={{ padding: 0 }}
                onClick={() => {
                  if (restartLocked) return;
                  onCancelClearSecret(field.key);
                }}
              >
                取消清空
              </Button>
            )}
          </Space>
        ) : null}
      </Flex>
    );
  }
  return (
    <Flex vertical gap={4} className="settings-control-stack">
      <Input
        id={controlId}
        value={current}
        aria-label={field.label}
        aria-describedby={describedBy}
        aria-invalid={hasError || undefined}
        status={hasError ? 'error' : undefined}
        disabled={restartLocked}
        inputMode={field.kind === 'int' || field.kind === 'float' ? 'decimal' : undefined}
        placeholder={field.kind === 'list' ? '用逗号分隔' : undefined}
        style={{ width: '100%' }}
        onChange={(event) => onChange(field, event.target.value)}
      />
      {showIssue && (
        <Typography.Text id={issueId} type="danger" className="ui-text-meta">
          {issue}
        </Typography.Text>
      )}
    </Flex>
  );
}
