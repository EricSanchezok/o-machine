import { EntityTagIcon } from '@/design/icons';
import { Badge, EmptyState, Skeleton } from '@/design/primitives';
import { type EntitySummary, formatEntityKind } from '@/features/extensions/views/memory/types';

export interface MemoryEntitiesSubTabProps {
  entities: readonly EntitySummary[];
  loading: boolean;
  query: string;
  onSearchEntity: (entityName: string) => void;
}

export function MemoryEntitiesSubTab({
  entities,
  loading,
  query,
  onSearchEntity,
}: MemoryEntitiesSubTabProps) {
  if (loading && entities.length === 0) {
    return (
      <div className="space-y-2">
        <Skeleton className="h-14 rounded-lg" />
        <Skeleton className="h-14 rounded-lg" />
        <Skeleton className="h-14 rounded-lg" />
      </div>
    );
  }

  if (entities.length === 0) {
    return (
      <div className="homie-row-luminous rounded-lg">
        <EmptyState
          icon={<EntityTagIcon className="h-7 w-7" />}
          label={query.trim() ? '没有匹配的实体' : '暂无已提取的规范化实体'}
          className="py-14"
        />
      </div>
    );
  }

  return (
    <div className="homie-row-luminous divide-y divide-hairline overflow-hidden rounded-lg">
      {entities.map((ent) => (
        <button
          key={ent.id}
          type="button"
          onClick={() => onSearchEntity(ent.canonical_name)}
          className="flex w-full cursor-pointer items-center justify-between gap-3 px-4 py-3 text-left transition-colors outline-none hover:bg-wash"
        >
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <span className="truncate text-sm font-medium text-primary">
                {ent.canonical_name}
              </span>
              <Badge tone="neutral">{formatEntityKind(ent.kind)}</Badge>
            </div>
            {ent.aliases.length > 0 ? (
              <p className="mt-0.5 truncate text-2xs text-muted">别名：{ent.aliases.join(' · ')}</p>
            ) : null}
          </div>
          <span className="shrink-0 font-mono text-2xs text-muted tabular-nums">
            {ent.mention_count} 次提及
          </span>
        </button>
      ))}
    </div>
  );
}
