import { Toaster } from 'sonner';

export function HomieToaster() {
  return (
    <Toaster
      position="bottom-center"
      toastOptions={{
        classNames: {
          toast: 'rounded-pill bg-floating text-primary shadow-popover border-0 px-4 py-2 text-xs',
          description: 'text-muted',
          actionButton:
            'rounded-pill bg-accent-wash text-accent font-medium px-2.5 py-1 text-2xs transition-colors hover:bg-accent/20 cursor-pointer',
        },
      }}
    />
  );
}
