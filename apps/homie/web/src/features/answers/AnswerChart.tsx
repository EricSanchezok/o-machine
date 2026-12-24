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
  type ReadingSurface,
  usesBarColumns,
  usesStackedReadings,
} from '@o-machine/interactive-answers';
import { type PointerEvent, useMemo, useState } from 'react';
import { Disclosure } from './AnswerControls';
import { figureColor } from './figureColors';
import { label, showCount } from './labels';

export function Chart({ chart, surface }: { chart: AnswerChart; surface: ReadingSurface }) {
  const geometry = useMemo(() => chartGeometry(chart), [chart]);
  if (!geometry.marks.length) return <span className="text-secondary">{label('answerEmpty')}</span>;
  return (
    <figure className="space-y-2">
      {chart.style === 'line' && chart.points.length > 1 ? (
        <Trend geometry={geometry} chart={chart} enlarged={surface === 'canvas'} />
      ) : (
        <Bars geometry={geometry} chart={chart} preview={surface === 'message'} />
      )}
    </figure>
  );
}

function Reading({
  mark,
  selected,
  stacked,
}: {
  mark: ChartMark;
  selected?: boolean;
  stacked: boolean;
}) {
  return (
    <div
      className={
        stacked
          ? 'grid grid-cols-[22%_minmax(0,1fr)] gap-3 text-sm tabular-nums'
          : 'flex items-center gap-3 text-sm tabular-nums'
      }
    >
      <span
        className={
          selected ? 'min-w-0 grow font-semibold text-accent' : 'min-w-0 grow text-secondary'
        }
      >
        {mark.label}
      </span>
      <div
        className={
          stacked ? 'grid min-w-0 gap-1' : 'flex min-w-0 flex-wrap justify-end gap-x-3 gap-y-1'
        }
      >
        {mark.readings.map(({ color, name, dash, value }) => (
          <span key={name ?? ''} className="inline-flex min-w-0 items-center gap-1.5">
            {mark.readings.length > 1 && (
              <>
                <svg aria-hidden width="18" height="8" className="shrink-0">
                  <line
                    x1="1"
                    x2="17"
                    y1="4"
                    y2="4"
                    stroke={figureColor(color)}
                    strokeWidth="2.5"
                    strokeDasharray={dash}
                    strokeLinecap="round"
                  />
                </svg>
                <span className="min-w-0 grow text-xs text-secondary">
                  {name ?? label('answerValue')}
                </span>
              </>
            )}
            <strong className="min-w-0 font-semibold">{value}</strong>
          </span>
        ))}
      </div>
    </div>
  );
}

function Bars({
  chart,
  geometry,
  preview,
}: {
  chart: AnswerChart;
  geometry: ChartGeometry;
  preview: boolean;
}) {
  const [expanded, setExpanded] = useState(false);
  const { marks, baseline, low, high } = geometry;
  const visible = previewBars(marks, chart.selected_index, !preview || expanded);
  const columns = usesBarColumns(marks);
  const stacked = !columns && usesStackedReadings(geometry);
  function track({ y, name, color }: ChartMark['readings'][number]) {
    const { left, width } = barSegment(y, baseline);
    return (
      <svg key={name ?? ''} aria-hidden className="h-1.5 w-full overflow-visible">
        <rect x={left} width={width} height="100%" rx="3" fill={figureColor(color)} />
        {low < 0 && high > 0 && (
          <rect y="-2" width="1" height="10" x={`${100 - baseline}%`} fill={figureColor('muted')} />
        )}
      </svg>
    );
  }

  return (
    <div className="space-y-2.5">
      {columns && (
        <div
          aria-hidden
          className="flex flex-wrap justify-end gap-x-4 gap-y-1 text-xs text-secondary"
        >
          {geometry.series.map(({ color, name }) => (
            <span key={name ?? ''} className="inline-flex min-w-0 items-center gap-1.5">
              <svg aria-hidden width="12" height="4" className="shrink-0">
                <rect width="12" height="4" rx="2" fill={figureColor(color)} />
              </svg>
              <span className="min-w-0">{name ?? label('answerValue')}</span>
            </span>
          ))}
        </div>
      )}
      {visible.map((mark) => (
        <div
          key={mark.index}
          aria-current={mark.index === chart.selected_index}
          role="img"
          aria-label={pointDescription(chart, mark.index, label('answerValue'))}
          className={
            columns ? 'grid grid-cols-[23%_minmax(0,1fr)] items-center gap-2' : 'space-y-1'
          }
        >
          {columns ? (
            <>
              <span
                className={
                  mark.index === chart.selected_index
                    ? 'font-semibold text-accent'
                    : 'text-secondary'
                }
              >
                {mark.label}
              </span>
              <div>
                {mark.readings.map((reading) => (
                  <div
                    className="grid grid-cols-[minmax(0,1fr)_6ch] items-center gap-1 text-xs tabular-nums"
                    key={reading.name ?? ''}
                  >
                    {track(reading)}
                    <span className="text-right font-medium">{reading.value}</span>
                  </div>
                ))}
              </div>
            </>
          ) : (
            <>
              <Reading
                mark={mark}
                stacked={stacked}
                selected={mark.index === chart.selected_index}
              />
              {mark.readings.map(track)}
            </>
          )}
        </div>
      ))}
      {preview && marks.length > previewRows && (
        <Disclosure
          title={expanded ? label('answerCollapse') : showCount(marks.length)}
          expanded={expanded}
          toggle={() => setExpanded(!expanded)}
        />
      )}
    </div>
  );
}

