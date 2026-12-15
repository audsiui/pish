import { useState } from 'react';
import { Alert, Avatar, Button, Card, Flex, Input, Tag, Typography, theme } from 'antd';
import {
  ApiOutlined,
  ClusterOutlined,
  LockOutlined,
  SafetyCertificateOutlined,
} from '@ant-design/icons';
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
    <Flex align="center" justify="center" className="login-screen">
      <Card
        className="login-card"
        style={{ width: '100%', maxWidth: 440, boxShadow: themeToken.boxShadowSecondary }}
        styles={{ body: { padding: 28 } }}
      >
        <Flex vertical gap={16}>
          <Flex align="center" gap={12}>
            <Avatar
              shape="square"
              size={54}
              icon={<BrandMark size={36} />}
              style={{
                background: themeToken.colorPrimaryBg,
                borderRadius: themeToken.borderRadiusLG,
                flex: 'none',
              }}
            />
            <Flex vertical gap={2} style={{ minWidth: 0 }}>
              <Typography.Text
                type="secondary"
                style={{ fontSize: 11, fontWeight: 600, letterSpacing: '0.04em', textTransform: 'uppercase' }}
              >
                pish · 本地 AI agent
              </Typography.Text>
              <Typography.Title level={3} style={{ margin: 0 }}>
                登录 pish WebUI
              </Typography.Title>
            </Flex>
          </Flex>
          <Flex wrap="wrap" gap={6}>
            <Tag icon={<ApiOutlined />} variant="filled" style={{ margin: 0 }}>
              本地 WebSocket
            </Tag>
            <Tag icon={<SafetyCertificateOutlined />} variant="filled" style={{ margin: 0 }}>
              会话隔离
            </Tag>
            <Tag icon={<ClusterOutlined />} variant="filled" style={{ margin: 0 }}>
              共享技能与记忆
            </Tag>
          </Flex>
          <Typography.Paragraph type="secondary" style={{ margin: 0, fontSize: 13, lineHeight: 1.65 }}>
            输入本地 WebUI token。token 默认保存在{' '}
            <Typography.Text code>~/.pish/webui.token</Typography.Text>，也可以用{' '}
            <Typography.Text code>pish config set webui.token &lt;token&gt;</Typography.Text>{' '}
            指定。
          </Typography.Paragraph>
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
          {error && <Alert type="error" showIcon title={error} />}
          <Button block type="primary" size="large" loading={busy} onClick={() => void submit()}>
            登录
          </Button>
          <Typography.Text type="secondary" style={{ fontSize: 11.5, textAlign: 'center' }}>
            WebUI 会话独立于 Telegram，共享技能与记忆
          </Typography.Text>
        </Flex>
      </Card>
    </Flex>
  );
}
