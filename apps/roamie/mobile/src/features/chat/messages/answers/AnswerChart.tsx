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
import { useState } from 'react';
import { View } from 'react-native';
import { GestureDetector } from 'react-native-gesture-handler';
import Svg, { Circle, Line, Polygon, Polyline } from 'react-native-svg';
import { Action } from '../../../../design/primitives/Action';
import { Text } from '../../../../design/primitives/Text';
import { useTheme } from '../../../../design/Theme';
import { radius, space } from '../../../../design/tokens';
import { useLanguage } from '../../../../i18n/Language';
import { horizontalScrub } from './horizontalScrub';

const tone = { solid: 'live', dashed: 'secondary', dotted: 'ink' } as const;

export function Chart({ chart }: { chart: AnswerChart }) {
  const { t } = useLanguage();
  const geometry = chartGeometry(chart);
  if (!geometry.marks.length) return <Text tone="secondary">{t('answerEmpty')}</Text>;
  return (
    <View style={{ gap: space.small }}>
      {chart.comparison && (
        <View style={{ flexDirection: 'row', gap: space.medium, flexWrap: 'wrap' }}>
          {geometry.series.map(({ stroke, marker, name }) => (
            <Text key={stroke} variant="caption" tone={tone[stroke]} style={{ flexShrink: 1 }}>
              {marker} {name ?? t('answerValue')}
            </Text>
          ))}
        </View>
      )}
      {chart.style === 'line' && chart.points.length > 1 ? (
        <Trend geometry={geometry} chart={chart} />
      ) : (
        <Bars geometry={geometry} chart={chart} />
      )}
    </View>
  );
}

function Reading({ mark, indicator }: { mark: ChartMark; indicator?: string }) {
  return (
    <View
      style={{ flexDirection: 'row', gap: space.small, flexWrap: 'wrap', alignItems: 'baseline' }}
    >
      {indicator && (
        <Text variant="action" tone="live">
          {indicator}
        </Text>
      )}
      <Text variant="detail" style={{ flexGrow: 1, flexShrink: 1 }}>
        {mark.label}
      </Text>
      {mark.readings.map(({ stroke, marker, value }) => (
        <Text
          key={stroke}
          variant="action"
          tone={tone[stroke]}
          style={{ fontVariant: ['tabular-nums'], flexShrink: 1 }}
        >
          {mark.readings.length > 1 && `${marker} `}
          {String(value)}
        </Text>
      ))}
    </View>
  );
}

function Bars({ chart, geometry }: { chart: AnswerChart; geometry: ChartGeometry }) {
  const { t } = useLanguage();
  const { colors } = useTheme();
  const [expanded, setExpanded] = useState(false);
  const { marks, baseline, low, high } = geometry;
  const visible = previewBars(marks, chart.selected_index, expanded);

  function track({ y, stroke }: ChartMark['readings'][number]) {
    return (
      <View
        key={stroke}
        style={{ height: space.snug, backgroundColor: colors.divider, borderRadius: radius.round }}
      >
        <View
          style={{
            ...barSegment(y, baseline),
            height: '100%',
            backgroundColor: colors[tone[stroke]],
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
              backgroundColor: colors.ink,
            }}
          />
        )}
      </View>
    );
  }

  return (
    <View style={{ gap: space.medium }}>
      {visible.map((mark) => (
        <View
          key={mark.x}
          accessibilityState={{ selected: mark.index === chart.selected_index }}
          accessible
          accessibilityLabel={pointDescription(chart, mark.index, t('answerValue'))}
          style={{ gap: space.tiny }}
        >
          <Reading
            mark={mark}
            indicator={mark.index === chart.selected_index ? t('answerCurrent') : undefined}
          />
          {mark.readings.map(track)}
        </View>
      ))}
      {marks.length > previewRows && (
        <Action
          label={expanded ? t('answerCollapse') : t('answerExpand', { count: marks.length })}
          accessibilityState={{ expanded }}
          onPress={() => setExpanded(!expanded)}
        />
      )}
    </View>
  );
}

const height = 132;
const inset = space.snug;

function Trend({ chart, geometry }: { chart: AnswerChart; geometry: ChartGeometry }) {
  const { t } = useLanguage();
  const { colors } = useTheme();
  const { marks, low, high } = geometry;
  const [plot, setPlot] = useState({ x: 0, width: 0 });
  // Inspection is transient. A change to the answer restores its authored point.
  const [inspection, setInspection] = useState<{ chart: AnswerChart; index: number }>();
  const index = inspection?.chart === chart ? inspection.index : chart.selected_index;
  const current = index === undefined ? undefined : marks[index];
  const last = marks.length - 1;
  function inspect(next: number) {
    if (next !== index) setInspection({ chart, index: next });
  }
  const plotWidth = Math.max(1, plot.width - inset * 2);
  const x = (position: number) => inset + (plotWidth * position) / 100;
  const y = (position: number) => inset + ((height - inset * 2) * position) / 100;
  const scrub = horizontalScrub((offset) =>
    inspect(nearestPoint((offset - plot.x - inset) / plotWidth, marks)),
  );
  const reading =
    index === undefined ? t('answerInspect') : pointDescription(chart, index, t('answerValue'));

  return (
    <View style={{ gap: space.tiny }}>
      {current ? (
        <Reading
          mark={current}
          indicator={
            chart.selected_index !== undefined && index !== chart.selected_index
              ? t('answerPreview')
              : undefined
          }
        />
      ) : (
        <Text variant="detail" tone="secondary">
          {t('answerInspect')}
        </Text>
      )}
      <GestureDetector gesture={scrub}>
        <View
          accessible
          accessibilityRole="adjustable"
          accessibilityLabel={t('answerInspect')}
          accessibilityValue={
            index === undefined
              ? undefined
              : { text: reading, min: 1, now: index + 1, max: marks.length }
          }
          accessibilityActions={[{ name: 'increment' }, { name: 'decrement' }]}
          onAccessibilityAction={({ nativeEvent }) => {
            if (nativeEvent.actionName === 'increment') inspect(Math.min((index ?? -1) + 1, last));
            if (nativeEvent.actionName === 'decrement')
              inspect(Math.max((index ?? marks.length) - 1, 0));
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
              {[0, 50, 100].map((tick) => (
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
                  strokeOpacity={0.5}
                />
              )}
              {geometry.series.map(({ stroke, dash, samples }) => (
                <Polyline
                  key={stroke}
                  points={samples.map((p) => `${x(p.x)},${y(p.y)}`).join(' ')}
                  stroke={colors[tone[stroke]]}
                  strokeWidth={stroke === 'dashed' ? 2 : 2.5}
                  strokeDasharray={dash}
                  strokeLinejoin="round"
                  strokeLinecap="round"
                  fill="none"
                />
              ))}
              {current?.readings.map(({ stroke, y: position }) => {
                const color = colors[tone[stroke]];
                const cx = x(current.x);
                const cy = y(position);
                if (stroke === 'dotted') {
                  return (
                    <Polygon
                      key={stroke}
                      points={`${cx},${cy - 5} ${cx + 5},${cy} ${cx},${cy + 5} ${cx - 5},${cy}`}
                      fill={color}
                      stroke={colors.incoming}
                    />
                  );
                }
                const hollow = stroke === 'dashed';
                return (
                  <Circle
                    key={stroke}
                    cx={cx}
                    cy={cy}
                    r={hollow ? 5 : 4}
                    fill={hollow ? colors.incoming : color}
                    stroke={hollow ? color : colors.incoming}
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