function Trend({
  chart,
  geometry,
  enlarged,
}: {
  chart: AnswerChart;
  geometry: ChartGeometry;
  enlarged: boolean;
}) {
  const { marks, low, high } = geometry;
  // Inspection is transient. A change to the answer restores its authored point.
  const [inspection, setInspection] = useState<{ chart: AnswerChart; index: number }>();
  const last = marks.length - 1;
  const index = inspection?.chart === chart ? inspection.index : (chart.selected_index ?? last);
  const current = marks[index];
  function inspect(next: number) {
    if (next !== index) setInspection({ chart, index: next });
  }
  function inspectPointer(event: PointerEvent<HTMLInputElement>) {
    const rect = event.currentTarget.getBoundingClientRect();
    if (rect.width) inspect(nearestPoint((event.clientX - rect.left) / rect.width, marks));
  }
  return (
    <div className="space-y-1">
      {current && <Reading mark={current} stacked={usesStackedReadings(geometry)} />}
      <div className="flex items-center gap-3">
        <div
          style={{ height: enlarged ? 248 : 144 }}
          className="flex max-w-[28%] flex-col justify-between text-xs text-secondary tabular-nums"
        >
          {low !== high && <span>{high}</span>}
          <span className={low === high ? 'my-auto' : undefined}>{low}</span>
        </div>
        <div className="min-w-0 flex-1 pr-1.5">
          <div
            style={{ height: enlarged ? 232 : 128 }}
            className="relative my-1.5 touch-pan-y rounded-md focus-within:bg-wash"
          >
            <svg
              viewBox="0 0 100 100"
              preserveAspectRatio="none"
              className="h-full w-full overflow-visible"
              aria-hidden
            >
              {(low === high ? [50] : [0, 100]).map((tick) => (
                <line
                  key={tick}
                  x1={0}
                  x2={100}
                  y1={tick}
                  y2={tick}
                  className="text-muted"
                  stroke="currentColor"
                  strokeOpacity=".25"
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
                  strokeOpacity=".35"
                  strokeDasharray="3 4"
                  vectorEffect="non-scaling-stroke"
                />
              )}
              {geometry.series.map(({ name, stroke, dash, color, samples }) => (
                <polyline
                  key={name ?? ''}
                  points={samples.map((p) => `${p.x},${p.y}`).join(' ')}
                  stroke={figureColor(color)}
                  strokeWidth={stroke === 'dashed' ? 2 : 2.5}
                  vectorEffect="non-scaling-stroke"
                  strokeDasharray={dash}
                  strokeLinecap="round"
                  strokeLinejoin="round"
                  fill="none"
                />
              ))}
            </svg>
            {current?.readings.map(({ name, stroke, y, color }) => (
              <svg
                key={name ?? ''}
                width="12"
                height="12"
                aria-hidden
                className="absolute -translate-1/2 overflow-visible"
                style={{ left: `${current.x}%`, top: `${y}%` }}
              >
                {stroke === 'dotted' ? (
                  <path
                    d="M6 0 L12 6 L6 12 L0 6 Z"
                    fill={figureColor(color)}
                    stroke={figureColor('paper')}
                  />
                ) : (
                  <circle
                    cx="6"
                    cy="6"
                    r="4.5"
                    strokeWidth="2"
                    fill={figureColor(stroke === 'dashed' ? 'paper' : color)}
                    stroke={figureColor(stroke === 'dashed' ? color : 'paper')}
                  />
                )}
              </svg>
            ))}
            <input
              type="range"
              min={0}
              max={last}
              step={1}
              value={index}
              className="absolute inset-0 m-0 h-full w-full cursor-crosshair opacity-0"
              aria-label={label('answerInspect')}
              aria-valuetext={pointDescription(chart, index, label('answerValue'))}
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
