import { useState } from 'react';
import { Alert, Button, Card, Flex, Input, Typography, theme } from 'antd';
import { LockOutlined } from '@ant-design/icons';
import { BrandMark } from './BrandMark';

export function LoginView({
  onLogin,
}: {
  onLogin: (token: string) => Promise<void>;
}) {
  const { token: themeToken } = theme.useToken();
  const [token, setToken] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async () => {
    const value = token.trim();
    if (!value) {
      setError('请输入访问密钥');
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
    <Flex align="center" justify="center" className="login-screen">
      <Card
        className="login-card"
        style={{ width: '100%', maxWidth: 380, boxShadow: themeToken.boxShadowSecondary }}
        styles={{ body: { padding: 28 } }}
      >
        <Flex vertical gap={18}>
          <Flex vertical align="center" gap={10}>
            <BrandMark size={52} />
            <Typography.Title level={3} style={{ margin: 0 }}>
              pish
            </Typography.Title>
          </Flex>
          <Input
            size="large"
            type="password"
            prefix={<LockOutlined />}
            placeholder="访问密钥"
            value={token}
            onChange={(event) => setToken(event.target.value)}
            onPressEnter={() => void submit()}
            autoFocus
            autoComplete="current-password"
          />
          {error && <Alert type="error" showIcon title={error} />}
          <Button block type="primary" size="large" loading={busy} onClick={() => void submit()}>
            登录
          </Button>
        </Flex>
      </Card>
    </Flex>
  );
}
