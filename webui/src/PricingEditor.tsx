import { AutoComplete, Button, Flex, Input, Typography } from 'antd';
import type { SettingsPricingEntry } from './types';

export function PricingEditor({
  entries,
  suggestions = [],
  onChange,
  disabled = false,
  invalid = false,
  errorId,
}: {
  entries: SettingsPricingEntry[];
  suggestions?: string[];
  onChange: (entries: SettingsPricingEntry[]) => void;
  disabled?: boolean;
  invalid?: boolean;
  errorId?: string;
}) {
  const modelOptions = Array.from(
    new Set([...suggestions, ...entries.map((entry) => entry.model.trim())].filter(Boolean)),
  ).map((model) => ({ value: model, label: model }));
  const updateEntry = (index: number, patch: Partial<SettingsPricingEntry>) => {
    if (disabled) return;
    onChange(entries.map((entry, current) => (current === index ? { ...entry, ...patch } : entry)));
  };
  const removeEntry = (index: number) => {
    if (disabled) return;
    onChange(entries.filter((_, current) => current !== index));
  };
  const describedBy = invalid && errorId ? errorId : undefined;
  return (
    <Flex vertical gap={10}>
      {entries.length === 0 && (
        <Typography.Text type="secondary" className="ui-text-meta">
          还没有计费配置，点击下方按钮添加模型价格。
        </Typography.Text>
      )}
      {entries.map((entry, index) => (
        <Flex key={`${entry.model}-${index}`} vertical gap={6} className="pricing-card">
          <Flex align="center" justify="space-between" gap={8} wrap="wrap">
            <Typography.Text strong>模型 {index + 1}</Typography.Text>
            <Button
              type="link"
              size="small"
              danger
              disabled={disabled}
              style={{ padding: 0 }}
              onClick={() => removeEntry(index)}
            >
              删除
            </Button>
          </Flex>
          <Flex vertical gap={4}>
            <label
              className="pricing-field-label"
              htmlFor={`pricing-model-${index}`}
            >
              模型名
            </label>
            <AutoComplete
              id={`pricing-model-${index}`}
              value={entry.model}
              options={modelOptions}
              aria-label="模型名"
              aria-invalid={invalid || undefined}
              aria-describedby={describedBy}
              disabled={disabled}
              placeholder="选择或输入模型名"
              style={{ width: '100%' }}
              onChange={(value) => updateEntry(index, { model: String(value) })}
            />
          </Flex>
          <div className="pricing-inputs">
            <label className="pricing-input">
              <Typography.Text type="secondary" className="ui-text-meta">
                输入价格 / 百万 token
              </Typography.Text>
              <Input
                value={entry.inputPerMillion}
                aria-invalid={invalid || undefined}
                aria-describedby={describedBy}
                disabled={disabled}
                onChange={(event) => updateEntry(index, { inputPerMillion: event.target.value })}
              />
            </label>
            <label className="pricing-input">
              <Typography.Text type="secondary" className="ui-text-meta">
                输出价格 / 百万 token
              </Typography.Text>
              <Input
                value={entry.outputPerMillion}
                aria-invalid={invalid || undefined}
                aria-describedby={describedBy}
                disabled={disabled}
                onChange={(event) => updateEntry(index, { outputPerMillion: event.target.value })}
              />
            </label>
            <label className="pricing-input">
              <Typography.Text type="secondary" className="ui-text-meta">
                缓存输入价格 / 百万 token
              </Typography.Text>
              <Input
                value={entry.cachedInputPerMillion}
                aria-invalid={invalid || undefined}
                aria-describedby={describedBy}
                disabled={disabled}
                onChange={(event) =>
                  updateEntry(index, { cachedInputPerMillion: event.target.value })
                }
              />
            </label>
          </div>
        </Flex>
      ))}
      <Flex>
        <Button
          size="small"
          disabled={disabled}
          onClick={() =>
            onChange([
              ...entries,
              {
                model: '',
                inputPerMillion: '0',
                outputPerMillion: '0',
                cachedInputPerMillion: '0',
              },
            ])
          }
        >
          添加模型价格
        </Button>
      </Flex>
    </Flex>
  );
}
