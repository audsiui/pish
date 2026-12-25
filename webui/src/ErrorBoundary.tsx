import { Component, type ErrorInfo, type ReactNode } from 'react';
import { Alert, Button, Result, Space } from 'antd';
import { ReloadOutlined } from '@ant-design/icons';

interface ErrorBoundaryProps {
  children: ReactNode;
  title?: string;
  description?: string;
  scope?: string;
  compact?: boolean;
  resetKey?: unknown;
  onReset?: () => void;
  onClose?: () => void;
  closeLabel?: string;
}

interface ErrorBoundaryState {
  error: Error | null;
  resetKey: unknown;
}

function normalizeError(error: unknown): Error {
  if (error instanceof Error) return error;
  if (typeof error === 'string' && error.length > 0) return new Error(error);
  return new Error('未知界面错误');
}

export class ErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  state: ErrorBoundaryState = { error: null, resetKey: this.props.resetKey };

  static getDerivedStateFromError(error: unknown): Partial<ErrorBoundaryState> {
    return { error: normalizeError(error) };
  }

  static getDerivedStateFromProps(
    props: ErrorBoundaryProps,
    state: ErrorBoundaryState,
  ): Partial<ErrorBoundaryState> | null {
    if (props.resetKey !== state.resetKey) {
      return { error: null, resetKey: props.resetKey };
    }
    return null;
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error(`[${this.props.scope ?? 'webui'}] UI render error`, error, info.componentStack);
  }

  private handleRetry = () => {
    this.setState({ error: null });
    this.props.onReset?.();
  };

  private handleClose = () => {
    this.setState({ error: null });
    this.props.onClose?.();
  };

  private handleReload = () => {
    window.location.reload();
  };

  render() {
    const { error } = this.state;
    if (!error) return this.props.children;

    const {
      title = '页面遇到异常',
      description = '界面渲染出现未捕获错误，请重试；若问题持续，可刷新页面。',
      compact = false,
    } = this.props;
    const detail = error.message && error.message !== description ? error.message : '';

    if (compact) {
      const shortDetail = detail.length > 120 ? `${detail.slice(0, 120)}…` : detail;
      return (
        <Alert
          type="error"
          showIcon
          role="alert"
          title={title}
          description={
            detail ? (
              <span title={detail} style={{ overflowWrap: 'anywhere' }}>
                {description}（{shortDetail}）
              </span>
            ) : (
              description
            )
          }
          action={
            <Space size={4}>
              <Button size="small" icon={<ReloadOutlined />} onClick={this.handleRetry}>
                重试
              </Button>
              {this.props.onClose && (
                <Button size="small" type="link" onClick={this.handleClose}>
                  {this.props.closeLabel ?? '关闭'}
                </Button>
              )}
            </Space>
          }
        />
      );
    }

    return (
      <div className="login-screen" role="alert">
        <div className="center-state">
          <Result
            status="error"
            title={title}
            subTitle={
              <div>
                <div>{description}</div>
                {detail && (
                  <details className="error-boundary-details">
                    <summary>查看错误详情</summary>
                    <pre>{detail}</pre>
                  </details>
                )}
              </div>
            }
            extra={[
              <Button
                key="retry"
                type="primary"
                icon={<ReloadOutlined />}
                onClick={this.handleRetry}
              >
                重试
              </Button>,
              <Button key="reload" onClick={this.handleReload}>
                刷新页面
              </Button>,
            ]}
          />
        </div>
      </div>
    );
  }
}
