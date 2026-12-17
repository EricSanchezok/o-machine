import { type FormEvent, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import { CloseIcon, FolderIcon, PlusIcon, TrashIcon } from '@/design/icons';
import {
  Button,
  ConfirmDialog,
  Dialog,
  DirectoryField,
  Input,
  Select,
  Switch,
} from '@/design/primitives';
import {
  deriveWorkspaceId,
  removeWorkspaceProject,
  upsertWorkspaceProject,
  type WorkspaceNodeInfo,
  type WorkspaceProject,
} from '@/features/workspace/projects';

export interface ProjectDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  nodes: readonly WorkspaceNodeInfo[];
  existingProjects: readonly WorkspaceProject[];
  editing: WorkspaceProject | null;
  /** When creating a new project from `添加云端目录…`, scope choices strictly to remote nodes. */
  remoteOnly?: boolean;
  onSaved: (saved: { node: string; workspaceId: string }) => void;
  onRemoved?: (removed: { node: string; workspaceId: string }) => void;
}

/**
 * Shared modal for editing an existing `workspace@1.0` logical project (`root` + `extra_dirs`)
 * or adding a remote/cloud workspace directory. Local directories always use the native OS
 * folder picker (`DirectoryField` / `homieBridge.pickDirectory`).
 */
export function ProjectDialog({
  open,
  onOpenChange,
  nodes,
  existingProjects,
  editing,
  remoteOnly = false,
  onSaved,
  onRemoved,
}: ProjectDialogProps) {
  const [selectedNode, setSelectedNode] = useState('');
  const [name, setName] = useState('');
  const [root, setRoot] = useState('');
  const [extraDirs, setExtraDirs] = useState<string[]>([]);
  const [extraDraft, setExtraDraft] = useState('');
  const [createIfMissing, setCreateIfMissing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [confirmRemove, setConfirmRemove] = useState(false);
  const [removing, setRemoving] = useState(false);

  const selectableNodes = useMemo(
    () => (remoteOnly && !editing ? nodes.filter((n) => !n.isLocal) : nodes),
    [editing, nodes, remoteOnly],
  );

  const selectableNodesRef = useRef(selectableNodes);
  selectableNodesRef.current = selectableNodes;
  const editingRef = useRef(editing);
  editingRef.current = editing;
  const editingKey = editing ? `${editing.node}::${editing.workspaceId}` : null;

  // Reset form strictly when opening or changing target project so background `selectableNodes`
  // or `editing` object refreshes never wipe operator input.
  useEffect(() => {
    if (!open) return;
    const target = editingKey !== null ? editingRef.current : null;
    if (target) {
      setSelectedNode(target.node);
      setName(target.name);
      setRoot(target.root);
      setExtraDirs(target.extraDirs);
      setExtraDraft('');
      setCreateIfMissing(false);
    } else {
      setSelectedNode(selectableNodesRef.current[0]?.namespace ?? '');
      setName('');
      setRoot('');
      setExtraDirs([]);
      setExtraDraft('');
      setCreateIfMissing(false);
    }
    setConfirmRemove(false);
  }, [editingKey, open]);

  // Populate initial node lazily if `selectableNodes` arrives after the dialog opens.
  useEffect(() => {
    if (!open || editing || selectedNode) return;
    const first = selectableNodes[0]?.namespace;
    if (first) {
      setSelectedNode(first);
    }
  }, [editing, open, selectableNodes, selectedNode]);

  const activeNode = useMemo(
    () => selectableNodes.find((n) => n.namespace === selectedNode) ?? null,
    [selectableNodes, selectedNode],
  );
  const isLocalNode = editing ? editing.isLocal : Boolean(activeNode?.isLocal);
  const isDefaultWorkspace = Boolean(editing?.isDefault);

  function handleLocalRootPicked(picked: string) {
    setRoot(picked);
    if (!name.trim()) {
      const base = picked.split(/[\\/]/).filter(Boolean).at(-1);
      if (base) setName(base);
    }
  }

  async function handlePickExtraDir() {
    try {
      const picked = await homieBridge.pickDirectory({
        title: '选择附加目录',
        defaultPath: root.trim() || undefined,
      });
      if (!picked) return;
      if (picked === root.trim() || extraDirs.includes(picked)) return;
      setExtraDirs((prev) => [...prev, picked]);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  function handleAddExtraDraft() {
    const trimmed = extraDraft.trim();
    if (!trimmed) return;
    if (trimmed !== root.trim() && !extraDirs.includes(trimmed)) {
      setExtraDirs((prev) => [...prev, trimmed]);
    }
    setExtraDraft('');
  }

  async function handleSubmit(ev: FormEvent) {
    ev.preventDefault();
    if (saving || !selectedNode) return;
    const trimmedRoot = root.trim();
    if (!isDefaultWorkspace && !trimmedRoot) {
      toast.error('请先选择或填写主目录');
      return;
    }

    const existingIdsOnNode = new Set(
      existingProjects.filter((p) => p.node === selectedNode).map((p) => p.workspaceId),
    );
    const workspaceId = editing
      ? editing.workspaceId
      : deriveWorkspaceId(name, trimmedRoot, existingIdsOnNode);

    setSaving(true);
    try {
      await upsertWorkspaceProject({
        node: selectedNode,
        workspaceId,
        name: name.trim() || undefined,
        root: isDefaultWorkspace ? undefined : trimmedRoot,
        extraDirs,
        createIfMissing: !isLocalNode && createIfMissing,
      });
      toast.success(editing ? '项目已更新' : '项目已添加');
      onOpenChange(false);
      onSaved({ node: selectedNode, workspaceId });
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSaving(false);
    }
  }

  async function handleConfirmRemove() {
    if (!editing || removing) return;
    setRemoving(true);
    try {
      await removeWorkspaceProject(editing.node, editing.workspaceId, true);
      toast.success(`已移除项目 ${editing.name}`);
      setConfirmRemove(false);
      onOpenChange(false);
      onRemoved?.({ node: editing.node, workspaceId: editing.workspaceId });
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setRemoving(false);
    }
  }

  const nodeOptions = useMemo(
    () =>
      selectableNodes.map((n) => ({
        value: n.namespace,
        label: n.isLocal ? `本机 (${n.namespace})` : `${n.label} (${n.namespace})`,
      })),
    [selectableNodes],
  );

  return (
    <>
      <Dialog
        open={open}
        onOpenChange={onOpenChange}
        title={editing ? '编辑项目' : remoteOnly ? '添加云端目录' : '添加项目'}
        footer={
          <div className="flex w-full items-center justify-between gap-2">
            <div>
              {editing && !editing.isDefault ? (
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  disabled={saving || removing}
                  onClick={() => setConfirmRemove(true)}
                  className="text-err hover:bg-err-wash hover:text-err"
                >
                  <TrashIcon className="h-3.5 w-3.5" />
                  <span>移除项目</span>
                </Button>
              ) : null}
            </div>
            <div className="flex items-center gap-2">
              <Button
                type="button"
                size="sm"
                variant="ghost"
                disabled={saving}
                onClick={() => onOpenChange(false)}
              >
                取消
              </Button>
              <Button
                type="submit"
                form="homie-project-form"
                size="sm"
                variant="primary"
                disabled={saving || !selectedNode || (!isDefaultWorkspace && !root.trim())}
              >
                {saving ? '保存中…' : editing ? '保存' : '添加'}
              </Button>
            </div>
          </div>
        }
      >
        <form id="homie-project-form" onSubmit={handleSubmit} className="space-y-4">
          {!editing && selectableNodes.length > 1 ? (
            <div className="space-y-1.5">
              <label htmlFor="project-node" className="block text-xs font-medium text-secondary">
                节点
              </label>
              <Select
                label="选择节点"
                className="w-full"
                value={selectedNode}
                onValueChange={(next) => {
                  setSelectedNode(next);
                  setRoot('');
                  setExtraDirs([]);
                }}
                options={nodeOptions}
              />
            </div>
          ) : null}

          <div className="space-y-1.5">
            <label htmlFor="project-name" className="block text-xs font-medium text-secondary">
              名称
            </label>
            <Input
              id="project-name"
              value={name}
              onChange={(ev) => setName(ev.target.value)}
              placeholder="例如：o-machine"
            />
          </div>

          <div className="space-y-1.5">
            <label htmlFor="project-root" className="block text-xs font-medium text-secondary">
              主目录
            </label>
            {isLocalNode ? (
              <DirectoryField
                id="project-root"
                value={root}
                disabled={isDefaultWorkspace}
                dialogTitle="选择项目主目录"
                placeholder="选择本机文件夹…"
                onChange={handleLocalRootPicked}
              />
            ) : (
              <Input
                id="project-root"
                value={root}
                disabled={isDefaultWorkspace}
                onChange={(ev) => setRoot(ev.target.value)}
                placeholder="/workspace/my-project"
                className="font-mono text-xs"
              />
            )}
          </div>

          <div className="space-y-2">
            <div className="flex items-center justify-between">
              <span className="text-xs font-medium text-secondary">附加目录</span>
              {isLocalNode ? (
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  onClick={() => void handlePickExtraDir()}
                >
                  <PlusIcon className="h-3 w-3" />
                  <span>添加目录</span>
                </Button>
              ) : null}
            </div>

            {extraDirs.length > 0 ? (
              <div className="space-y-1.5">
                {extraDirs.map((dir) => (
                  <div
                    key={dir}
                    className="flex items-center justify-between gap-2 rounded-sm bg-wash px-2.5 py-1.5"
                  >
                    <span className="flex min-w-0 items-center gap-2">
                      <FolderIcon className="h-3.5 w-3.5 shrink-0 text-muted" />
                      <span className="truncate font-mono text-2xs text-primary">{dir}</span>
                    </span>
                    <button
                      type="button"
                      aria-label="移除目录"
                      onClick={() => setExtraDirs((prev) => prev.filter((item) => item !== dir))}
                      className="flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-pill text-muted transition-colors outline-none hover:bg-wash-hover hover:text-primary"
                    >
                      <CloseIcon className="h-3 w-3" />
                    </button>
                  </div>
                ))}
              </div>
            ) : null}

            {!isLocalNode ? (
              <div className="flex items-center gap-2">
                <Input
                  value={extraDraft}
                  onChange={(ev) => setExtraDraft(ev.target.value)}
                  onKeyDown={(ev) => {
                    if (ev.key === 'Enter') {
                      ev.preventDefault();
                      handleAddExtraDraft();
                    }
                  }}
                  placeholder="输入附加目录绝对路径…"
                  className="min-w-0 flex-1 font-mono text-xs"
                />
                <Button
                  type="button"
                  size="sm"
                  variant="soft"
                  className="shrink-0"
                  disabled={!extraDraft.trim()}
                  onClick={handleAddExtraDraft}
                >
                  <PlusIcon className="h-3.5 w-3.5" />
                </Button>
              </div>
            ) : null}
          </div>

          {!isLocalNode && !isDefaultWorkspace ? (
            <div className="flex items-center justify-between rounded-sm bg-wash px-3 py-2">
              <span className="text-xs text-secondary">目录不存在时自动创建</span>
              <Switch
                label="目录不存在时自动创建"
                checked={createIfMissing}
                onCheckedChange={setCreateIfMissing}
              />
            </div>
          ) : null}
        </form>
      </Dialog>

      <ConfirmDialog
        open={confirmRemove}
        onOpenChange={setConfirmRemove}
        title="移除项目"
        confirmLabel="确认移除"
        busy={removing}
        onConfirm={() => void handleConfirmRemove()}
      >
        {editing ? (
          <p className="text-xs leading-relaxed text-secondary">
            确定从节点 <span className="font-mono text-primary">{editing.nodeLabel}</span> 移除项目{' '}
            <span className="font-medium text-primary">{editing.name}</span>？这不会删除磁盘文件。
          </p>
        ) : null}
      </ConfirmDialog>
    </>
  );
}
