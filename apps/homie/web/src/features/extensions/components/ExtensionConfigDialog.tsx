import type { ExtensionItem } from '@/bridge/generated';
import { Dialog } from '@/design/primitives';
import { ExtensionConfigForm } from '@/features/extensions/components/ExtensionConfigForm';
import { resolveExtensionName } from '@/features/extensions/views/registry';

export interface ExtensionConfigDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  extension: ExtensionItem | null;
  description?: string;
  onSaved?: () => void;
}

/**
 * Shared modal wrapper around `ExtensionConfigForm`, used symmetrically by `ExtensionPageShell`
 * and `ExtensionsHubView` so schema-driven extension config dialogs stay uniform everywhere.
 */
export function ExtensionConfigDialog({
  open,
  onOpenChange,
  extension,
  description = '保存后立即热更新至云端主机',
  onSaved,
}: ExtensionConfigDialogProps) {
  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title={extension ? `扩展配置 · ${resolveExtensionName(extension)}` : '扩展配置'}
      description={extension ? description : undefined}
    >
      {extension ? (
        <ExtensionConfigForm
          extensionId={extension.id}
          onSaved={() => {
            onOpenChange(false);
            onSaved?.();
          }}
        />
      ) : null}
    </Dialog>
  );
}
