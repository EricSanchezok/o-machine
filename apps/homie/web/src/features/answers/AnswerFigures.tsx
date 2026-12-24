// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  type AnswerChart,
  type AnswerPath,
  type AnswerTable,
  chartGeometry,
} from '@o-machine/interactive-answers';
import { label, rowCount } from './labels';

export function Chart({ chart }: { chart: AnswerChart }) {
  const { marks, baseline, stride } = chartGeometry(chart.points);
  if (!marks.length) return <span className="text-secondary">{label('empty')}</span>;
  const width = Math.max(260, marks.length * 72);
  const x = (position: number) => (width * position) / 100;
  return (
    <div className="overflow-x-auto">
      <div style={{ minWidth: width }}>
        <svg
          viewBox={`0 0 ${width} 100`}
          preserveAspectRatio="none"
          className="h-32 w-full text-accent"
          aria-hidden
        >
          <line
            x1="0"
            y1={baseline}
            x2={width}
            y2={baseline}
            stroke="currentColor"
            className="text-muted"
          />
          {chart.style === 'line' && (
            <polyline
              points={marks.map((p) => `${x(p.x)},${p.y}`).join(' ')}
              fill="none"
              stroke="currentColor"
              strokeWidth="2"
              strokeLinejoin="round"
            />
          )}
          {marks.map((mark) =>
            chart.style === 'line' ? (
              <circle key={mark.x} cx={x(mark.x)} cy={mark.y} r="3" fill="currentColor" />
            ) : (
              <rect
                key={mark.x}
                x={x(mark.x - stride * 0.28)}
                width={x(stride * 0.56)}
                y={Math.min(mark.y, baseline)}
                height={Math.abs(mark.y - baseline)}
                rx="4"
                fill="currentColor"
              />
            ),
          )}
        </svg>
        <div className="flex text-center text-xs">
          {marks.map(({ x, label, value }) => (
            <div key={x} className="min-w-0 flex-1 px-1">
              <div className="truncate text-secondary" title={label}>
                {label}
              </div>
              <div className="font-medium break-all tabular-nums">{value}</div>
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}

export function Diagram({ path }: { path: AnswerPath }) {
  return (
    <figure>
      <svg className="h-52 w-full text-accent" viewBox="-2 -2 104 104" role="img">
        <title>{path.label}</title>
        <polyline
          points={path.points.map(([x, y]) => `${x},${y}`).join(' ')}
          stroke="currentColor"
          strokeWidth="1.2"
          strokeLinejoin="round"
          strokeLinecap="round"
          fill="none"
        />
      </svg>
      <figcaption className="text-center text-xs text-muted">{path.label}</figcaption>
    </figure>
  );
}

export function Table({ table }: { table: AnswerTable }) {
  if (!table.rows.length) return <span className="text-secondary">{label('empty')}</span>;
  return (
    <div className="overflow-x-auto">
      <table className="w-full text-left text-xs">
        <thead>
          <tr>
            {table.columns.map((column) => (
              <th scope="col" key={column} className="px-3 py-2 font-medium text-secondary">
                {column}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {table.rows.map((row, index) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: duplicate, stateless rows are valid
            <tr key={index} className="odd:bg-wash">
              {row.map((value, i) => (
                <td
                  key={table.columns[i]}
                  className="min-w-24 max-w-60 px-3 py-2 break-words tabular-nums"
                >
                  {value}
                </td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
      {table.total > table.rows.length && (
        <p className="pt-1 text-xs text-muted">{rowCount(table.rows.length, table.total)}</p>
      )}
    </div>
  );
}
