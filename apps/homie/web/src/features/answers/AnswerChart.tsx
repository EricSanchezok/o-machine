// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  type AnswerChart,
  barSegment,
  type ChartGeometry,
  type ChartMark,
  chartGeometry,
  nearestPoint,
  pointDescription,
  previewBars,
  previewRows,
} from '@o-machine/interactive-answers';
import { type PointerEvent, useState } from 'react';
import { Button } from '@/design/primitives';
import { label, showAll } from './labels';

const tone = { solid: 'text-accent', dashed: 'text-secondary', dotted: 'text-primary' } as const;

export function Chart({ chart }: { chart: AnswerChart }) {
  const geometry = chartGeometry(chart);
  if (!geometry.marks.length) return <span className="text-secondary">{label('empty')}</span>;
  return (
    <figure className="space-y-2">
      {chart.comparison && (
        <figcaption className="flex flex-wrap gap-x-4 gap-y-1 text-xs">
          {geometry.series.map(({ stroke, marker, name }) => (
            <span key={stroke} className={`min-w-0 font-medium ${tone[stroke]}`}>
              {marker} {name ?? label('value')}
            </span>
          ))}
        </figcaption>
      )}
      {chart.style === 'line' && chart.points.length > 1 ? (
        <Trend geometry={geometry} chart={chart} />
      ) : (
        <Bars geometry={geometry} chart={chart} />
      )}
    </figure>
  );
}

function Reading({ mark, indicator }: { mark: ChartMark; indicator?: string }) {
  return (
    <div className="flex flex-wrap items-baseline gap-x-3 gap-y-0.5 tabular-nums">
      {indicator && <span className="font-semibold text-accent">{indicator}</span>}
      <span className="min-w-0 grow">{mark.label}</span>
      {mark.readings.map(({ stroke, marker, value }) => (
        <span key={stroke} className={`min-w-0 font-semibold ${tone[stroke]}`}>
          {mark.readings.length > 1 && `${marker} `}
          {value}
        </span>
      ))}
    </div>
  );
}

function Bars({ chart, geometry }: { chart: AnswerChart; geometry: ChartGeometry }) {
  const [expanded, setExpanded] = useState(false);
  const { marks, baseline, low, high } = geometry;
  const visible = previewBars(marks, chart.selected_index, expanded);
  function track({ y, stroke }: ChartMark['readings'][number]) {
    return (
      <div key={stroke} className="relative h-1.5 rounded-full bg-wash">
        <div
          className={`absolute h-full rounded-full bg-current ${tone[stroke]}`}
          style={barSegment(y, baseline)}
        />
        {low < 0 && high > 0 && (
          <div
            className="absolute -inset-y-0.5 w-px bg-current"
            style={{ left: `${100 - baseline}%` }}
          />
        )}
      </div>
    );
  }

  return (
    <div className="space-y-2.5">
      {visible.map((mark) => (
        <div
          key={mark.x}
          aria-current={mark.index === chart.selected_index}
          role="img"
          aria-label={pointDescription(chart, mark.index, label('value'))}
          className="space-y-1"
        >
          <Reading
            mark={mark}
            indicator={mark.index === chart.selected_index ? label('current') : undefined}
          />
          {mark.readings.map(track)}
        </div>
      ))}
      {marks.length > previewRows && (
        <Button
          variant="ghost"
          className="w-full"
          aria-expanded={expanded}
          onClick={() => setExpanded(!expanded)}
        >
          {expanded ? label('collapse') : showAll(marks.length)}
        </Button>
      )}
    </div>
  );
}

