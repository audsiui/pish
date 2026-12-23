import type { SkillCatalogEntry, SkillFileContent, SkillUsageInfo } from './types';

export const SKILL_MD_CHAR_LIMIT = 100_000;
export const MAX_SKILL_BYTES = 1_048_576;
export const DEFAULT_MD_PREVIEW = '';

export interface EditState {
  filePath: string;
  draft: string;
  baseline: string;
  tab: 'edit' | 'preview';
}

export interface CreateState {
  name: string;
  category: string;
  description: string;
  body: string;
  tab: 'edit' | 'preview';
}

export interface FileEditState {
  selection: string;
  cache: Record<string, SkillFileContent>;
  loading: boolean;
  error: string | null;
  editing: EditState | null;
  editError: string | null;
}

export const INITIAL_FILE_STATE: FileEditState = {
  selection: 'SKILL.md',
  cache: {},
  loading: false,
  error: null,
  editing: null,
  editError: null,
};

export function charCount(text: string): number {
  return Array.from(text).length;
}

export function categoryLabel(category: string): string {
  return category === 'general' ? '通用' : category;
}

export function isMarkdownPath(path: string): boolean {
  return /\.md$/i.test(path);
}

export function fileLanguage(path: string): string {
  const extension = path.split('.').pop()?.toLowerCase() ?? '';
  const map: Record<string, string> = {
    py: 'python',
    js: 'javascript',
    ts: 'typescript',
    sh: 'bash',
    bash: 'bash',
    rb: 'ruby',
    yml: 'yaml',
    json: 'json',
    yaml: 'yaml',
    tex: 'tex',
  };
  return map[extension] ?? (extension || 'text');
}

export function usageSummary(usage: SkillUsageInfo): string {
  const parts: string[] = [];
  if (usage.useCount > 0) parts.push(`用过 ${usage.useCount} 次`);
  if (usage.viewCount > 0 && usage.useCount === 0) parts.push(`查看 ${usage.viewCount} 次`);
  if (usage.createdBy === 'agent') parts.push('agent 创建');
  return parts.length > 0 ? parts.join(' · ') : '尚未使用';
}

/** Mirror the list grouping order so the first entry is the first visible row. */
export function orderCatalog(entries: SkillCatalogEntry[]): SkillCatalogEntry[] {
  return [...entries].sort((left, right) => {
    if (left.category === 'general' && right.category !== 'general') return -1;
    if (right.category === 'general' && left.category !== 'general') return 1;
    return (
      left.category.localeCompare(right.category) ||
      left.name.localeCompare(right.name) ||
      left.key.localeCompare(right.key)
    );
  });
}

export function splitFrontmatter(content: string): { front: string; body: string } {
  const text = content.startsWith('\uFEFF') ? content.slice(1) : content;
  const lines = text.split('\n');
  if (lines[0]?.trim() !== '---') return { front: '', body: content };
  for (let index = 1; index < lines.length; index += 1) {
    if (lines[index].trim() === '---') {
      return {
        front: lines.slice(1, index).join('\n'),
        body: lines
          .slice(index + 1)
          .join('\n')
          .replace(/^\n+/, ''),
      };
    }
  }
  return { front: '', body: content };
}

export function composeSkillMd(name: string, description: string, body: string): string {
  const safeName = JSON.stringify(name.trim());
  const safeDescription = JSON.stringify(description.trim().replace(/\s+/g, ' '));
  return `---\nname: ${safeName}\ndescription: ${safeDescription}\n---\n\n${body.trim()}\n`;
}

export function createFormDirty(creating: CreateState | null): boolean {
  return (
    creating !== null &&
    (creating.name !== '' ||
      creating.category !== '' ||
      creating.description !== '' ||
      creating.body !== '')
  );
}

/** Build the category chips and grouped visible rows used by both covers. */
export function buildCategoryGroups(catalog: SkillCatalogEntry[] | null): Array<{
  key: string;
  count: number;
  label: string;
}> {
  const counts = new Map<string, number>();
  for (const item of catalog ?? []) {
    counts.set(item.category, (counts.get(item.category) ?? 0) + 1);
  }
  return Array.from(counts.entries())
    .map(([key, count]) => ({ key, count, label: categoryLabel(key) }))
    .sort((left, right) => {
      if (left.key === 'general') return -1;
      if (right.key === 'general') return 1;
      return left.key.localeCompare(right.key);
    });
}
