/** Shared name rules matching the backend validators. */

const SKILL_NAME_PATTERN = /^[a-z0-9][a-z0-9._-]{0,63}$/;
const PRESET_NAME_PATTERN = /^[A-Za-z0-9_-]+$/;

/** Skills and memory-bank entries share the same backend validator. */
export function validateSkillName(value: string): string | null {
  const name = value.trim();
  if (!name) return '名称不能为空';
  if (Array.from(name).length > 64) return '名称不能超过 64 个字符';
  if (!SKILL_NAME_PATTERN.test(name)) {
    return '名称需以小写字母或数字开头，只含小写字母、数字、. _ -';
  }
  return null;
}

export function validatePresetName(value: string): string | null {
  const name = value.trim();
  if (!name) return '预设名不能为空';
  if (new TextEncoder().encode(name).length > 64) return '预设名超过 64 字符上限';
  if (!PRESET_NAME_PATTERN.test(name)) {
    return '预设名只能包含 ASCII 字母、数字、- 和 _';
  }
  return null;
}
