// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useMemo, useState } from 'react';
import { View } from 'react-native';
import { blobPhoto } from '../../../bridge/photo';
import { markdownLayout, parseMarkdown } from '../../../design/markdown/content';
import { Markdown } from '../../../design/markdown/Markdown';
import { Action, type ActionAlternatives } from '../../../design/primitives/Action';
import { Text } from '../../../design/primitives/Text';
import { useTheme } from '../../../design/Theme';
import { radius, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { fileTypeLabel } from '../../../i18n/locale';
import { Attachment, StagedAttachment } from '../media/Attachment';
import { PhotoTile } from '../media/PhotoTile';
import { PhotoViewer, type SelectedPhoto } from '../media/PhotoViewer';
import type { PhotoAnchor } from '../media/photoGeometry';
import { messageParts } from '../timeline/messageParts';
import type { QuotePreview } from '../timeline/messageText';
import type { DisplayPart } from '../timeline/outbox';
import { MessageGesture, type MessageInteraction } from './MessageGesture';
import { QuotePill } from './QuotePill';

export function MessagePart({
  generation,
  part,
  user,
  plain = user,
  interaction,
  preview = false,
  lifted,
  openPhoto,
}: {
  generation: string;
  part: DisplayPart;
  user: boolean;
  plain?: boolean;
  interaction?: MessageInteraction;
  preview?: boolean;
  lifted?: boolean;
  openPhoto?: (origin?: PhotoAnchor) => void;
}) {
  const { colors } = useTheme();
  const { t } = useLanguage();
  const formattedText = part.kind === 'text' && !plain ? part.text : undefined;
  const tokens = useMemo(
    () => (formattedText ? parseMarkdown(formattedText) : null),
    [formattedText],
  );
  const layout = markdownLayout(tokens);
  const wide =
    layout !== 'compact' ||
    part.kind === 'staged' ||
    (part.kind === 'blob' && fileTypeLabel(part.blob.mime) !== 'fileImage');
  const selectable = !interaction && !preview;
  const highlighted = interaction?.highlighted;

  if (interaction && part.kind !== 'staged') {
    return (
      <MessageGesture
        interaction={interaction}
        part={part}
        wide={wide}
        scrollable={layout === 'scrollable'}
      >
        {content}
      </MessageGesture>
    );
  }
  if (preview) return content();
  return <View style={{ maxWidth: '88%', width: wide ? '88%' : undefined }}>{content()}</View>;

  function content(alternatives?: ActionAlternatives) {
    if (part.kind === 'unsupported') return <Text tone="secondary">{t('unsupported')}</Text>;
    if (part.kind === 'staged')
      return (
        <View
          style={{ width: '100%', backgroundColor: colors.raised, borderRadius: radius.medium }}
        >
          <StagedAttachment generation={generation} file={part.file} upload={part.upload} />
        </View>
      );
    if (part.kind === 'blob') {
      const { blob_id, mime, name } = part.blob;
      if (fileTypeLabel(mime) === 'fileImage') {
        return (
          <PhotoTile
            highlighted={highlighted}
            lifted={lifted}
            alternatives={alternatives}
            photo={blobPhoto(generation, part.blob, t('fileImage'))}
            open={openPhoto}
          />
        );
      }
      return (
        <View style={{ width: '100%' }}>
          <Attachment
            alternatives={alternatives}
            name={name ?? t('attachment')}
            mime={mime}
            detail={t(fileTypeLabel(mime))}
            generation={generation}
            kind="blob"
            id={blob_id}
          />
        </View>
      );
    }
    return (
      <View
        style={{
          width: wide ? '100%' : undefined,
          maxWidth: '100%',
          paddingHorizontal: space.inset,
          paddingVertical: space.small,
          backgroundColor: user
            ? highlighted
              ? colors.outgoingFocus
              : colors.outgoing
            : highlighted
              ? colors.messageFocus
              : colors.incoming,
          borderRadius: radius.message,
        }}
      >
        {!tokens ? (
          <Text variant="message" selectable={selectable} tone={user ? 'outgoingText' : 'ink'}>
            {part.text}
          </Text>
        ) : (
          <Markdown tokens={tokens} selectable={selectable} />
        )}
      </View>
    );
  }
}

export function MessageBody({
  parts,
  generation,
  user = false,
  plain = user,
  interrupted,
  quote,
  locateQuote,
  interaction,
}: {
  parts: DisplayPart[];
  generation: string;
  user?: boolean;
  plain?: boolean;
  interrupted?: boolean;
  quote?: QuotePreview;
  locateQuote?: () => void;
  interaction?: MessageInteraction;
}) {
  const { t } = useLanguage();
  const [expanded, setExpanded] = useState(false);
  const [viewer, setViewer] = useState<SelectedPhoto>();
  const { visible, photos } = messageParts(parts, user, expanded);
  return (
    <View style={{ alignItems: user ? 'flex-end' : 'flex-start', gap: space.tiny }}>
      {quote && <QuotePill quote={quote} generation={generation} locate={locateQuote} />}
      {visible.map(({ key, part, photo }) => (
        <MessagePart
          key={key}
          generation={generation}
          part={part}
          user={user}
          plain={plain}
          interaction={interaction}
          lifted={!!photo && photo.index === interaction?.liftedPhoto}
          openPhoto={
            photo
              ? (origin) => {
                  if (interaction)
                    interaction.openPhoto({
                      ...photo,
                      origin,
                      eventId: interaction.message.event_id,
                    });
                  else setViewer({ ...photo, origin });
                }
              : undefined
          }
        />
      ))}
      {visible.length < parts.length && (
        <Action label={t('more')} onPress={() => setExpanded(true)} />
      )}
      {interrupted && (
        <Text variant="caption" tone="secondary">
          {t('interrupted')}
        </Text>
      )}
      {viewer && (
        <PhotoViewer
          photos={photos.map((blob) => blobPhoto(generation, blob, t('fileImage')))}
          selection={viewer}
          onSelect={setViewer}
          dismiss={() => setViewer(undefined)}
        />
      )}
    </View>
  );
}
