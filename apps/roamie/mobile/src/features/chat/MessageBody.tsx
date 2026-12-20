// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { MoreHorizontal } from 'lucide-react-native';
import { useState } from 'react';
import { View } from 'react-native';
import type { Part, PendingFile } from '../../bridge/types';
import { Markdown } from '../../design/markdown/Markdown';
import { Action } from '../../design/primitives/Action';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { radius, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatBytes } from '../../i18n/locale';
import { Attachment, AttachmentLabel } from './Attachment';

export function textOf(parts: Part[]) {
  return parts
    .map((part) =>
      part.kind === 'text' ? part.text : part.kind === 'blob' ? part.blob.name : null,
    )
    .filter(Boolean)
    .join('\n');
}

export type DisplayPart = Part | { kind: 'staged'; file: PendingFile };

export function MessageBody({
  parts,
  generation,
  user = false,
  plain = user,
  interrupted,
  quote,
  open,
}: {
  parts: DisplayPart[];
  generation: string;
  user?: boolean;
  plain?: boolean;
  interrupted?: boolean;
  quote?: string;
  open?: () => void;
}) {
  const { colors } = useTheme();
  const { t, language } = useLanguage();
  const firstFile = parts.findIndex((part) => part.kind === 'blob');
  const hasMedia = firstFile >= 0 || parts.some((part) => part.kind === 'staged');
  const fileActions = open && !parts.some((part) => part.kind === 'text' && part.text.trim());
  const [expanded, setExpanded] = useState(false);
  const limit = expanded ? parts.length : 12;
  return (
    <View
      style={{
        alignSelf: user ? 'flex-end' : 'flex-start',
        width: hasMedia ? '88%' : undefined,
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
          paddingHorizontal: user && !hasMedia ? space.regular : space.tiny,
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
          if (part.kind === 'staged') {
            return (
              <AttachmentLabel
                key={key}
                name={part.file.name ?? t('attachment')}
                mime={part.file.mime}
                detail={formatBytes(part.file.size_bytes, language)}
              />
            );
          }
          if (part.kind === 'blob') {
            const { blob_id, mime, name } = part.blob;
            return (
              <Attachment
                key={key}
                name={name ?? t('attachment')}
                mime={mime}
                detail={mime}
                generation={generation}
                kind="blob"
                id={blob_id}
                trailing={
                  fileActions && index === firstFile ? (
                    <Action icon={MoreHorizontal} iconOnly label={t('more')} onPress={open} />
                  ) : null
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
                paddingHorizontal: user && hasMedia ? space.medium : 0,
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
