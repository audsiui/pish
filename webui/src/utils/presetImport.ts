import type { PresetMessageInfo } from '../types';
import { validatePresetName } from './validation';

/** Mirrors the validation limits in `src/preset.rs` so bad uploads fail early. */
export const MAX_PRESET_MESSAGES = 64;
export const MAX_PRESET_CHARS = 200_000;

const ALLOWED_MESSAGE_FIELDS = new Set(['role', 'content', 'reasoning']);

function fail(message: string): never {
  throw new Error(message);
}

function trimmedChars(value: string): number {
  return Array.from(value.trim()).length;
}

/**
 * Parse an uploaded preset JSON file into validated messages.
 * Accepts the documented top-level array, or an object with a `messages` array.
 */
export function parsePresetJson(raw: string): PresetMessageInfo[] {
  const text = raw.replace(/^\uFEFF/, '').trim();
  if (!text) fail('JSON 文件为空');

  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    fail(`JSON 解析失败：${detail}`);
  }

  const candidate = Array.isArray(parsed)
    ? parsed
    : parsed !== null && typeof parsed === 'object' && 'messages' in parsed
      ? (parsed as { messages?: unknown }).messages
      : undefined;
  if (!Array.isArray(candidate)) {
    fail('JSON 顶层必须是消息数组（形如 [{"role":"user","content":"..."}]）');
  }
  if (candidate.length === 0) fail('messages 不能为空');
  if (candidate.length > MAX_PRESET_MESSAGES) {
    fail(`messages 超过 ${MAX_PRESET_MESSAGES} 条上限`);
  }

  const messages: PresetMessageInfo[] = [];
  let totalChars = 0;
  let expected = 'user';
  for (let index = 0; index < candidate.length; index += 1) {
    const position = index + 1;
    const item: unknown = candidate[index];
    if (item === null || typeof item !== 'object' || Array.isArray(item)) {
      fail(`第 ${position} 条必须是对象，包含 role、content 和可选 reasoning`);
    }
    const record = item as Record<string, unknown>;
    const unknownFields = Object.keys(record).filter((key) => !ALLOWED_MESSAGE_FIELDS.has(key));
    if (unknownFields.length > 0) {
      fail(`第 ${position} 条包含不支持的字段：${unknownFields.join('、')}`);
    }

    const role = record.role;
    if (role !== 'user' && role !== 'assistant') {
      fail(`第 ${position} 条 role 必须是 user 或 assistant，当前为 ${JSON.stringify(role)}`);
    }
    if (role !== expected) {
      fail(`第 ${position} 条 role 必须是 ${expected}，以保持 user/assistant 交替`);
    }

    const content = record.content;
    if (typeof content !== 'string') fail(`第 ${position} 条 content 必须是字符串`);
    const contentChars = trimmedChars(content);
    if (contentChars === 0) fail(`第 ${position} 条 content 不能为空`);
    if (contentChars > MAX_PRESET_CHARS) {
      fail(`第 ${position} 条 content 超过 ${MAX_PRESET_CHARS} 字符上限`);
    }
    totalChars += contentChars;

    const rawReasoning = record.reasoning;
    let reasoning: string | undefined;
    if (rawReasoning !== undefined && rawReasoning !== null) {
      if (typeof rawReasoning !== 'string') {
        fail(`第 ${position} 条 reasoning 必须是字符串`);
      }
      const reasoningChars = trimmedChars(rawReasoning);
      if (reasoningChars > MAX_PRESET_CHARS) {
        fail(`第 ${position} 条 reasoning 超过 ${MAX_PRESET_CHARS} 字符上限`);
      }
      if (reasoningChars > 0 && role === 'user') {
        fail(`第 ${position} 条是 user，reasoning 只能配置在 assistant 消息上`);
      }
      totalChars += reasoningChars;
      if (reasoningChars > 0) reasoning = rawReasoning;
    }
    if (totalChars > MAX_PRESET_CHARS) {
      fail(`预设总字符数超过 ${MAX_PRESET_CHARS} 上限`);
    }

    messages.push({
      role,
      content,
      ...(reasoning !== undefined ? { reasoning } : {}),
    });
    expected = expected === 'user' ? 'assistant' : 'user';
  }

  if (messages[messages.length - 1]?.role !== 'assistant') {
    fail('最后一条必须是 assistant，真实用户消息才能自然接在后面');
  }
  return messages;
}

/** Derive a valid preset name from an uploaded file name when possible. */
export function presetNameFromFileName(fileName: string): string {
  const base = fileName.replace(/\.json$/i, '').trim();
  const name = base
    .replace(/[^A-Za-z0-9_-]+/g, '-')
    .replace(/^-+/, '')
    .slice(0, 64);
  return validatePresetName(name) === null ? name : '';
}
