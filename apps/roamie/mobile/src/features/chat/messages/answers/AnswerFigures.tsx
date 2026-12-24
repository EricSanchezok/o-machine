// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  type AnswerChart,
  type AnswerPath,
  type AnswerTable,
  chartGeometry,
} from '@o-machine/interactive-answers';
import { ScrollView, View } from 'react-native';
import Svg, { Circle, Line, Polyline, Rect } from 'react-native-svg';
import { Text } from '../../../../design/primitives/Text';
import { useTheme } from '../../../../design/Theme';
import { radius, space } from '../../../../design/tokens';
import { useLanguage } from '../../../../i18n/Language';

export function Chart({ chart }: { chart: AnswerChart }) {
  const { colors } = useTheme();
  const { t } = useLanguage();
  const { marks, baseline, stride } = chartGeometry(chart.points);
  if (!marks.length) return <Text tone="secondary">{t('answerEmpty')}</Text>;
  const width = Math.max(240, marks.length * 70);
  const x = (position: number) => (width * position) / 100;
  return (
    <ScrollView
      horizontal
      showsHorizontalScrollIndicator={marks.length > 4}
      contentContainerStyle={{ flexGrow: 1 }}
    >
      <View style={{ flexGrow: 1, minWidth: width, gap: space.tiny }}>
        <Svg
          height={126}
          width="100%"
          viewBox={`0 0 ${width} 100`}
          preserveAspectRatio="none"
          accessible={false}
        >
          <Line
            x1={0}
            x2={width}
            y1={baseline}
            y2={baseline}
            stroke={colors.secondary}
            strokeWidth={1}
          />
          {chart.style === 'line' && (
            <Polyline
              points={marks.map((p) => `${x(p.x)},${p.y}`).join(' ')}
              fill="none"
              stroke={colors.live}
              strokeWidth={2.5}
            />
          )}
          {marks.map((point) =>
            chart.style === 'line' ? (
              <Circle key={point.x} cx={x(point.x)} cy={point.y} r={3} fill={colors.live} />
            ) : (
              <Rect
                key={point.x}
                x={x(point.x - stride * 0.28)}
                y={Math.min(point.y, baseline)}
                height={Math.abs(point.y - baseline)}
                width={x(stride * 0.56)}
                rx={4}
                fill={colors.live}
              />
            ),
          )}
        </Svg>
        <View style={{ flexDirection: 'row' }}>
          {marks.map((point) => (
            <View
              key={point.x}
              style={{ flex: 1, alignItems: 'center', paddingHorizontal: space.tiny }}
            >
              <Text variant="caption" numberOfLines={2} tone="secondary">
                {point.label}
              </Text>
              <Text variant="row" style={{ fontVariant: ['tabular-nums'] }}>
                {String(point.value)}
              </Text>
            </View>
          ))}
        </View>
      </View>
    </ScrollView>
  );
}

export function Diagram({ path }: { path: AnswerPath }) {
  const { colors } = useTheme();
  return (
    <View style={{ gap: space.tiny }}>
      <Svg
        width="100%"
        height={210}
        viewBox="-2 -2 104 104"
        accessibilityRole="image"
        accessibilityLabel={path.label}
      >
        <Polyline
          points={path.points.map(([x, y]) => `${x},${y}`).join(' ')}
          stroke={colors.live}
          strokeWidth={1.3}
          strokeLinecap="round"
          strokeLinejoin="round"
          fill="none"
        />
      </Svg>
      <Text variant="caption" tone="secondary" style={{ textAlign: 'center' }}>
        {path.label}
      </Text>
    </View>
  );
}

export function Table({ table }: { table: AnswerTable }) {
  const { t } = useLanguage();
  const { colors } = useTheme();
  if (!table.rows.length) return <Text tone="secondary">{t('answerEmpty')}</Text>;
  return (
    <View style={{ gap: space.tiny }}>
      <ScrollView horizontal contentContainerStyle={{ flexGrow: 1 }}>
        <View style={{ flexGrow: 1, minWidth: Math.max(144, table.columns.length * 110) }}>
          {[table.columns, ...table.rows].map((cells, index) => (
            // Immutable rows have no local state. Sorting replaces the whole table.
            <View
              // biome-ignore lint/suspicious/noArrayIndexKey: duplicate records are legal
              key={index}
              style={{
                flexDirection: 'row',
                borderRadius: radius.small,
                paddingVertical: space.small,
                backgroundColor: index % 2 === 0 ? colors.canvas : undefined,
              }}
            >
              {cells.map((cell, column) => (
                <Text
                  key={table.columns[column]}
                  variant={index === 0 ? 'action' : 'detail'}
                  style={{ flex: 1, paddingHorizontal: space.small }}
                >
                  {cell}
                </Text>
              ))}
            </View>
          ))}
        </View>
      </ScrollView>
      {table.total > table.rows.length && (
        <Text variant="caption" tone="secondary">
          {t('answerRowCount', { shown: table.rows.length, total: table.total })}
        </Text>
      )}
    </View>
  );
}
