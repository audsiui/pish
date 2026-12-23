import { useActionState, useState } from 'react';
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
  const [error, submit, pending] = useActionState<string | null, FormData>(
    async (_previous, formData) => {
      const value = String(formData.get('token') ?? '').trim();
      if (!value) return '请输入访问密钥';
      try {
        await onLogin(value);
        return null;
      } catch (err) {
        return err instanceof Error ? err.message : String(err);
      }
    },
    null,
  );

  return (
    <Flex align="center" justify="center" className="login-screen">
      <Card
        className="login-card"
        style={{ width: '100%', maxWidth: 380, boxShadow: themeToken.boxShadowSecondary }}
        styles={{ body: { padding: 28 } }}
      >
        <Flex vertical gap={18}>
          <Flex vertical align="center" gap={10}>
            <BrandMark size={52} decorative />
            <Typography.Title level={1} className="login-title">
              pish
            </Typography.Title>
          </Flex>
          <form action={submit}>
            <Flex vertical gap={18}>
              <Input
                name="token"
                size="large"
                type="password"
                prefix={<LockOutlined aria-hidden="true" />}
                aria-label="访问密钥"
                aria-invalid={Boolean(error)}
                aria-describedby={error && !pending ? 'login-error' : undefined}
                placeholder="访问密钥"
                value={token}
                onChange={(event) => setToken(event.target.value)}
                disabled={pending}
                autoFocus
                autoComplete="current-password"
              />
              {error && !pending && (
                <div id="login-error" role="alert">
                  <Alert type="error" showIcon title={error} />
                </div>
              )}
              <Button block type="primary" size="large" htmlType="submit" loading={pending}>
                登录
              </Button>
            </Flex>
          </form>
        </Flex>
      </Card>
    </Flex>
  );
}
