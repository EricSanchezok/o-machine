// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { View } from 'react-native';
import Svg, { Path, Rect } from 'react-native-svg';
import type { LibraryItem } from '../../bridge/types';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { radius, size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatMoment } from '../../i18n/locale';
import { fileTypeLabel } from '../../media/fileType';
import { fileCaption } from './library';

function DocumentMark({ mime, large }: { mime: string; large: boolean }) {
  const { colors } = useTheme();
  const type = fileTypeLabel(mime);
  const sheet = /spreadsheet|excel|text\/csv/i.test(mime);
  const ink = sheet ? colors.live : type === 'filePdf' ? colors.danger : colors.secondary;
  const edge = large ? size.action : size.buttonFace;
  return (
    <Svg width={edge} height={edge} viewBox="0 0 32 32" fill="none">
      <Path
        d="M9 3h10l7 7v15a4 4 0 0 1-4 4H9a4 4 0 0 1-4-4V7a4 4 0 0 1 4-4Z"
        fill={ink}
        opacity={0.09}
      />
      <Path
        d="M9 3h10l7 7v15a4 4 0 0 1-4 4H9a4 4 0 0 1-4-4V7a4 4 0 0 1 4-4ZM18 4v5a2 2 0 0 0 2 2h5"
        stroke={ink}
        strokeWidth={1.8}
        strokeLinejoin="round"
      />
      {sheet ? (
        <>
          <Rect x={10} y={15} width={11} height={9} rx={1} stroke={ink} strokeWidth={1.5} />
          <Path d="M10 19h11m-7-4v9" stroke={ink} strokeWidth={1.5} />
        </>
      ) : (
        <Path
          d={
            type === 'fileAudio'
              ? 'M10 19v2m4-6v9m4-7v5m4-4v2'
              : type === 'fileVideo'
                ? 'M13 15v9l7-4.5Z'
                : 'M10 17h11m-11 5h7'
          }
          stroke={ink}
          strokeWidth={2}
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      )}
    </Svg>
  );
}

export function LibraryFile({ item, grid }: { item: LibraryItem; grid: boolean }) {
  const { language, t } = useLanguage();
  const { colors } = useTheme();
  const { label, extension } = fileCaption(item);
  const type = t(fileTypeLabel(item.blob.mime));
  const caption = extension ?? type;
  return (
    <View
      pointerEvents="none"
      style={
        grid
          ? {
              flex: 1,
              height: '100%',
              backgroundColor: colors.surface,
              overflow: 'hidden',
              borderRadius: radius.medium,
              borderWidth: 1,
              borderColor: colors.divider,
            }
          : {
              flex: 1,
              flexDirection: 'row',
              alignItems: 'center',
              gap: space.regular,
              paddingVertical: space.small,
            }
      }
    >
      <View
        style={[
          { justifyContent: 'center', alignItems: 'center' },
          grid
            ? { flex: 1, backgroundColor: colors.incoming }
            : {
                width: size.field,
                height: size.field,
                borderRadius: radius.medium,
                backgroundColor: colors.incoming,
              },
        ]}
      >
        <DocumentMark mime={item.blob.mime} large={grid} />
      </View>
      <View
        style={
          grid
            ? { paddingHorizontal: space.medium, paddingVertical: space.small, gap: space.hair }
            : { flex: 1, gap: space.tiny }
        }
      >
        <Text variant="row" numberOfLines={grid ? 1 : 2} ellipsizeMode="middle">
          {label || type}
        </Text>
        <Text variant="caption" tone="secondary" numberOfLines={1}>
          {grid ? caption : [caption, formatMoment(item.created_at_ms, language)].join(' · ')}
        </Text>
      </View>
    </View>
  );
}
