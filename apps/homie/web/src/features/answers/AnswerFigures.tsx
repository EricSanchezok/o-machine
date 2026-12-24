// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  type AnswerTable,
  type Figure,
  type FigureMark,
  figureGeometry,
  type Interaction,
  partAt,
  partOpacity,
  previewRows,
} from '@o-machine/interactive-answers';
import { useMemo, useRef, useState } from 'react';
import { Select } from '@/design/primitives';
import { Disclosure } from './AnswerControls';
import { figureColor } from './figureColors';
import { label, rowCount, showCount } from './labels';

function Mark({ mark, selected }: { mark: FigureMark; selected?: string }) {
  if (mark.kind === 'text') {
    const { x, y, text, rotation, anchor, size, color } = mark;
    return (
      <text
        x={x}
        y={y}
        fill={figureColor(color)}
        opacity={mark.opacity}
        paintOrder="stroke"
        stroke={mark.halo ? figureColor('paper') : 'none'}
        strokeLinejoin="round"
        strokeWidth={mark.halo}
        fontSize={size}
        fontWeight={size >= 16 ? 600 : 500}
        textAnchor={anchor}
        transform={rotation ? `rotate(${rotation} ${x} ${y})` : undefined}
      >
        {text}
      </text>
    );
  }
  return (
    <path
      d={mark.path}
      stroke={figureColor(mark.color)}
      strokeWidth={mark.weight}
      strokeLinecap="round"
      strokeLinejoin="round"
      fill={figureColor(mark.fill)}
      fillOpacity={mark.fillOpacity}
      strokeDasharray={mark.dashed ? '5 5' : undefined}
      opacity={partOpacity(mark, selected)}
      className="motion-safe:transition-opacity"
    />
  );
}

export function Illustration({
  figure,
  disabled,
  update,
  zoom,
}: {
  figure: Figure;
  disabled: boolean;
  update: (event: Interaction) => void;
  zoom: boolean;
}) {
  const geometry = useMemo(() => figureGeometry(figure), [figure]);
  const { width, height, description, parts, marks } = geometry;
  const [focus, setFocus] = useState<string>();
  const press = useRef<{ pointer: number; x: number; y: number } | null>(null);
  const binding = figure.type === 'Drawing' ? figure.select : undefined;
  const current = parts.find(
    (part) => part.id === (figure.type === 'Drawing' && binding ? figure.value : focus),
  );
  function choose(id?: string) {
    if (binding) {
      if (!disabled && id && id !== current?.id) update({ type: 'change', id: binding, value: id });
    } else setFocus(id === current?.id ? undefined : id);
  }
  return (
    <figure className="min-w-0">
      <div className="overflow-x-auto">
        <svg
          className={parts.length ? 'block w-full cursor-pointer' : 'block w-full'}
          style={{
            aspectRatio: width / height,
            width: zoom ? '180%' : '100%',
            maxHeight: zoom ? undefined : 'min(65vh,32rem)',
          }}
          viewBox={`0 0 ${width} ${height}`}
          role="img"
          aria-label={description}
          onPointerDown={(event) => {
            if (parts.length && event.isPrimary && event.button === 0)
              press.current = { pointer: event.pointerId, x: event.clientX, y: event.clientY };
          }}
          onPointerCancel={() => {
            press.current = null;
          }}
          onPointerUp={(event) => {
            const start = press.current;
            press.current = null;
            if (
              !start ||
              start.pointer !== event.pointerId ||
              Math.hypot(start.x - event.clientX, start.y - event.clientY) > 10
            )
              return;
            const box = event.currentTarget.getBoundingClientRect();
            choose(
              partAt(
                geometry,
                event.clientX - box.left,
                event.clientY - box.top,
                box.width,
                box.height,
                event.pointerType === 'touch' ? 22 : 9,
              ),
            );
          }}
        >
          {marks.map((mark, index) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: the ordered paint operations have no component state
            <Mark key={index} mark={mark} selected={current?.id} />
          ))}
        </svg>
      </div>
      {!binding && parts.length > 0 && (
        <figcaption className="mt-1 flex flex-wrap items-center justify-center gap-2 text-xs text-secondary">
          {parts.length === 1 && !parts[0]?.note ? (
            parts[0]?.label
          ) : (
            <Select
              disabled={disabled && !!binding}
              label={label('answerParts')}
              value={current?.id ?? ''}
              placeholder={label('answerParts')}
              className="max-w-full bg-transparent text-secondary"
              onValueChange={(id) => choose(id || undefined)}
              options={[
                { value: '', label: label('answerOverview') },
                ...parts.map((part) => ({ value: part.id, label: part.label })),
              ]}
            />
          )}
          {current?.note && <span className="min-w-0">{current.note}</span>}
        </figcaption>
      )}
      {binding && current?.note && (
        <figcaption className="mt-1 text-xs text-secondary">{current.note}</figcaption>
      )}
    </figure>
  );
}

export function Table({ table, preview }: { table: AnswerTable; preview: boolean }) {
  const [expanded, setExpanded] = useState(false);
  const rows = !preview || expanded ? table.rows : table.rows.slice(0, previewRows);
  if (!table.rows.length) return <span className="text-secondary">{label('answerEmpty')}</span>;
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
              <tr key={index} className="border-t border-hairline">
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
      {preview && table.rows.length > previewRows && (
        <Disclosure
          title={expanded ? label('answerCollapse') : showCount(table.rows.length)}
          expanded={expanded}
          toggle={() => setExpanded(!expanded)}
        />
      )}
      {table.total > table.rows.length && rows.length === table.rows.length && (
        <p className="pt-1 text-xs text-muted">{rowCount(table.rows.length, table.total)}</p>
      )}
    </div>
  );
}
