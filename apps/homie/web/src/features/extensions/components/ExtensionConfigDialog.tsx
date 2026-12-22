import type { ExtensionItem } from '@/bridge/generated';
import { Dialog } from '@/design/primitives';
import { ExtensionConfigForm } from '@/features/extensions/components/ExtensionConfigForm';
import { resolveExtensionName } from '@/features/extensions/views/registry';
import { SpeechSetup } from '@/features/extensions/views/speech/SpeechSetup';
import { supportsSpeechSetup } from '@/features/extensions/views/speech/settings';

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
  const speech = extension && supportsSpeechSetup(extension);
  function saved() {
    onOpenChange(false);
    onSaved?.();
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title={extension ? `扩展配置 · ${resolveExtensionName(extension)}` : '扩展配置'}
      description={
        speech ? '音色和语速会同步到使用此服务的所有设备' : extension ? description : undefined
      }
    >
      {extension &&
        (speech ? (
          <SpeechSetup key={extension.id} extension={extension} onSaved={saved} />
        ) : (
          <ExtensionConfigForm extensionId={extension.id} onSaved={saved} />
        ))}
    </Dialog>
  );
}
