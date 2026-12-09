import '@/design/tokens.css';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { isTauriRuntime } from '@/bridge/client';

type HomieWindowKind = 'pet' | 'panel';

async function resolveWindowKind(): Promise<HomieWindowKind> {
  if (isTauriRuntime()) {
    const { getCurrentWebviewWindow } = await import('@tauri-apps/api/webviewWindow');
    return getCurrentWebviewWindow().label === 'pet' ? 'pet' : 'panel';
  }
  const param = new URLSearchParams(window.location.search).get('window');
  return param === 'pet' ? 'pet' : 'panel';
}

async function bootstrap() {
  const rootEl = document.getElementById('root');
  if (!rootEl) {
    throw new Error('Homie SPA root element #root is missing');
  }

  const kind = await resolveWindowKind();
  const root = createRoot(rootEl);

  if (kind === 'pet') {
    const { PetSurface } = await import('@/surfaces/pet/PetSurface');
    root.render(
      <StrictMode>
        <PetSurface />
      </StrictMode>,
    );
    return;
  }

  const { PanelSurface } = await import('@/surfaces/panel/PanelSurface');
  root.render(
    <StrictMode>
      <PanelSurface />
    </StrictMode>,
  );
}

void bootstrap();
