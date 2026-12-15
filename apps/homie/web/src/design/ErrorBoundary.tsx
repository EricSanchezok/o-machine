import { Component, type ErrorInfo, type ReactNode } from 'react';
import { homieBridge } from '@/bridge/client';
import { WarningIcon } from '@/design/icons';
import { Button } from '@/design/primitives';

export interface ErrorBoundaryProps {
  children: ReactNode;
  /** Optional key that resets captured error state whenever the active view/tab changes. */
  resetKey?: string;
  /** Optional fallback navigation action (e.g. return to Chat tab). */
  onFallbackAction?: () => void;
  fallbackActionLabel?: string;
  /** `surface` fills the whole window with `bg-canvas` so crashes never expose bare glass. */
  scope?: 'surface' | 'view';
}

interface ErrorBoundaryState {
  error: Error | null;
}

/**
 * Tokenized React error boundary preventing uncaught render or lazy-chunk errors from unmounting
 * `#root` into a blank transparent window.
 */
export class ErrorBoundary extends Component<ErrorBoundaryProps, ErrorBoundaryState> {
  override state: ErrorBoundaryState = { error: null };

  static getDerivedStateFromError(error: Error): ErrorBoundaryState {
    return { error };
  }

  override componentDidCatch(error: Error, info: ErrorInfo) {
    console.error('[homie] UI boundary caught render error:', error, info.componentStack);
    const detail = info.componentStack
      ? info.componentStack
          .split('\n')
          .map((line) => line.trim())
          .filter(Boolean)
          .slice(0, 4)
          .join(' <- ')
      : (error.stack?.split('\n').slice(0, 3).join(' | ') ?? null);
    void homieBridge.reportClientError({
      surface: 'panel',
      kind: 'error_boundary',
      message: error.message || 'React render error',
      detail,
    });
  }

  override componentDidUpdate(prevProps: ErrorBoundaryProps) {
    if (this.state.error && prevProps.resetKey !== this.props.resetKey) {
      this.setState({ error: null });
    }
  }

  private handleRetry = () => {
    this.setState({ error: null });
  };

  private handleReload = () => {
    window.location.reload();
  };

  override render() {
    const { error } = this.state;
    if (!error) {
      return this.props.children;
    }

    const { scope = 'view', onFallbackAction, fallbackActionLabel } = this.props;
    const message = error.message?.trim() || '发生了未知渲染异常';

    return (
      <div
        className={
          scope === 'surface'
            ? 'flex h-full w-full items-center justify-center bg-canvas p-6 text-primary'
            : 'flex h-full w-full items-center justify-center p-6 text-primary'
        }
      >
        <div className="w-full max-w-sm space-y-4 rounded-lg bg-floating p-5 text-center shadow-popover">
          <div className="mx-auto flex h-10 w-10 items-center justify-center rounded-pill bg-err-wash text-err">
            <WarningIcon className="h-5 w-5" />
          </div>
          <div className="space-y-1">
            <p className="text-sm font-semibold text-primary">界面加载出现异常</p>
            <p className="break-words text-xs leading-relaxed text-muted">{message}</p>
          </div>
          <div className="flex flex-wrap items-center justify-center gap-2 pt-1">
            <Button size="sm" variant="primary" onClick={this.handleRetry}>
              重试渲染
            </Button>
            {onFallbackAction && fallbackActionLabel ? (
              <Button
                size="sm"
                variant="soft"
                onClick={() => {
                  this.setState({ error: null });
                  onFallbackAction();
                }}
              >
                {fallbackActionLabel}
              </Button>
            ) : null}
            <Button size="sm" variant="ghost" onClick={this.handleReload}>
              刷新页面
            </Button>
          </div>
        </div>
      </div>
    );
  }
}
