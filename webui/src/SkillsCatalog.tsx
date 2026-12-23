import { Button, Flex, Input, Tooltip } from 'antd';
import {
  ExperimentOutlined,
  SearchOutlined,
  ThunderboltOutlined,
  WarningOutlined,
} from '@ant-design/icons';
import { motion } from 'motion/react';
import { EASE_OUT } from './motionUi';
import { UiEmptyState } from './UiPrimitives';
import { usageSummary } from './skillsModel';
import type { SkillCatalogEntry } from './types';

interface SkillCategoryGroup {
  category: string;
  label: string;
  items: SkillCatalogEntry[];
}

interface SkillsCatalogProps {
  catalog: SkillCatalogEntry[];
  categories: Array<{ key: string; count: number; label: string }>;
  visibleSkills: SkillCatalogEntry[];
  groupedSkills: SkillCategoryGroup[];
  query: string;
  categoryFilter: string;
  selectedKey: string | null;
  reduceMotion: boolean;
  onQueryChange: (value: string) => void;
  onCategoryFilterChange: (filter: string) => void;
  onClearFilters: () => void;
  onSelect: (key: string) => void;
}

export function SkillsCatalog({
  catalog,
  categories,
  visibleSkills,
  groupedSkills,
  query,
  categoryFilter,
  selectedKey,
  reduceMotion,
  onQueryChange,
  onCategoryFilterChange,
  onClearFilters,
  onSelect,
}: SkillsCatalogProps) {
  return (
    <aside className="skills-list-panel" aria-label="技能列表">
      <div className="skills-list-top">
        <Input
          allowClear
          prefix={<SearchOutlined />}
          placeholder="搜索名称、描述、分类"
          aria-label="搜索技能"
          value={query}
          onChange={(event) => onQueryChange(event.target.value)}
        />
        <div
          className="settings-group-chips skills-category-chips"
          role="group"
          aria-label="按分类筛选"
        >
          <button
            type="button"
            className={`settings-group-chip${categoryFilter === 'all' ? ' is-active' : ''}`}
            aria-pressed={categoryFilter === 'all'}
            onClick={() => onCategoryFilterChange('all')}
          >
            全部
            <span className="skills-chip-count">{catalog.length}</span>
          </button>
          {categories.map((category) => (
            <button
              key={category.key}
              type="button"
              className={`settings-group-chip${categoryFilter === category.key ? ' is-active' : ''}`}
              aria-pressed={categoryFilter === category.key}
              onClick={() => onCategoryFilterChange(category.key)}
            >
              {category.label}
              <span className="skills-chip-count">{category.count}</span>
            </button>
          ))}
        </div>
      </div>
      <div className="skills-list-scroll">
        {catalog.length === 0 ? (
          <UiEmptyState
            compact
            icon={<ExperimentOutlined />}
            title="技能库为空"
            description="新建一个技能，或让 agent 在会话中用 skill_manage 创建。"
          />
        ) : visibleSkills.length === 0 ? (
          <UiEmptyState
            compact
            icon={<SearchOutlined />}
            title="没有匹配的技能"
            description="换个关键词或清除筛选试试。"
            actions={
              <Button size="small" onClick={onClearFilters}>
                清除筛选
              </Button>
            }
          />
        ) : (
          groupedSkills.map((group) => (
            <div key={group.category} className="skills-group">
              <div className="skills-group-title">
                <span>{group.label}</span>
                <span>{group.items.length}</span>
              </div>
              <Flex vertical gap={4}>
                {group.items.map((item) => {
                  const selected = item.key === selectedKey;
                  return (
                    <motion.button
                      key={item.key}
                      type="button"
                      className={`skill-list-item${selected ? ' is-active' : ''}`}
                      aria-pressed={selected}
                      onClick={() => onSelect(item.key)}
                      whileTap={reduceMotion ? undefined : { scale: 0.988 }}
                      transition={{ duration: 0.12, ease: EASE_OUT }}
                    >
                      {selected && (
                        <motion.span
                          layoutId="skill-active-pill"
                          className="skill-active-pill"
                          aria-hidden="true"
                          transition={
                            reduceMotion
                              ? { duration: 0 }
                              : { duration: 0.18, ease: EASE_OUT }
                          }
                        />
                      )}
                      <span className="skill-list-content">
                        <span className="skill-list-row">
                          <span className="skill-list-name">{item.name}</span>
                          <span className="skill-list-badges">
                            {item.autoLoad && (
                              <Tooltip title="自动全文加载">
                                <ThunderboltOutlined
                                  className="skill-autoload-icon"
                                  aria-label="自动加载"
                                />
                              </Tooltip>
                            )}
                            {!item.available && (
                              <Tooltip title={item.unavailableReason ?? '当前不可用'}>
                                <WarningOutlined
                                  className="skill-warn-icon"
                                  aria-label="当前不可用"
                                />
                              </Tooltip>
                            )}
                          </span>
                        </span>
                        <span className="skill-list-desc">
                          {item.description || '（无描述）'}
                        </span>
                        <span className="skill-list-meta">
                          {usageSummary(item.usage)}
                        </span>
                      </span>
                    </motion.button>
                  );
                })}
              </Flex>
            </div>
          ))
        )}
      </div>
    </aside>
  );
}

