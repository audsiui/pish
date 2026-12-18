import { useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { Typography } from 'antd';
import { motion } from 'motion/react';
import {
  DatabaseOutlined,
  ExperimentOutlined,
  IdcardOutlined,
  SettingOutlined,
  ToolOutlined,
} from '@ant-design/icons';
import type { GatewayBackend } from './gatewayBackend';
import { SettingsConfigView } from './SettingsConfigView';
import { SettingsRuntimeView } from './SettingsRuntimeView';
import { MemorySettingsView } from './MemorySettingsView';
import { PresetsSettingsView } from './PresetsSettingsView';
import { SkillsSettingsView } from './SkillsSettingsView';
import { FADE_IN_TRANSITION } from './motionUi';

export type SettingsSection = 'config' | 'skills' | 'memory' | 'presets' | 'runtime';

const SECTIONS: Array<{
  key: SettingsSection;
  label: string;
  hint: string;
  icon: ReactNode;
}> = [
  {
    key: 'config',
    label: '通用设置',
    hint: '模型、上下文、通道与预算',
    icon: <SettingOutlined />,
  },
  {
    key: 'skills',
    label: '技能管理',
    hint: '技能库与自动加载',
    icon: <ExperimentOutlined />,
  },
  {
    key: 'memory',
    label: '记忆管理',
    hint: '核心记忆、用户画像与记忆库',
    icon: <DatabaseOutlined />,
  },
  {
    key: 'presets',
    label: '人格预设',
    hint: '对话开场与人格示例',
    icon: <IdcardOutlined />,
  },
  {
    key: 'runtime',
    label: '运行与维护',
    hint: '运行状态、更新重启与日志',
    icon: <ToolOutlined />,
  },
];

export function SettingsPage({
  backend,
  section,
  onSectionChange,
  onSkillsChanged,
}: {
  backend: GatewayBackend;
  section: SettingsSection;
  onSectionChange: (section: SettingsSection) => void;
  onSkillsChanged?: () => void;
}) {
  const [visited, setVisited] = useState<Set<SettingsSection>>(() => new Set([section]));
  const [settingsSyncVersion, setSettingsSyncVersion] = useState(0);
  const mainRef = useRef<HTMLDivElement | null>(null);

  const selectSection = (next: SettingsSection) => {
    onSectionChange(next);
    setVisited((prev) => {
      if (prev.has(next)) return prev;
      const updated = new Set(prev);
      updated.add(next);
      return updated;
    });
  };

  useLayoutEffect(() => {
    const node = mainRef.current;
    if (node) node.scrollTop = 0;
  }, [section]);

  return (
    <div className="settings-shell">
      <nav className="settings-rail" aria-label="设置分类">
        <Typography.Text type="secondary" className="settings-rail-caption">
          设置分类
        </Typography.Text>
        {SECTIONS.map((item) => (
          <motion.button
            key={item.key}
            type="button"
            className={`settings-rail-item${section === item.key ? ' is-active' : ''}`}
            aria-current={section === item.key ? 'page' : undefined}
            onClick={() => selectSection(item.key)}
            whileTap={{ scale: 0.985 }}
            transition={{ duration: 0.12, ease: [0.22, 1, 0.36, 1] }}
          >
            <span className="settings-rail-icon">{item.icon}</span>
            <span className="settings-rail-text">
              <span className="settings-rail-label">{item.label}</span>
              <span className="settings-rail-hint">{item.hint}</span>
            </span>
          </motion.button>
        ))}
      </nav>

      <div className="settings-main" ref={mainRef}>
        {visited.has('config') && (
          <motion.div
            className="settings-pane"
            role="tabpanel"
            style={{ display: section === 'config' ? 'block' : 'none' }}
            initial={false}
            animate={{ opacity: section === 'config' ? 1 : 0 }}
            transition={FADE_IN_TRANSITION}
          >
            <SettingsConfigView
              backend={backend}
              onOpenRuntime={() => selectSection('runtime')}
              syncVersion={settingsSyncVersion}
            />
          </motion.div>
        )}
        {visited.has('skills') && (
          <motion.div
            className="settings-pane is-skills"
            role="tabpanel"
            style={{ display: section === 'skills' ? 'block' : 'none' }}
            initial={false}
            animate={{ opacity: section === 'skills' ? 1 : 0 }}
            transition={FADE_IN_TRANSITION}
          >
            <SkillsSettingsView
              backend={backend}
              onOpenRuntime={() => selectSection('runtime')}
              onSkillsChanged={onSkillsChanged}
              onAutoLoadChanged={() => setSettingsSyncVersion((version) => version + 1)}
            />
          </motion.div>
        )}
        {visited.has('memory') && (
          <motion.div
            className="settings-pane"
            role="tabpanel"
            style={{ display: section === 'memory' ? 'block' : 'none' }}
            initial={false}
            animate={{ opacity: section === 'memory' ? 1 : 0 }}
            transition={FADE_IN_TRANSITION}
          >
            <MemorySettingsView backend={backend} />
          </motion.div>
        )}
        {visited.has('presets') && (
          <motion.div
            className="settings-pane"
            role="tabpanel"
            style={{ display: section === 'presets' ? 'block' : 'none' }}
            initial={false}
            animate={{ opacity: section === 'presets' ? 1 : 0 }}
            transition={FADE_IN_TRANSITION}
          >
            <PresetsSettingsView backend={backend} onOpenRuntime={() => selectSection('runtime')} />
          </motion.div>
        )}
        {visited.has('runtime') && (
          <motion.div
            className="settings-pane"
            role="tabpanel"
            style={{ display: section === 'runtime' ? 'block' : 'none' }}
            initial={false}
            animate={{ opacity: section === 'runtime' ? 1 : 0 }}
            transition={FADE_IN_TRANSITION}
          >
            <SettingsRuntimeView backend={backend} />
          </motion.div>
        )}
      </div>
    </div>
  );
}
