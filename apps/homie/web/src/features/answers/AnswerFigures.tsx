// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  type AnswerPath,
  type AnswerTable,
  diagramGeometry,
  previewRows,
} from '@o-machine/interactive-answers';
import { useState } from 'react';
import { Button } from '@/design/primitives';
import { label, rowCount, showAll } from './labels';

export function Diagram({ paths }: { paths: AnswerPath[] }) {
  const [focus, setFocus] = useState<string>();
  const { viewBox, compact, caption, lines } = diagramGeometry(paths, focus);
  return (
    <figure className="space-y-1">
      <svg className={compact ? 'h-36 w-full' : 'h-52 w-full'} viewBox={viewBox} role="img">
        <title>{caption}</title>
        {lines.map(({ key, points, closed, prominent, opacity }) => (
          <polyline
            key={key}
            points={points}
            className={prominent ? 'text-accent' : 'text-secondary'}
            stroke="currentColor"
            strokeWidth={prominent ? 1.3 : 1}
            opacity={opacity}
            strokeLinejoin="round"
            strokeLinecap="round"
            fill={closed ? 'currentColor' : 'none'}
            fillOpacity={0.12}
          />
        ))}
      </svg>
      <figcaption className="flex flex-wrap justify-center gap-1 text-xs text-secondary">
        {lines.length === 1
          ? caption
          : lines.map(({ key, label, selected }) => (
              <Button
                key={key}
                variant={selected ? 'primary' : 'soft'}
                aria-pressed={selected}
                className="h-auto min-h-8 max-w-full whitespace-normal"
                onClick={() => setFocus(selected ? undefined : key)}
              >
                {label}
              </Button>
            ))}
      </figcaption>
    </figure>
  );
}

export function Table({ table }: { table: AnswerTable }) {
  const [expanded, setExpanded] = useState(false);
  const rows = expanded ? table.rows : table.rows.slice(0, previewRows);
  if (!table.rows.length) return <span className="text-secondary">{label('empty')}</span>;
  return (
    <div>
      <div className="overflow-x-auto">
        <table className="w-full text-left text-xs">
          <thead>
            <tr>
              {table.columns.map((column) => (
                <th
                  scope="col"
                  key={column}
                  className="max-w-60 px-2 py-2 font-medium text-secondary break-words"
                >
                  {column}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map((row, index) => (
              // biome-ignore lint/suspicious/noArrayIndexKey: duplicate, stateless rows are valid
              <tr key={index} className="odd:bg-wash">
                {row.map((value, i) => (
                  <td
                    key={table.columns[i]}
                    className="min-w-14 max-w-60 px-2 py-2 break-words tabular-nums"
                  >
                    {value}
                  </td>
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      {table.rows.length > previewRows && (
        <Button
          variant="ghost"
          className="w-full"
          aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)}
        >
          {expanded ? label('collapse') : showAll(table.rows.length)}
        </Button>
      )}
      {table.total > table.rows.length && rows.length === table.rows.length && (
        <p className="pt-1 text-xs text-muted">{rowCount(table.rows.length, table.total)}</p>
      )}
    </div>
  );
}
