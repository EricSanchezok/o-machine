import {
  type ColumnDef,
  createSortedRowModel,
  type RowData,
  rowSortingFeature,
  type SortingState,
  sortFn_alphanumeric,
  tableFeatures,
  useTable,
} from '@tanstack/react-table';
import { type ReactNode, useMemo, useState } from 'react';
import { cn } from '@/design/cn';
import { SearchIcon, SortIcon } from '@/design/icons';
import { EmptyState } from '@/design/primitives/Card';
import { Input } from '@/design/primitives/Input';

const tableFeat = tableFeatures({
  rowSortingFeature,
  sortedRowModel: createSortedRowModel(),
  sortFns: { alphanumeric: sortFn_alphanumeric },
});

export type HomieTableFeatures = typeof tableFeat;
export type HomieColumnDef<TData extends RowData> = ColumnDef<HomieTableFeatures, TData, unknown>;

export interface DataTableProps<TData extends RowData> {
  data: TData[];
  columns: HomieColumnDef<TData>[];
  searchPlaceholder?: string;
  filterRow?: (row: TData, query: string) => boolean;
  emptyIcon?: ReactNode;
  emptyLabel?: string;
  className?: string;
}

/**
 * Headless `@tanstack/react-table` v9 data table styled cleanly with Homie's semantic surface tokens.
 * Imported directly by lazy Panel views so Box 1 (`PetSurface`) never bundles table code.
 */
export function DataTable<TData extends RowData>({
  data,
  columns,
  searchPlaceholder,
  filterRow,
  emptyIcon,
  emptyLabel = '暂无数据',
  className,
}: DataTableProps<TData>) {
  const [sorting, setSorting] = useState<SortingState>([]);
  const [query, setQuery] = useState('');

  const filteredData = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q || !filterRow) return data;
    return data.filter((item) => filterRow(item, q));
  }, [data, filterRow, query]);

  const table = useTable({
    features: tableFeat,
    data: filteredData,
    columns,
    state: { sorting },
    onSortingChange: setSorting,
  });

  const rows = table.getRowModel().rows;

  return (
    <div className={cn('space-y-2.5', className)}>
      {filterRow ? (
        <div className="relative max-w-xs">
          <SearchIcon className="pointer-events-none absolute top-1/2 left-3 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
          <Input
            value={query}
            onChange={(ev) => setQuery(ev.target.value)}
            placeholder={searchPlaceholder ?? '筛选记录…'}
            className="h-8 rounded-pill pl-8 text-xs"
          />
        </div>
      ) : null}

      <div className="homie-row-luminous overflow-hidden rounded-lg">
        {rows.length === 0 ? (
          <EmptyState icon={emptyIcon} label={emptyLabel} className="py-10" />
        ) : (
          <div className="homie-scroll overflow-x-auto">
            <table className="w-full border-collapse text-left text-xs">
              <thead>
                {table.getHeaderGroups().map((group) => (
                  <tr key={group.id} className="border-b border-hairline text-2xs text-muted">
                    {group.headers.map((header) => {
                      const sortable = header.column.getCanSort();
                      return (
                        <th key={header.id} className="px-3.5 py-2.5 font-medium select-none">
                          {header.isPlaceholder ? null : sortable ? (
                            <button
                              type="button"
                              onClick={header.column.getToggleSortingHandler()}
                              className="inline-flex cursor-pointer items-center gap-1 transition-colors hover:text-primary"
                            >
                              <table.FlexRender header={header} />
                              <SortIcon className="h-3 w-3 opacity-60" />
                            </button>
                          ) : (
                            <table.FlexRender header={header} />
                          )}
                        </th>
                      );
                    })}
                  </tr>
                ))}
              </thead>
              <tbody className="divide-y divide-hairline">
                {rows.map((row) => (
                  <tr key={row.id} className="transition-colors hover:bg-wash">
                    {row.getAllCells().map((cell) => (
                      <td key={cell.id} className="px-3.5 py-2.5 text-primary">
                        <table.FlexRender cell={cell} />
                      </td>
                    ))}
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </div>
    </div>
  );
}
