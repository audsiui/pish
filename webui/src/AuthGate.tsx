import { Button } from 'antd';
import { CloseCircleOutlined, ReloadOutlined } from '@ant-design/icons';
import { LoginView } from './LoginView';
import { UiEmptyState, UiLoadingState } from './UiPrimitives';
import type { AppAuthState } from './types';

export function AuthGate({
  authState,
  onLogin,
  onRetryConnect,
}: {
  authState: AppAuthState;
  onLogin: (token: string) => Promise<void>;
  onRetryConnect: () => void;
}) {
  if (authState === 'checking') {
    return (
      <div className="login-screen">
        <div className="center-state">
          <UiLoadingState title="正在连接…" />
        </div>
      </div>
    );
  }
  if (authState === 'unavailable') {
    return (
      <div className="login-screen">
        <div className="center-state">
          <UiEmptyState
            tone="danger"
            icon={<CloseCircleOutlined />}
            title="无法连接服务器"
            description="网络异常或服务暂不可用，正在自动重试连接。"
            actions={
              <Button
                type="primary"
                icon={<ReloadOutlined />}
                onClick={onRetryConnect}
              >
                重试
              </Button>
            }
          />
        </div>
      </div>
    );
  }
  if (authState === 'login') {
    return <LoginView onLogin={onLogin} />;
  }
  return null;
}
