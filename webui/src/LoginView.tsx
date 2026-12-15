import { useState } from 'react';
import { Button, Input } from 'antd';
import { LockOutlined } from '@ant-design/icons';
import { BrandMark } from './BrandMark';

export function LoginView({
  onLogin,
}: {
  onLogin: (token: string) => Promise<void>;
}) {
  const [token, setToken] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async () => {
    const value = token.trim();
    if (!value) {
      setError('请输入 WebUI token');
      return;
    }
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      await onLogin(value);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="login-screen">
      <div className="login-card">
        <BrandMark size={56} />
        <h1 className="login-title">登录 pish WebUI</h1>
        <p className="login-desc">
          输入本地 WebUI token。token 默认保存在{' '}
          <code>~/.pish/webui.token</code>，也可以用{' '}
          <code>pish config set webui.token &lt;token&gt;</code> 指定。
        </p>
        <Input
          size="large"
          type="password"
          prefix={<LockOutlined />}
          placeholder="粘贴 WebUI token"
          value={token}
          onChange={(event) => setToken(event.target.value)}
          onPressEnter={() => void submit()}
          autoFocus
          autoComplete="current-password"
        />
        {error && <div className="login-error">{error}</div>}
        <Button
          block
          type="primary"
          size="large"
          loading={busy}
          onClick={() => void submit()}
        >
          登录
        </Button>
        <div className="login-foot">WebUI 会话独立于 Telegram，共享技能与记忆</div>
      </div>
    </div>
  );
}
