import '@/design/tokens.css';
import { StrictMode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { homieBridge, isTauriRuntime } from '@/bridge/client';

type HomieWindowKind = 'pet' | 'pet-tray' | 'pet-bubble' | 'panel';

declare global {
  interface Window {
    __HOMIE_BOOT_STATE__?: 'loading' | 'mounted' | 'failed';
  }
}

const BOOTSTRAP_RETRY_DELAYS_MS = [250, 600, 1200] as const;

function parseWindowKind(raw: string | null): HomieWindowKind {
  if (raw === 'pet' || raw === 'pet-tray' || raw === 'pet-bubble') {
    return raw;
  }
  return 'panel';
}

async function resolveWindowKind(): Promise<HomieWindowKind> {
  if (isTauriRuntime()) {
    const { getCurrentWebviewWindow } = await import('@tauri-apps/api/webviewWindow');
    return parseWindowKind(getCurrentWebviewWindow().label);
  }
  return parseWindowKind(new URLSearchParams(window.location.search).get('window'));
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

async function mountSurface(root: Root, kind: HomieWindowKind): Promise<void> {
  if (kind === 'pet') {
    const { PetSurface } = await import('@/surfaces/pet/PetSurface');
    root.render(
      <StrictMode>
        <PetSurface />
      </StrictMode>,
    );
    return;
  }

  if (kind === 'pet-tray') {
    const { PetTraySurface } = await import('@/surfaces/pet/PetTraySurface');
    root.render(
      <StrictMode>
        <PetTraySurface />
      </StrictMode>,
    );
    return;
  }

  if (kind === 'pet-bubble') {
    const { PetBubbleSurface } = await import('@/surfaces/pet/PetBubbleSurface');
    root.render(
      <StrictMode>
        <PetBubbleSurface />
      </StrictMode>,
    );
    return;
  }

  const [{ PanelSurface }, { ErrorBoundary }] = await Promise.all([
    import('@/surfaces/panel/PanelSurface'),
    import('@/design/ErrorBoundary'),
  ]);
  root.render(
    <StrictMode>
      <ErrorBoundary scope="surface">
        <PanelSurface />
      </ErrorBoundary>
    </StrictMode>,
  );
}

function renderBootstrapRecovery(root: Root, err: unknown) {
  const detail = err instanceof Error ? err.message : String(err);
  root.render(
    <div className="flex h-full w-full items-center justify-center bg-canvas p-6 text-primary">
      <div className="w-full max-w-sm space-y-3 rounded-lg bg-floating p-5 text-center shadow-popover">
        <p className="text-sm font-semibold text-primary">主面板未能完成加载</p>
        <p className="break-words text-xs leading-relaxed text-muted">{detail}</p>
        <button
          type="button"
          onClick={() => window.location.reload()}
          className="homie-tactile-accent inline-flex cursor-pointer items-center justify-center rounded-pill px-4 py-1.5 text-xs font-medium text-accent-fg outline-none"
        >
          重新加载
        </button>
      </div>
    </div>,
  );
}

// Recover cleanly when a dynamic chunk becomes stale across Vite dev rebuilds.
window.addEventListener('vite:preloadError', (ev) => {
  ev.preventDefault();
  window.location.reload();
});

let activeWindowKind: HomieWindowKind = 'panel';

window.addEventListener('error', (ev) => {
  const err = ev.error;
  const message =
    err instanceof Error
      ? err.message
      : typeof ev.message === 'string' && ev.message.length > 0
        ? ev.message
        : 'Uncaught window error';
  const detail =
    err instanceof Error && err.stack
      ? err.stack.split('\n').slice(0, 3).join(' | ')
      : ev.filename
        ? `${ev.filename}:${ev.lineno}:${ev.colno}`
        : null;
  void homieBridge.reportClientError({
    surface: activeWindowKind,
    kind: 'window_error',
    message,
    detail,
  });
});

window.addEventListener('unhandledrejection', (ev) => {
  const reason = ev.reason;
  const message =
    reason instanceof Error
      ? reason.message
      : typeof reason === 'string'
        ? reason
        : 'Unhandled promise rejection';
  const detail =
    reason instanceof Error && reason.stack
      ? reason.stack.split('\n').slice(0, 3).join(' | ')
      : null;
  void homieBridge.reportClientError({
    surface: activeWindowKind,
    kind: 'unhandled_rejection',
    message,
    detail,
  });
});

async function bootstrap() {
  window.__HOMIE_BOOT_STATE__ = 'loading';
  const rootEl = document.getElementById('root');
  if (!rootEl) {
    throw new Error('Homie SPA root element #root is missing');
  }

  const root = createRoot(rootEl);
  let lastError: unknown;

  for (let attempt = 0; attempt <= BOOTSTRAP_RETRY_DELAYS_MS.length; attempt += 1) {
    try {
      const kind = await resolveWindowKind();
      activeWindowKind = kind;
      await mountSurface(root, kind);
      window.__HOMIE_BOOT_STATE__ = 'mounted';
      try {
        sessionStorage.removeItem('homie_panel_auto_reload');
      } catch {
        // Ignore restricted storage contexts.
      }
      return;
    } catch (err) {
      lastError = err;
      console.error(`[homie] bootstrap attempt ${attempt + 1} failed:`, err);
      const delay = BOOTSTRAP_RETRY_DELAYS_MS[attempt];
      if (delay !== undefined) {
        await sleep(delay);
      }
    }
  }

  window.__HOMIE_BOOT_STATE__ = 'failed';
  renderBootstrapRecovery(root, lastError);
}

void bootstrap();
