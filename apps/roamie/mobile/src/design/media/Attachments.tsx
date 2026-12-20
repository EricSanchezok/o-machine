// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { FileText, Image as ImageIcon, Music2, Play } from 'lucide-react-native';
import type { ReactNode } from 'react';
import { View } from 'react-native';
import { Row } from '../primitives/Action';
import { useTheme } from '../Theme';
import { radius, space } from '../tokens';

export function Attachment({
  name,
  mime,
  detail,
  open,
  trailing,
}: {
  name: string;
  mime: string;
  detail?: string;
  open: () => void;
  trailing?: ReactNode;
}) {
  const { colors } = useTheme();
  const kind = mime.split('/')[0];
  const icon =
    kind === 'image' ? ImageIcon : kind === 'video' ? Play : kind === 'audio' ? Music2 : FileText;
  return (
    <View
      style={{
        backgroundColor: colors.raised,
        flexDirection: 'row',
        alignItems: 'center',
        paddingRight: trailing ? space.tiny : 0,
        borderRadius: radius.medium,
      }}
    >
      <Row title={name} detail={detail} icon={icon} onPress={open} style={{ flex: 1 }} />
      {trailing}
    </View>
  );
}
