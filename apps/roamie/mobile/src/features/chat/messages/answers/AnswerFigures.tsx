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
import { ScrollView, useWindowDimensions, View } from 'react-native';
import Svg, { Polyline } from 'react-native-svg';
import { Action } from '../../../../design/primitives/Action';
import { Text } from '../../../../design/primitives/Text';
import { useTheme } from '../../../../design/Theme';
import { radius, space, typography } from '../../../../design/tokens';
import { useLanguage } from '../../../../i18n/Language';

export function Diagram({ paths }: { paths: AnswerPath[] }) {
  const { colors } = useTheme();
  const [focus, setFocus] = useState<string>();
  const { viewBox, compact, caption, lines } = diagramGeometry(paths, focus);
  return (
    <View style={{ gap: space.tiny }}>
      <Svg
        width="100%"
        height={compact ? 144 : 208}
        viewBox={viewBox}
        accessibilityRole="image"
        accessibilityLabel={caption}
      >
        {lines.map(({ key, points, closed, prominent, opacity }) => {
          const color = prominent ? colors.live : colors.secondary;
          return (
            <Polyline
              key={key}
              points={points}
              stroke={color}
              strokeWidth={prominent ? 1.3 : 1}
              strokeLinecap="round"
              strokeLinejoin="round"
              fill={closed ? color : 'none'}
              fillOpacity={0.12}
              opacity={opacity}
            />
          );
        })}
      </Svg>
      {lines.length === 1 ? (
        <Text variant="caption" tone="secondary" style={{ textAlign: 'center' }}>
          {caption}
        </Text>
      ) : (
        <ScrollView
          horizontal
          contentContainerStyle={{ gap: space.snug, flexGrow: 1, justifyContent: 'center' }}
        >
          {lines.map(({ key, label, selected }) => (
            <Action
              key={key}
              label={label}
              tone={selected ? 'primary' : 'surface'}
              style={{ paddingHorizontal: space.medium, maxWidth: 200 }}
              accessibilityState={{ selected }}
              onPress={() => setFocus(selected ? undefined : key)}
            />
          ))}
        </ScrollView>
      )}
    </View>
  );
}

// React Native has no intrinsic table layout. Size each column from all
// its cells once per result so expanding the preview never shifts a header.
function columnWidths(table: AnswerTable, fontScale: number) {
  const unit = typography.action.fontSize * 0.52 * fontScale;
  function units(text: string) {
    let count = 0;
    for (const char of text) {
      count += char.charCodeAt(0) >= 0x2e80 ? 2 : 1;
      if (count >= 12) return 12;
    }
    return count;
  }
  return table.columns.map((header, column) => {
    const count = Math.max(5, units(header), ...table.rows.map((row) => units(row[column] ?? '')));
    return Math.ceil(count * unit) + space.tiny * 2;
  });
}

export function Table({ table }: { table: AnswerTable }) {
  const [expanded, setExpanded] = useState(false);
  const { fontScale } = useWindowDimensions();
  const widths = columnWidths(table, fontScale);
  const minimum = widths.reduce((sum, value) => sum + value, 0);
  const [viewport, setViewport] = useState(0);
  const extra = Math.max(0, viewport - minimum) / Math.max(1, widths.length);
  const rows = expanded ? table.rows : table.rows.slice(0, previewRows);
  const { t } = useLanguage();
  const { colors } = useTheme();
  if (!table.rows.length) return <Text tone="secondary">{t('answerEmpty')}</Text>;
  return (
    <View style={{ gap: space.tiny }}>
      {viewport > 0 && minimum > viewport && (
        <Text variant="caption" tone="secondary">
          {t('answerScrollTable')}
        </Text>
      )}
      <ScrollView horizontal onLayout={(event) => setViewport(event.nativeEvent.layout.width)}>
        <View style={{ width: Math.max(minimum, viewport) }}>
          {[table.columns, ...rows].map((cells, index) => (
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
                  style={{
                    width: widths[column] + extra,
                    paddingHorizontal: space.tiny,
                    fontVariant: ['tabular-nums'],
                  }}
                >
                  {cell}
                </Text>
              ))}
            </View>
          ))}
        </View>
      </ScrollView>
      {table.rows.length > previewRows && (
        <Action
          label={expanded ? t('answerCollapse') : t('answerExpand', { count: table.rows.length })}
          accessibilityState={{ expanded }}
          onPress={() => setExpanded(!expanded)}
        />
      )}
      {table.total > table.rows.length && rows.length === table.rows.length && (
        <Text variant="caption" tone="secondary">
          {t('answerRowCount', { shown: table.rows.length, total: table.total })}
        </Text>
      )}
    </View>
  );
}