function Trend({ chart, geometry }: { chart: AnswerChart; geometry: ChartGeometry }) {
  const { marks, low, high } = geometry;
  // Inspection is transient. A change to the answer restores its authored point.
  const [inspection, setInspection] = useState<{ chart: AnswerChart; index: number }>();
  const index = inspection?.chart === chart ? inspection.index : chart.selected_index;
  const current = index === undefined ? undefined : marks[index];
  const last = marks.length - 1;
  function inspect(next: number) {
    if (next !== index) setInspection({ chart, index: next });
  }
  function inspectPointer(event: PointerEvent<HTMLInputElement>) {
    const rect = event.currentTarget.getBoundingClientRect();
    if (rect.width) inspect(nearestPoint((event.clientX - rect.left) / rect.width, marks));
  }
  return (
    <div className="space-y-1">
      {current ? (
        <Reading
          mark={current}
          indicator={
            chart.selected_index !== undefined && index !== chart.selected_index
              ? label('preview')
              : undefined
          }
        />
      ) : (
        <span className="block text-secondary">{label('inspect')}</span>
      )}
      <div className="flex items-center gap-3">
        <div className="flex h-36 max-w-[28%] flex-col justify-between text-xs text-secondary tabular-nums">
          {low !== high && <span>{high}</span>}
          <span className={low === high ? 'my-auto' : undefined}>{low}</span>
        </div>
        <div className="min-w-0 flex-1 pr-1.5">
          <div className="relative my-1.5 h-32 touch-pan-y rounded-md focus-within:bg-wash">
            <svg
              viewBox="0 0 100 100"
              preserveAspectRatio="none"
              className="h-full w-full overflow-visible"
              aria-hidden
            >
              {[0, 50, 100].map((tick) => (
                <line
                  key={tick}
                  x1={0}
                  x2={100}
                  y1={tick}
                  y2={tick}
                  className="text-muted"
                  stroke="currentColor"
                  strokeOpacity=".3"
                  vectorEffect="non-scaling-stroke"
                />
              ))}
              {current && (
                <line
                  x1={current.x}
                  x2={current.x}
                  y1={0}
                  y2={100}
                  stroke="currentColor"
                  strokeOpacity=".45"
                  vectorEffect="non-scaling-stroke"
                />
              )}
              {geometry.series.map(({ stroke, dash, samples }) => (
                <polyline
                  key={stroke}
                  points={samples.map((p) => `${p.x},${p.y}`).join(' ')}
                  className={tone[stroke]}
                  stroke="currentColor"
                  strokeWidth={stroke === 'dashed' ? 2 : 2.5}
                  vectorEffect="non-scaling-stroke"
                  strokeDasharray={dash}
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  fill="none"
                />
              ))}
            </svg>
            {current?.readings.map(({ stroke, y }) => (
              <span
                key={stroke}
                aria-hidden
                className={`absolute -translate-1/2 ${tone[stroke]} ${stroke === 'dashed' ? 'size-2.5 rounded-full border-2 border-current' : stroke === 'dotted' ? 'size-2 rotate-45 bg-current' : 'size-2 rounded-full bg-current'}`}
                style={{ left: `${current.x}%`, top: `${y}%` }}
              />
            ))}
            <input
              type="range"
              min={0}
              max={last}
              step={1}
              value={index ?? 0}
              className="absolute inset-0 m-0 h-full w-full cursor-crosshair opacity-0"
              aria-label={label('inspect')}
              aria-valuetext={pointDescription(chart, index ?? 0, label('value'))}
              onFocus={() => inspect(index ?? 0)}
              onChange={(e) => inspect(e.currentTarget.valueAsNumber)}
              onPointerDown={(e) => {
                e.preventDefault();
                e.currentTarget.focus();
                inspectPointer(e);
              }}
              onPointerMove={inspectPointer}
              onPointerLeave={() => {
                if (chart.selected_index !== undefined) setInspection(undefined);
              }}
              onBlur={() => setInspection(undefined)}
            />
          </div>
          <div className="flex justify-between gap-2 text-xs text-secondary">
            <span className="min-w-0">{marks[0]?.label}</span>
            <span className="min-w-0 text-right">{marks[last]?.label}</span>
          </div>
        </div>
      </div>
    </div>
  );
}
