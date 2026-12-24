// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  type AnswerChart,
  barSegment,
  type ChartGeometry,
  type ChartMark,
  chartGeometry,
  drawingColors,
  nearestPoint,
  pointDescription,
  previewBars,
  previewRows,
  type ReadingSurface,
  usesBarColumns,
  usesStackedReadings,
} from '@o-machine/interactive-answers';
import { useMemo, useState } from 'react';
import { useWindowDimensions, View } from 'react-native';
import { GestureDetector } from 'react-native-gesture-handler';
import Svg, { Circle, Line, Polygon, Polyline } from 'react-native-svg';
import { Text } from '../../../../design/primitives/Text';
import { useTheme } from '../../../../design/Theme';
import { isNarrowColumn, radius, space } from '../../../../design/tokens';
import { useLanguage } from '../../../../i18n/Language';
import { Disclosure } from './AnswerControls';
import { horizontalScrub } from './horizontalScrub';

export function Chart({ chart, surface }: { chart: AnswerChart; surface: ReadingSurface }) {
  const { t } = useLanguage();
  const geometry = useMemo(() => chartGeometry(chart), [chart]);
  if (!geometry.marks.length) return <Text tone="secondary">{t('answerEmpty')}</Text>;
  return (
    <View style={{ gap: space.small }}>
      {chart.style === 'line' && chart.points.length > 1 ? (
        <Trend geometry={geometry} chart={chart} enlarged={surface === 'canvas'} />
      ) : (
        <Bars geometry={geometry} chart={chart} preview={surface === 'message'} />
      )}
    </View>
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
  const { dark } = useTheme();
  const { t } = useLanguage();
  const palette = drawingColors[dark ? 'dark' : 'light'];
  return (
    <View
      style={{
        flexDirection: 'row',
        alignItems: stacked ? 'flex-start' : 'center',
        gap: space.medium,
      }}
    >
      <Text
        variant={selected ? 'action' : 'detail'}
        tone={selected ? 'live' : 'secondary'}
        style={stacked ? { width: '22%' } : { flexGrow: 1, maxWidth: '50%' }}
      >
        {mark.label}
      </Text>
      <View
        style={
          stacked
            ? { flex: 1, gap: space.tiny }
            : {
                flexDirection: 'row',
                flexShrink: 1,
                columnGap: space.medium,
                rowGap: space.tiny,
                flexWrap: 'wrap',
                justifyContent: 'flex-end',
              }
        }
      >
        {mark.readings.map(({ dash, color, name, value }) => (
          <View
            key={name ?? ''}
            style={{
              flexDirection: 'row',
              gap: space.tiny,
              alignItems: 'center',
              maxWidth: '100%',
            }}
          >
            {mark.readings.length > 1 && (
              <>
                <Svg width={18} height={8} accessible={false}>
                  <Line
                    x1={1}
                    x2={17}
                    y1={4}
                    y2={4}
                    strokeWidth={2.5}
                    stroke={palette[color]}
                    strokeLinecap="round"
                    strokeDasharray={dash}
                  />
                </Svg>
                <Text
                  variant="caption"
                  tone="secondary"
                  style={stacked ? { flex: 1 } : { flexShrink: 1 }}
                >
                  {name ?? t('answerValue')}
                </Text>
              </>
            )}
            <Text variant="action" style={{ fontVariant: ['tabular-nums'], flexShrink: 1 }}>
              {String(value)}
            </Text>
          </View>
        ))}
      </View>
    </View>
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
  const { t } = useLanguage();
  const { colors, dark } = useTheme();
  const palette = drawingColors[dark ? 'dark' : 'light'];
  const [expanded, setExpanded] = useState(false);
  const { marks, baseline, low, high } = geometry;
  const visible = previewBars(marks, chart.selected_index, !preview || expanded);
  const { width, fontScale } = useWindowDimensions();
  const compact = isNarrowColumn(width, fontScale);
  const columns = !compact && usesBarColumns(marks);
  const stacked = !columns && usesStackedReadings(geometry, compact);

  function track({ y, name, color }: ChartMark['readings'][number]) {
    return (
      <View key={name ?? ''} style={{ height: space.snug }}>
        <View
          style={{
            ...barSegment(y, baseline),
            height: '100%',
            backgroundColor: palette[color],
            borderRadius: radius.round,
          }}
        />
        {low < 0 && high > 0 && (
          <View
            style={{
              position: 'absolute',
              left: `${100 - baseline}%`,
              top: -space.hair,
              bottom: -space.hair,
              width: 1,
              backgroundColor: colors.secondary,
            }}
          />
        )}
      </View>
    );
  }

  return (
    <View style={{ gap: space.medium }}>
      {columns && (
        <View
          style={{
            flexDirection: 'row',
            flexWrap: 'wrap',
            justifyContent: 'flex-end',
            columnGap: space.regular,
            rowGap: space.tiny,
          }}
        >
          {geometry.series.map(({ color, name }) => (
            <View
              key={name ?? ''}
              style={{
                flexDirection: 'row',
                maxWidth: '100%',
                alignItems: 'center',
                gap: space.tiny,
              }}
            >
              <View
                style={{
                  width: space.medium,
                  height: space.tiny,
                  borderRadius: radius.round,
                  backgroundColor: palette[color],
                }}
              />
              <Text variant="caption" tone="secondary" style={{ flexShrink: 1 }}>
                {name ?? t('answerValue')}
              </Text>
            </View>
          ))}
        </View>
      )}
      {visible.map((mark) => (
        <View
          key={mark.index}
          accessibilityState={{ selected: mark.index === chart.selected_index }}
          accessible
          accessibilityLabel={pointDescription(chart, mark.index, t('answerValue'))}
          style={
            columns
              ? { flexDirection: 'row', alignItems: 'center', gap: space.small }
              : { gap: space.tiny }
          }
        >
          {columns ? (
            <>
              <Text
                variant="detail"
                tone={mark.index === chart.selected_index ? 'live' : 'secondary'}
                style={{ width: '23%' }}
              >
                {mark.label}
              </Text>
              <View style={{ flex: 1 }}>
                {mark.readings.map((reading) => (
                  <View
                    key={reading.name ?? ''}
                    style={{ flexDirection: 'row', alignItems: 'center', gap: space.tiny }}
                  >
                    <View style={{ flex: 1 }}>{track(reading)}</View>
                    <Text
                      variant="caption"
                      style={{ width: '24%', textAlign: 'right', fontVariant: ['tabular-nums'] }}
                    >
                      {String(reading.value)}
                    </Text>
                  </View>
                ))}
              </View>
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
        </View>
      ))}
      {preview && marks.length > previewRows && (
        <Disclosure
          title={
            expanded ? t('answerCollapse') : t('answerExpand', { count: String(marks.length) })
          }
          expanded={expanded}
          toggle={() => setExpanded(!expanded)}
        />
      )}
    </View>
  );
}

const inset = space.snug;

function Trend({
  chart,
  geometry,
  enlarged,
}: {
  chart: AnswerChart;
  geometry: ChartGeometry;
  enlarged: boolean;
}) {
  const height = enlarged ? 216 : 144;
  const { width, fontScale } = useWindowDimensions();
  const stacked = usesStackedReadings(geometry, isNarrowColumn(width, fontScale));
  const { t } = useLanguage();
  const { colors, dark } = useTheme();
  const palette = drawingColors[dark ? 'dark' : 'light'];
  const { marks, low, high } = geometry;
  const [plot, setPlot] = useState({ x: 0, width: 0 });
  // Inspection is transient. A change to the answer restores its authored point.
  const [inspection, setInspection] = useState<{ chart: AnswerChart; index: number }>();
  const last = marks.length - 1;
  const index = inspection?.chart === chart ? inspection.index : (chart.selected_index ?? last);
  const current = marks[index];
  function inspect(next: number) {
    if (next !== index) setInspection({ chart, index: next });
  }
  const plotWidth = Math.max(1, plot.width - inset * 2);
  const x = (position: number) => inset + (plotWidth * position) / 100;
  const y = (position: number) => inset + ((height - inset * 2) * position) / 100;
  const scrub = horizontalScrub((offset) =>
    inspect(nearestPoint((offset - plot.x - inset) / plotWidth, marks)),
  );
  const reading = pointDescription(chart, index, t('answerValue'));
  return (
    <View style={{ gap: space.small }}>
      <Reading mark={current} stacked={stacked} />
      <GestureDetector gesture={scrub}>
        <View
          accessible
          accessibilityRole="adjustable"
          accessibilityLabel={t('answerInspect')}
          accessibilityValue={{ text: reading, min: 1, now: index + 1, max: marks.length }}
          accessibilityActions={[{ name: 'increment' }, { name: 'decrement' }]}
          onAccessibilityAction={({ nativeEvent }) => {
            if (nativeEvent.actionName === 'increment') inspect(Math.min(index + 1, last));
            if (nativeEvent.actionName === 'decrement') inspect(Math.max(index - 1, 0));
          }}
          style={{ flexDirection: 'row', gap: space.tiny, alignItems: 'center' }}
        >
          <View
            style={{
              height,
              justifyContent: low === high ? 'center' : 'space-between',
              maxWidth: '28%',
            }}
          >
            <Text variant="caption" tone="secondary">
              {String(high)}
            </Text>
            {low !== high && (
              <Text variant="caption" tone="secondary">
                {String(low)}
              </Text>
            )}
          </View>
          <View onLayout={(event) => setPlot(event.nativeEvent.layout)} style={{ flex: 1, height }}>
            <Svg width="100%" height={height} accessible={false} pointerEvents="none">
              {(low === high ? [50] : [0, 100]).map((tick) => (
                <Line
                  key={tick}
                  x1={x(0)}
                  x2={x(100)}
                  y1={y(tick)}
                  y2={y(tick)}
                  stroke={colors.divider}
                />
              ))}
              {current && (
                <Line
                  x1={x(current.x)}
                  x2={x(current.x)}
                  y1={y(0)}
                  y2={y(100)}
                  stroke={colors.secondary}
                  strokeOpacity={0.48}
                  strokeDasharray="3 4"
                />
              )}
              {geometry.series.map(({ name, stroke, dash, samples, color }) => (
                <Polyline
                  key={name ?? ''}
                  points={samples.map((p) => `${x(p.x)},${y(p.y)}`).join(' ')}
                  stroke={palette[color]}
                  strokeWidth={stroke === 'dashed' ? 2 : 2.5}
                  strokeDasharray={dash}
                  strokeLinejoin="round"
                  strokeLinecap="round"
                  fill="none"
                />
              ))}
              {current.readings.map(({ name, stroke, y: position, color: key }) => {
                const color = palette[key];
                const cx = x(current.x);
                const cy = y(position);
                if (stroke === 'dotted') {
                  return (
                    <Polygon
                      key={name ?? ''}
                      points={`${cx},${cy - 5} ${cx + 5},${cy} ${cx},${cy + 5} ${cx - 5},${cy}`}
                      fill={color}
                      stroke={colors.canvas}
                    />
                  );
                }
                const hollow = stroke === 'dashed';
                return (
                  <Circle
                    key={name ?? ''}
                    cx={cx}
                    cy={cy}
                    r={hollow ? 5 : 4}
                    fill={hollow ? colors.canvas : color}
                    stroke={hollow ? color : colors.canvas}
                    strokeWidth={hollow ? 2 : 1}
                  />
                );
              })}
            </Svg>
          </View>
        </View>
      </GestureDetector>
      <View
        style={{
          flexDirection: 'row',
          justifyContent: 'space-between',
          gap: space.small,
          paddingLeft: plot.x,
        }}
      >
        <Text variant="caption" tone="secondary" style={{ flexShrink: 1 }}>
          {marks[0].label}
        </Text>
        <Text variant="caption" tone="secondary" style={{ flexShrink: 1 }}>
          {marks[last].label}
        </Text>
      </View>
    </View>
  );
}
