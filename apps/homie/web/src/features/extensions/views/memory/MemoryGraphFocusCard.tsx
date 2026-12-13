import { cn } from '@/design/cn';
import { CloseIcon, ExpandDetailIcon, SearchIcon } from '@/design/icons';
import type { SimNode } from '@/features/extensions/views/memory/forceGraph';
import { MEMORY_KIND_META } from '@/features/extensions/views/memory/types';

export interface MemoryGraphFocusCardProps {
  selectedNode: SimNode | null;
  hoveredNode: SimNode | null;
  selectedNeighbors: readonly SimNode[];
  onClearSelection: () => void;
  onFocusNode: (nodeId: string) => void;
  onInspectMemory: (memoryId: string) => void;
  onSearchEntity: (entityName: string) => void;
}

function NodeGlyph({ node, size = 'md' }: { node: SimNode; size?: 'sm' | 'md' }) {
  return (
    <span
      className={cn(
        'shrink-0',
        size === 'sm' ? 'h-1.5 w-1.5' : 'h-2 w-2',
        node.nodeKind === 'entity'
          ? 'rotate-45 rounded-xs bg-chart-3'
          : cn('rounded-pill', MEMORY_KIND_META[node.memoryKind ?? 'world'].dotClass),
      )}
    />
  );
}

/**
 * Floating top-left node inspector overlay inside the memory constellation canvas:
 * renders an interactive focus card with 1-hop neighbor hops when a node is locked, or a
 * lightweight passive preview while hovering an unselected node.
 */
export function MemoryGraphFocusCard({
  selectedNode,
  hoveredNode,
  selectedNeighbors,
  onClearSelection,
  onFocusNode,
  onInspectMemory,
  onSearchEntity,
}: MemoryGraphFocusCardProps) {
  if (selectedNode) {
    return (
      <div className="homie-tactile absolute top-3 left-3 z-20 w-[312px] max-w-[calc(100%-24px)] rounded-md p-3 text-xs">
        <div className="flex items-start justify-between gap-2">
          <div className="flex min-w-0 items-center gap-1.5">
            <NodeGlyph node={selectedNode} />
            <span className="truncate font-medium text-primary">
              {selectedNode.nodeKind === 'entity'
                ? selectedNode.entity?.canonical_name
                : MEMORY_KIND_META[selectedNode.memoryKind ?? 'world'].label}
            </span>
            <span className="shrink-0 font-mono text-2xs text-muted">{selectedNode.sublabel}</span>
          </div>
          <button
            type="button"
            aria-label="解除聚焦"
            onClick={onClearSelection}
            className="flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-pill text-muted transition-colors outline-none hover:bg-wash-hover hover:text-primary"
          >
            <CloseIcon className="h-3 w-3" />
          </button>
        </div>

        {selectedNode.memory ? (
          <p className="mt-1.5 line-clamp-4 text-xs leading-relaxed text-secondary select-text">
            {selectedNode.memory.content}
          </p>
        ) : selectedNode.entity ? (
          <div className="mt-1 space-y-1 text-2xs text-secondary">
            <p className="text-muted tabular-nums">
              提及 {selectedNode.entity.mention_count} 次 · 关联 {selectedNeighbors.length} 条记忆
            </p>
            {selectedNode.entity.aliases.length > 0 ? (
              <p className="truncate text-muted">别名：{selectedNode.entity.aliases.join(' · ')}</p>
            ) : null}
          </div>
        ) : null}

        {selectedNeighbors.length > 0 ? (
          <div className="mt-2.5 flex flex-wrap gap-1">
            {selectedNeighbors.slice(0, 5).map((nbr) => (
              <button
                key={nbr.id}
                type="button"
                onClick={() => onFocusNode(nbr.id)}
                className="inline-flex max-w-[140px] cursor-pointer items-center gap-1 rounded-pill bg-wash px-2 py-0.5 text-2xs text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary"
              >
                <NodeGlyph node={nbr} size="sm" />
                <span className="truncate">{nbr.label}</span>
              </button>
            ))}
            {selectedNeighbors.length > 5 ? (
              <span className="inline-flex items-center px-1 text-2xs text-muted tabular-nums">
                +{selectedNeighbors.length - 5}
              </span>
            ) : null}
          </div>
        ) : null}

        <div className="mt-2.5 flex items-center justify-between border-t border-hairline pt-2">
          <span className="text-2xs text-muted tabular-nums">
            {selectedNeighbors.length} 个关联节点
          </span>
          {selectedNode.memory ? (
            <button
              type="button"
              onClick={() => {
                if (selectedNode.memory) onInspectMemory(selectedNode.memory.id);
              }}
              className="inline-flex cursor-pointer items-center gap-1 text-2xs font-medium text-accent transition-colors outline-none hover:text-accent-hover"
            >
              <ExpandDetailIcon className="h-3 w-3" />
              <span>查看详情</span>
            </button>
          ) : selectedNode.entity ? (
            <button
              type="button"
              onClick={() => {
                if (selectedNode.entity) {
                  onSearchEntity(selectedNode.entity.canonical_name);
                }
              }}
              className="inline-flex cursor-pointer items-center gap-1 text-2xs font-medium text-accent transition-colors outline-none hover:text-accent-hover"
            >
              <SearchIcon className="h-3 w-3" />
              <span>在记忆库筛选</span>
            </button>
          ) : null}
        </div>
      </div>
    );
  }

  if (hoveredNode) {
    return (
      <div className="homie-tactile pointer-events-none absolute top-3 left-3 z-10 max-w-[300px] rounded-md px-3 py-2 text-xs">
        <div className="flex items-center gap-1.5">
          <NodeGlyph node={hoveredNode} />
          <span className="truncate font-medium text-primary">
            {hoveredNode.nodeKind === 'entity'
              ? hoveredNode.entity?.canonical_name
              : MEMORY_KIND_META[hoveredNode.memoryKind ?? 'world'].label}
          </span>
          <span className="shrink-0 font-mono text-2xs text-muted">{hoveredNode.sublabel}</span>
        </div>
        {hoveredNode.memory ? (
          <p className="mt-1 line-clamp-2 text-2xs leading-relaxed text-secondary">
            {hoveredNode.memory.content}
          </p>
        ) : (
          <p className="mt-0.5 text-2xs text-muted">
            提及 {hoveredNode.entity?.mention_count ?? 0} 次 · 单击锁定关联网络
          </p>
        )}
      </div>
    );
  }

  return null;
}
