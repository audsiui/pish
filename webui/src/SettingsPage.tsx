import { useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { Typography } from 'antd';
import {
  DatabaseOutlined,
  IdcardOutlined,
  SettingOutlined,
  ToolOutlined,
} from '@ant-design/icons';
import type { GatewayBackend } from './gatewayBackend';
import { SettingsConfigView } from './SettingsConfigView';
import { SettingsRuntimeView } from './SettingsRuntimeView';
import { MemorySettingsView } from './MemorySettingsView';
import { PresetsSettingsView } from './PresetsSettingsView';

type SettingsSection = 'config' | 'memory' | 'presets' | 'runtime';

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

export function SettingsPage({ backend }: { backend: GatewayBackend }) {
  const [section, setSection] = useState<SettingsSection>('config');
  const mainRef = useRef<HTMLDivElement | null>(null);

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
          <button
            key={item.key}
            type="button"
            className={`settings-rail-item${section === item.key ? ' is-active' : ''}`}
            aria-current={section === item.key ? 'page' : undefined}
            onClick={() => setSection(item.key)}
          >
            <span className="settings-rail-icon">{item.icon}</span>
            <span className="settings-rail-text">
              <span className="settings-rail-label">{item.label}</span>
              <span className="settings-rail-hint">{item.hint}</span>
            </span>
          </button>
        ))}
      </nav>

      <div className="settings-main" ref={mainRef}>
        <div className="settings-pane" hidden={section !== 'config'}>
          <SettingsConfigView backend={backend} onOpenRuntime={() => setSection('runtime')} />
        </div>
        <div className="settings-pane" hidden={section !== 'memory'}>
          <MemorySettingsView backend={backend} />
        </div>
        <div className="settings-pane" hidden={section !== 'presets'}>
          <PresetsSettingsView backend={backend} onOpenRuntime={() => setSection('runtime')} />
        </div>
        <div className="settings-pane" hidden={section !== 'runtime'}>
          <SettingsRuntimeView backend={backend} />
        </div>
      </div>
    </div>
  );
}
