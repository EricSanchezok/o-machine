// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useState } from 'react';
import { View } from 'react-native';
import { native } from '../../bridge/client';
import { useCommand } from '../../bridge/operations';
import type { Part } from '../../bridge/types';
import { Markdown } from '../../design/markdown/Markdown';
import { Attachment } from '../../design/media/Attachments';
import { Action } from '../../design/primitives/Action';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { radius, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';

export function textOf(parts: Part[]) {
  return parts
    .map((part) =>
      part.kind === 'text' ? part.text : part.kind === 'blob' ? part.blob.name : null,
    )
    .filter(Boolean)
    .join('\n');
}

export function MessageBody({
  parts,
  generation,
  user = false,
  plain = user,
  interrupted,
  quote,
  open,
}: {
  parts: Part[];
  generation: string;
  user?: boolean;
  plain?: boolean;
  interrupted?: boolean;
  quote?: string;
  open?: () => void;
}) {
  const { colors } = useTheme();
  const { t } = useLanguage();
  const { run } = useCommand();
  const [expanded, setExpanded] = useState(false);
  const limit = expanded ? parts.length : 12;
  return (
    <View
      style={{
        alignSelf: user ? 'flex-end' : 'flex-start',
        maxWidth: user ? '88%' : '98%',
        gap: space.tiny,
      }}
    >
      {quote && (
        <Text
          tone="secondary"
          variant="detail"
          numberOfLines={2}
          style={{ paddingLeft: space.small, borderLeftWidth: 3, borderLeftColor: colors.divider }}
        >
          {quote}
        </Text>
      )}
      <View
        style={{
          backgroundColor: user ? colors.raised : undefined,
          paddingVertical: open && parts.every((part) => part.kind === 'text') ? 0 : space.small,
          paddingHorizontal: user ? space.regular : space.tiny,
          borderRadius: radius.bubble,
          borderBottomRightRadius: user ? radius.small : radius.bubble,
          gap: space.small,
        }}
      >
        {parts.slice(0, limit).map((part, index) => {
          const key = part.kind + '-' + index;
          if (part.kind === 'unsupported')
            return (
              <Text key={key} tone="secondary">
                {t('unsupported')}
              </Text>
            );
          if (part.kind === 'blob') {
            const { blob_id, mime, name } = part.blob;
            return (
              <Attachment
                key={key}
                name={name ?? t('attachment')}
                mime={mime}
                detail={mime}
                open={() =>
                  run(() => native.openFile(generation, 'blob', blob_id, mime, name ?? ''))
                }
              />
            );
          }
          const content = plain ? <Text>{part.text}</Text> : <Markdown text={part.text} />;
          if (!open) return <View key={key}>{content}</View>;
          return (
            <Action
              key={key}
              label={part.text}
              onPress={open}
              onLongPress={open}
              style={{
                alignItems: 'center',
                paddingVertical: space.small,
                justifyContent: 'flex-start',
                borderRadius: radius.medium,
              }}
            >
              <View style={{ flexShrink: 1 }}>{content}</View>
            </Action>
          );
        })}
        {parts.length > limit && <Action label={t('more')} onPress={() => setExpanded(true)} />}
      </View>
      {interrupted && (
        <Text variant="caption" tone="secondary">
          {t('interrupted')}
        </Text>
      )}
    </View>
  );
}
