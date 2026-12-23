import { memo } from 'react';
import { CloudUploadOutlined } from '@ant-design/icons';

/** Entry animation is CSS-driven (see chat-drop-overlay keyframes). */
export const ChatDropOverlay = memo(function ChatDropOverlay() {
  return (
    <div className="chat-drop-overlay" aria-hidden="true">
      <div className="chat-drop-frame">
        <span className="chat-drop-icon">
          <CloudUploadOutlined />
        </span>
        <span className="chat-drop-title">松开以添加图片或文件</span>
        <span className="chat-drop-sub">按 Esc 取消</span>
      </div>
    </div>
  );
});

