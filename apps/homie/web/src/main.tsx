import '@/design/tokens.css';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { isTauriRuntime } from '@/bridge/client';

type HomieWindowKind = 'pet' | 'pet-tray' | 'pet-bubble' | 'panel';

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

  const { PanelSurface } = await import('@/surfaces/panel/PanelSurface');
  root.render(
    <StrictMode>
      <PanelSurface />
    </StrictMode>,
  );
}

void bootstrap();
