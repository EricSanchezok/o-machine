import { Toaster } from 'sonner';

export function HomieToaster() {
  return (
    <Toaster
      position="bottom-center"
      toastOptions={{
        classNames: {
          toast: 'rounded-pill bg-floating text-primary shadow-popover border-0 px-4 py-2 text-xs',
          description: 'text-muted',
        },
      }}
    />
  );
}
