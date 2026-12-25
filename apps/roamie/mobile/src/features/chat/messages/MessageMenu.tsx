// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Copy from 'lucide-react-native/icons/copy';
import Download from 'lucide-react-native/icons/download';
import Reply from 'lucide-react-native/icons/reply';
import TextSelect from 'lucide-react-native/icons/text-select';
import Volume2 from 'lucide-react-native/icons/volume-2';
import { useState } from 'react';
import { native } from '../../../bridge/client';
import { useCommand } from '../../../bridge/operations';
import { Row } from '../../../design/primitives/Action';
import { AnchoredMenu } from '../../../design/primitives/AnchoredMenu';
import { Sheet } from '../../../design/primitives/Sheet';
import { Text } from '../../../design/primitives/Text';
import { space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { formatMoment } from '../../../i18n/locale';
import { fileDisplayName, fileKind } from '../../../media/fileType';
import { MessagePart } from './MessageBody';
import type { MessageSelection } from './MessageGesture';

export function MessageMenu({
  selection,
  generation,
  control,
  reply,
  dismiss,
}: {
  selection: MessageSelection;
  generation: string;
  control: boolean;
  reply?: (id: string) => void;
  dismiss: () => void;
}) {
  const { t, language } = useLanguage();
  const { run, busy } = useCommand();
  const [selecting, setSelecting] = useState(false);
  const { message, part, top } = selection;
  const user = message.role === 'user';
  const photo =
    part.kind === 'blob' && fileKind(part.blob.mime) === 'image' ? part.blob : undefined;
  function perform(action: () => Promise<void>) {
    void run(async () => {
      await action();
      dismiss();
    });
  }
  if (selecting && part.kind === 'text')
    return (
      <Sheet title={t('selectText')} dismiss={dismiss}>
        <Text selectable>{part.text}</Text>
      </Sheet>
    );
  return (
    <AnchoredMenu
      dismiss={dismiss}
      anchor={{
        top,
        side: user ? 'right' : 'left',
        preview: <MessagePart preview user={user} generation={generation} part={part} />,
      }}
    >
      <Text
        tone="secondary"
        variant="time"
        style={{ paddingHorizontal: space.regular, paddingVertical: space.small }}
      >
        {formatMoment(message.created_at_ms, language)}
      </Text>
      {reply && (
        <Row
          title={t('reply')}
          icon={Reply}
          disabled={busy}
          onPress={() => {
            dismiss();
            reply(message.event_id);
          }}
        />
      )}
      {part.kind === 'text' && (
        <>
          <Row
            title={t('copyMessage')}
            icon={Copy}
            disabled={busy}
            onPress={() => perform(() => native.copyText(part.text))}
          />
          <Row
            title={t('selectText')}
            icon={TextSelect}
            disabled={busy}
            onPress={() => setSelecting(true)}
          />
          {control && !user && (
            <Row
              title={t('readAloud')}
              icon={Volume2}
              disabled={busy}
              onPress={() => perform(() => native.voice(generation, 'read', message.event_id))}
            />
          )}
        </>
      )}
      {photo && (
        <>
          <Row
            title={t('copyPhoto')}
            icon={Copy}
            disabled={busy}
            onPress={() =>
              perform(() =>
                native.exportFile(
                  generation,
                  'blob',
                  photo.blob_id,
                  photo.mime,
                  fileDisplayName(photo, t),
                  'copy',
                ),
              )
            }
          />
          <Row
            title={t('savePhoto')}
            icon={Download}
            disabled={busy}
            onPress={() =>
              perform(() =>
                native.exportFile(
                  generation,
                  'blob',
                  photo.blob_id,
                  photo.mime,
                  fileDisplayName(photo, t),
                  'save',
                ),
              )
            }
          />
        </>
      )}
      {part.kind === 'blob' && !photo && (
        <Row
          title={t('openIn')}
          icon={Download}
          disabled={busy}
          onPress={() =>
            perform(() =>
              native.openFile(
                generation,
                'blob',
                part.blob.blob_id,
                part.blob.mime,
                fileDisplayName(part.blob, t),
              ),
            )
          }
        />
      )}
    </AnchoredMenu>
  );
}
