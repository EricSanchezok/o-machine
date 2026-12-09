import { Toaster } from 'sonner';

export function HomieToaster() {
  return (
    <Toaster
      position="bottom-right"
      toastOptions={{
        classNames: {
          toast:
            'rounded-md border border-border-subtle bg-elevated text-primary shadow-panel text-xs',
          description: 'text-muted',
        },
      }}
    />
  );
}
