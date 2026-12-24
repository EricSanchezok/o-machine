// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  type AnswerTable,
  drawingColors,
  type Figure,
  type FigureMark,
  figureGeometry,
  type Interaction,
  partAt,
  partOpacity,
  previewRows,
} from '@o-machine/interactive-answers';
import { useMemo, useState } from 'react';
import { ScrollView, useWindowDimensions, View } from 'react-native';
import { Gesture, GestureDetector } from 'react-native-gesture-handler';
import Svg, { Path, Text as SvgText } from 'react-native-svg';
import { Text } from '../../../../design/primitives/Text';
import { useTheme } from '../../../../design/Theme';
import { space, typography } from '../../../../design/tokens';
import { useLanguage } from '../../../../i18n/Language';
import { Disclosure, Picker } from './AnswerControls';

type MarkPalette = Record<FigureMark['color'], string>;
function Mark({
  mark,
  palette,
  selected,
}: {
  mark: FigureMark;
  palette: MarkPalette;
  selected?: string;
}) {
  if (mark.kind === 'text') {
    const { x, y, text, size: fontSize, rotation, anchor } = mark;
    // The size is in the illustration's coordinate system. Keep the same
    // weight hierarchy as other labels on the reading surface.
    const { fontWeight } =
      fontSize >= typography.action.fontSize ? typography.action : typography.caption;
    const glyphs = {
      x,
      y,
      textAnchor: anchor,
      transform: rotation ? `rotate(${rotation} ${x} ${y})` : undefined,
      fontSize,
      fontWeight,
      opacity: mark.opacity,
    };
    // Native SVG has no paint-order. Draw a fine background stroke first
    // so labels stay legible where a guide or outline passes behind them.
    return (
      <>
        {mark.halo > 0 && (
          <SvgText
            {...glyphs}
            stroke={palette.paper}
            strokeWidth={mark.halo}
            strokeLinejoin="round"
            fill={palette.paper}
          >
            {text}
          </SvgText>
        )}
        <SvgText {...glyphs} fill={palette[mark.color]}>
          {text}
        </SvgText>
      </>
    );
  }
  return (
    <Path
      d={mark.path}
      stroke={palette[mark.color]}
      strokeWidth={mark.weight}
      strokeDasharray={mark.dashed ? '5 5' : undefined}
      strokeLinecap="round"
      strokeLinejoin="round"
      fill={palette[mark.fill]}
      fillOpacity={mark.fillOpacity}
      opacity={partOpacity(mark, selected)}
    />
  );
}

export function Illustration({
  figure,
  update,
  zoom,
}: {
  figure: Figure;
  update: (event: Interaction) => void;
  zoom: boolean;
}) {
  const { colors, dark } = useTheme();
  const { t } = useLanguage();
  const geometry = useMemo(() => figureGeometry(figure), [figure]);
  const { width, height, description, parts, marks } = geometry;
  const palette = {
    ...drawingColors[dark ? 'dark' : 'light'],
    ink: colors.ink,
    muted: colors.secondary,
    paper: colors.canvas,
    none: 'none',
  };
  const [focus, setFocus] = useState<string>();
  const binding = figure.type === 'Drawing' ? figure.select : undefined;
  const current = parts.find(
    (part) => part.id === (figure.type === 'Drawing' && binding ? figure.value : focus),
  );
  const [available, setAvailable] = useState(0);
  const displayWidth = available * (zoom ? 2 : 1);
  const displayHeight = (displayWidth * height) / width;
  function choose(id?: string) {
    if (binding) {
      if (id && current?.id !== id) update({ type: 'change', id: binding, value: id });
    } else setFocus(id === current?.id ? undefined : id);
  }
  const tap = Gesture.Tap()
    .enabled(parts.length > 0)
    .maxDistance(10)
    .runOnJS(true)
    .onEnd(({ x, y }, ok) => {
      if (ok) choose(partAt(geometry, x, y, displayWidth, displayHeight));
    });
  const picture = (
    <GestureDetector gesture={tap}>
      <View
        accessible
        accessibilityRole="image"
        accessibilityLabel={description}
        style={{ width: displayWidth, height: displayHeight }}
      >
        <Svg
          width={displayWidth}
          height={displayHeight}
          accessible={false}
          pointerEvents="none"
          viewBox={`0 0 ${width} ${height}`}
        >
          {marks.map((mark, index) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: the ordered paint operations have no component state
            <Mark key={index} mark={mark} palette={palette} selected={current?.id} />
          ))}
        </Svg>
      </View>
    </GestureDetector>
  );
  return (
    <View onLayout={({ nativeEvent }) => setAvailable(nativeEvent.layout.width)}>
      {available > 0 &&
        (zoom ? (
          <ScrollView horizontal nestedScrollEnabled>
            {picture}
          </ScrollView>
        ) : (
          picture
        ))}
      {!binding &&
        parts.length > 0 &&
        (parts.length === 1 && !parts[0].note ? (
          <Text variant="caption" tone="secondary" style={{ textAlign: 'center' }}>
            {parts[0].label}
          </Text>
        ) : (
          <Picker
            label={t('answerParts')}
            value={current?.id ?? ''}
            choose={(id) => choose(id || undefined)}
            options={[
              { value: '', label: t('answerOverview') },
              ...parts.map((part) => ({ value: part.id, label: part.label })),
            ]}
          />
        ))}
      {current?.note && (
        <Text variant="detail" tone="secondary" style={{ textAlign: 'center' }}>
          {current.note}
        </Text>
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

export function Table({ table, preview }: { table: AnswerTable; preview: boolean }) {
  const [expanded, setExpanded] = useState(false);
  const { fontScale } = useWindowDimensions();
  const widths = columnWidths(table, fontScale);
  const minimum = widths.reduce((sum, value) => sum + value, 0);
  const [viewport, setViewport] = useState(0);
  const extra = Math.max(0, viewport - minimum) / Math.max(1, widths.length);
  const rows = !preview || expanded ? table.rows : table.rows.slice(0, previewRows);
  const { t } = useLanguage();
  const { colors } = useTheme();
  if (!table.rows.length) return <Text tone="secondary">{t('answerEmpty')}</Text>;
  return (
    <View style={{ gap: space.tiny }}>
      <ScrollView horizontal onLayout={(event) => setViewport(event.nativeEvent.layout.width)}>
        <View style={{ width: Math.max(minimum, viewport) }}>
          {[table.columns, ...rows].map((cells, index) => (
            // Immutable rows have no local state. Sorting replaces the whole table.
            <View
              // biome-ignore lint/suspicious/noArrayIndexKey: duplicate records are legal
              key={index}
              style={{
                flexDirection: 'row',
                paddingVertical: space.small,
                borderBottomWidth: 1,
                borderBottomColor: colors.divider,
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
      {preview && table.rows.length > previewRows && (
        <Disclosure
          title={
            expanded ? t('answerCollapse') : t('answerExpand', { count: String(table.rows.length) })
          }
          expanded={expanded}
          toggle={() => setExpanded(!expanded)}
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
