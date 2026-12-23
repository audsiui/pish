import { describe, expect, it } from 'vitest';
import { validatePresetName, validateSkillName } from './validation';

describe('validateSkillName', () => {
  it('accepts backend-compatible names', () => {
    expect(validateSkillName('code-review')).toBeNull();
    expect(validateSkillName('a.b_c-1')).toBeNull();
    expect(validateSkillName('0task')).toBeNull();
  });

  it('rejects empty, uppercase, unsafe, and overlong names', () => {
    expect(validateSkillName('   ')).not.toBeNull();
    expect(validateSkillName('Code-Review')).not.toBeNull();
    expect(validateSkillName('-leading')).not.toBeNull();
    expect(validateSkillName('bad/name')).not.toBeNull();
    expect(validateSkillName('a'.repeat(65))).not.toBeNull();
  });
});

describe('validatePresetName', () => {
  it('accepts ASCII alphanumeric names with dashes and underscores', () => {
    expect(validatePresetName('default')).toBeNull();
    expect(validatePresetName('My_Preset-2')).toBeNull();
  });

  it('rejects empty, dotted, non-ASCII, and overlong names', () => {
    expect(validatePresetName('')).not.toBeNull();
    expect(validatePresetName('my.preset')).not.toBeNull();
    expect(validatePresetName('预设')).not.toBeNull();
    expect(validatePresetName('a'.repeat(65))).not.toBeNull();
  });
});
