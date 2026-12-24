import type {
  SettingsField,
  SettingsPricingEntry,
  SettingsSnapshot,
} from './types';

export const BASIC_FIELD_KEYS = new Set([
  'preset',
  'workspace',
  'webui.enabled',
  'webui.host',
  'webui.port',
  'webui.token',
  'telegram.bot_token',
  'telegram.allowed_user_id',
  'cron.timezone',
]);

/** Groups owned by the dedicated “模型与用量” settings pane. */
export const MODEL_USAGE_GROUP_IDS = new Set(['model', 'pricing']);

export function isModelUsageField(field: SettingsField): boolean {
  return MODEL_USAGE_GROUP_IDS.has(field.group);
}

export function isAdvancedField(field: SettingsField): boolean {
  return !BASIC_FIELD_KEYS.has(field.key);
}

export function settingsFieldId(key: string): string {
  return `settings-field-${key.replace(/[^a-zA-Z0-9_-]/g, '-')}`;
}

export function findPricingField(settings: SettingsSnapshot | null): SettingsField | undefined {
  return settings?.fields.find((field) => field.kind === 'pricing');
}

/** True when a validation key refers to the pricing block (field key or fallback). */
export function isPricingKey(
  key: string,
  settings: SettingsSnapshot | null,
): boolean {
  if (key === 'pricing') return true;
  const pricingField = findPricingField(settings);
  if (!pricingField) return key.startsWith('pricing.');
  return key === pricingField.key || key.startsWith(`${pricingField.key}.`);
}

export function convertScalar(
  field: SettingsField,
  raw: string,
): { value?: unknown; error?: string } {
  if (field.kind === 'bool') return { value: raw === 'true' };
  if (field.kind === 'int' || field.kind === 'float') {
    const trimmed = raw.trim();
    if (trimmed === '') {
      return field.nullable
        ? { value: null }
        : { error: `${field.label} 不能为空` };
    }
    const number = Number(trimmed);
    if (!Number.isFinite(number)) return { error: `${field.label} 需要数字` };
    if (field.kind === 'int' && !Number.isInteger(number)) {
      return { error: `${field.label} 需要整数` };
    }
    if (field.kind === 'int' && number < 0) {
      return { error: `${field.label} 需要非负整数` };
    }
    if (field.min != null && number < field.min) {
      return { error: `${field.label} 不能小于 ${field.min}` };
    }
    if (field.max != null && number > field.max) {
      return { error: `${field.label} 不能大于 ${field.max}` };
    }
    return { value: number };
  }
  if (field.kind === 'list') {
    return {
      value: raw
        .split(',')
        .map((item) => item.trim())
        .filter(Boolean),
    };
  }
  if (field.nullable && raw.trim() === '') return { value: null };
  return { value: raw };
}

export function pricingEntriesForSettings(settings: SettingsSnapshot): SettingsPricingEntry[] {
  const pricingField = settings.fields.find((field) => field.kind === 'pricing');
  const configured = pricingField?.entries ?? [];
  const currentModel =
    settings.fields.find((field) => field.key === 'model')?.value.trim() ?? '';
  if (!currentModel || configured.some((entry) => entry.model === currentModel)) {
    return configured;
  }
  return [
    {
      model: currentModel,
      inputPerMillion: '0',
      outputPerMillion: '0',
      cachedInputPerMillion: '0',
    },
    ...configured,
  ];
}

export function canonicalPricing(entries: SettingsPricingEntry[]): string {
  const rows = entries
    .map((entry) => [
      entry.model.trim(),
      entry.inputPerMillion.trim(),
      entry.outputPerMillion.trim(),
      entry.cachedInputPerMillion.trim(),
    ])
    .sort((left, right) => left[0].localeCompare(right[0]));
  return JSON.stringify(rows);
}

export function pricingPayload(entries: SettingsPricingEntry[]): {
  value?: Record<string, Record<string, number>>;
  error?: string;
} {
  const result: Record<string, Record<string, number>> = {};
  for (const [index, entry] of entries.entries()) {
    const model = entry.model.trim();
    if (model === '') return { error: `第 ${index + 1} 行模型名不能为空` };
    if (model in result) return { error: `模型名重复：${model}` };
    const prices: Record<string, number> = {};
    for (const [field, raw] of [
      ['input_per_million', entry.inputPerMillion],
      ['output_per_million', entry.outputPerMillion],
      ['cached_input_per_million', entry.cachedInputPerMillion],
    ] as const) {
      const trimmed = raw.trim();
      const number = trimmed === '' ? 0 : Number(trimmed);
      if (!Number.isFinite(number) || number < 0) {
        return { error: `${model} 的 ${field} 必须是非负数字` };
      }
      prices[field] = number;
    }
    result[model] = prices;
  }
  return { value: result };
}
