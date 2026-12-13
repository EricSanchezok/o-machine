import { useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { FolderOpenIcon, PlusIcon, ServerIcon } from '@/design/icons';
import { Button, IconButton, MenuItem, Popover } from '@/design/primitives';
import {
  type LocalProjectPickResult,
  pickAndCreateLocalProject,
  type WorkspaceNodeInfo,
  type WorkspaceProject,
} from '@/features/workspace/projects';

export interface AddProjectTriggerProps {
  variant: 'icon' | 'button';
  nodes: readonly WorkspaceNodeInfo[];
  existingProjects: readonly WorkspaceProject[];
  onLocalPicked: (result: LocalProjectPickResult) => void;
  onOpenRemoteDialog: () => void;
}

/**
 * Shared project-creation trigger consumed identically by `BotSidebar` and `WorkspaceExtensionView`:
 * - Local-only node: clicks straight into the native OS folder picker (1-step create).
 * - Local + cloud nodes: opens a compact 2-item menu (native local folder picker vs. cloud path).
 * - Cloud-only node: opens a compact 2-item menu (cloud path vs. quick jump to enable local workspace).
 */
export function AddProjectTrigger({
  variant,
  nodes,
  existingProjects,
  onLocalPicked,
  onOpenRemoteDialog,
}: AddProjectTriggerProps) {
  const localRootDir = useHomieStore((s) => s.workspace.rootDir);
  const setActiveTab = useHomieStore((s) => s.setActiveTab);

  const [menuOpen, setMenuOpen] = useState(false);
  const [picking, setPicking] = useState(false);

  const localNode = nodes.find((n) => n.isLocal) ?? null;
  const remoteNodes = nodes.filter((n) => !n.isLocal);

  if (nodes.length === 0) return null;

  async function handlePickLocalFolder() {
    if (!localNode || picking) return;
    setMenuOpen(false);
    setPicking(true);
    try {
      const result = await pickAndCreateLocalProject(
        localNode,
        existingProjects,
        localRootDir ?? undefined,
      );
      if (!result) return;
      toast.success(result.created ? `已添加项目 ${result.name}` : `项目 ${result.name} 已存在`);
      onLocalPicked(result);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setPicking(false);
    }
  }

  // Local-only fast path: zero intermediate menu or dialog — pops native OS Finder immediately.
  if (localNode && remoteNodes.length === 0) {
    if (variant === 'icon') {
      return (
        <IconButton
          label="添加项目"
          tooltipSide="bottom"
          disabled={picking}
          onClick={() => void handlePickLocalFolder()}
          className="h-7 w-7"
        >
          <FolderOpenIcon className="h-3.5 w-3.5" />
        </IconButton>
      );
    }
    return (
      <Button
        size="sm"
        variant="soft"
        disabled={picking}
        onClick={() => void handlePickLocalFolder()}
      >
        <PlusIcon className="h-3.5 w-3.5" />
        <span>添加项目</span>
      </Button>
    );
  }

  const triggerNode =
    variant === 'icon' ? (
      <IconButton label="添加项目" tooltipSide="bottom" disabled={picking} className="h-7 w-7">
        <FolderOpenIcon className="h-3.5 w-3.5" />
      </IconButton>
    ) : (
      <Button size="sm" variant="soft" disabled={picking}>
        <PlusIcon className="h-3.5 w-3.5" />
        <span>添加项目</span>
      </Button>
    );

  return (
    <Popover
      open={menuOpen}
      onOpenChange={setMenuOpen}
      side="bottom"
      align={variant === 'icon' ? 'start' : 'end'}
      trigger={triggerNode}
      className="w-48 p-1"
    >
      <div className="space-y-0.5">
        {localNode ? (
          <MenuItem
            icon={<FolderOpenIcon className="h-3.5 w-3.5" />}
            onClick={() => void handlePickLocalFolder()}
          >
            选择本机文件夹…
          </MenuItem>
        ) : (
          <MenuItem
            icon={<FolderOpenIcon className="h-3.5 w-3.5" />}
            onClick={() => {
              setMenuOpen(false);
              setActiveTab('ext:workspace');
            }}
          >
            启用本机工作区…
          </MenuItem>
        )}

        <MenuItem
          icon={<ServerIcon className="h-3.5 w-3.5" />}
          onClick={() => {
            setMenuOpen(false);
            onOpenRemoteDialog();
          }}
        >
          添加云端目录…
        </MenuItem>
      </div>
    </Popover>
  );
}
