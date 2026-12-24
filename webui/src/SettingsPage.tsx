import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { Typography } from 'antd';
import { motion } from 'motion/react';
import {
  BarChartOutlined,
  DatabaseOutlined,
  ExperimentOutlined,
  IdcardOutlined,
  SettingOutlined,
  ToolOutlined,
} from '@ant-design/icons';
import type { GatewayBackend } from './gatewayBackend';
import { ModelUsageSettingsView } from './ModelUsageSettingsView';
import { SettingsConfigView } from './SettingsConfigView';
import { SettingsRuntimeView } from './SettingsRuntimeView';
import { MemorySettingsView } from './MemorySettingsView';
import { PresetsSettingsView } from './PresetsSettingsView';
import { SkillsSettingsView } from './SkillsSettingsView';
import { ErrorBoundary } from './ErrorBoundary';
import { FADE_IN_TRANSITION } from './motionUi';
import { resetRestartState } from './restartStore';
import {
  getSettingsRevision,
  notifySettingsChanged,
  subscribeSettingsChanged,
} from './settingsEvents';

export type SettingsSection =
  | 'config'
  | 'models'
  | 'skills'
  | 'memory'
  | 'presets'
  | 'runtime';

const SECTIONS: Array<{
  key: SettingsSection;
  label: string;
  hint: string;
  icon: ReactNode;
}> = [
  {
    key: 'config',
    label: '通用设置',
    hint: '上下文、通道、记忆与系统',
    icon: <SettingOutlined />,
  },
  {
    key: 'models',
    label: '模型与用量',
    hint: '模型配置、计费与用量统计',
    icon: <BarChartOutlined />,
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
  const [settingsRevision, setSettingsRevision] = useState(getSettingsRevision);
  const mainRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => subscribeSettingsChanged(setSettingsRevision), []);

  useEffect(
    () => () => {
      resetRestartState();
    },
    [],
  );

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

  const labelFor = (key: SettingsSection) =>
    SECTIONS.find((item) => item.key === key)?.label ?? '设置';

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
            <span className="settings-rail-icon" aria-hidden="true">
              {item.icon}
            </span>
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
            role="region"
            aria-label={`${labelFor('config')}面板`}
            style={{ display: section === 'config' ? 'block' : 'none' }}
            initial={false}
            animate={{ opacity: section === 'config' ? 1 : 0 }}
            transition={FADE_IN_TRANSITION}
          >
            <ErrorBoundary
              compact
              scope="settings-config"
              title="通用设置渲染失败"
              resetKey={`${section}:${settingsRevision}`}
            >
              <SettingsConfigView
                backend={backend}
                onOpenRuntime={() => selectSection('runtime')}
              />
            </ErrorBoundary>
          </motion.div>
        )}
        {visited.has('models') && (
          <motion.div
            className="settings-pane"
            role="region"
            aria-label={`${labelFor('models')}面板`}
            style={{ display: section === 'models' ? 'block' : 'none' }}
            initial={false}
            animate={{ opacity: section === 'models' ? 1 : 0 }}
            transition={FADE_IN_TRANSITION}
          >
            <ErrorBoundary
              compact
              scope="settings-models"
              title="模型与用量渲染失败"
              resetKey={`${section}:${settingsRevision}`}
            >
              <ModelUsageSettingsView
                backend={backend}
                active={section === 'models'}
                onOpenRuntime={() => selectSection('runtime')}
              />
            </ErrorBoundary>
          </motion.div>
        )}
        {visited.has('skills') && (
          <motion.div
            className="settings-pane is-skills"
            role="region"
            aria-label={`${labelFor('skills')}面板`}
            style={{ display: section === 'skills' ? 'block' : 'none' }}
            initial={false}
            animate={{ opacity: section === 'skills' ? 1 : 0 }}
            transition={FADE_IN_TRANSITION}
          >
            <ErrorBoundary
              compact
              scope="settings-skills"
              title="技能管理渲染失败"
              resetKey={`${section}:${settingsRevision}`}
            >
              <SkillsSettingsView
                backend={backend}
                onOpenRuntime={() => selectSection('runtime')}
                onSkillsChanged={onSkillsChanged}
                onAutoLoadChanged={notifySettingsChanged}
              />
            </ErrorBoundary>
          </motion.div>
        )}
        {visited.has('memory') && (
          <motion.div
            className="settings-pane"
            role="region"
            aria-label={`${labelFor('memory')}面板`}
            style={{ display: section === 'memory' ? 'block' : 'none' }}
            initial={false}
            animate={{ opacity: section === 'memory' ? 1 : 0 }}
            transition={FADE_IN_TRANSITION}
          >
            <ErrorBoundary
              compact
              scope="settings-memory"
              title="记忆管理渲染失败"
              resetKey={`${section}:${settingsRevision}`}
            >
              <MemorySettingsView backend={backend} />
            </ErrorBoundary>
          </motion.div>
        )}
        {visited.has('presets') && (
          <motion.div
            className="settings-pane"
            role="region"
            aria-label={`${labelFor('presets')}面板`}
            style={{ display: section === 'presets' ? 'block' : 'none' }}
            initial={false}
            animate={{ opacity: section === 'presets' ? 1 : 0 }}
            transition={FADE_IN_TRANSITION}
          >
            <ErrorBoundary
              compact
              scope="settings-presets"
              title="人格预设渲染失败"
              resetKey={`${section}:${settingsRevision}`}
            >
              <PresetsSettingsView
                backend={backend}
                onOpenRuntime={() => selectSection('runtime')}
              />
            </ErrorBoundary>
          </motion.div>
        )}
        {visited.has('runtime') && (
          <motion.div
            className="settings-pane"
            role="region"
            aria-label={`${labelFor('runtime')}面板`}
            style={{ display: section === 'runtime' ? 'block' : 'none' }}
            initial={false}
            animate={{ opacity: section === 'runtime' ? 1 : 0 }}
            transition={FADE_IN_TRANSITION}
          >
            <ErrorBoundary
              compact
              scope="settings-runtime"
              title="运行与维护渲染失败"
              resetKey={`${section}:${settingsRevision}`}
            >
              <SettingsRuntimeView backend={backend} active={section === 'runtime'} />
            </ErrorBoundary>
          </motion.div>
        )}
      </div>
    </div>
  );
}
