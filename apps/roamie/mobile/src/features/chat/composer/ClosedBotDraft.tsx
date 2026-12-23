// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Copy from 'lucide-react-native/icons/copy';
import FileText from 'lucide-react-native/icons/file-text';
import { useMemo, useState } from 'react';
import { native } from '../../../bridge/client';
import { useCommand } from '../../../bridge/operations';
import { Action, Row } from '../../../design/primitives/Action';
import { useDialog } from '../../../design/primitives/Dialog';
import { Sheet } from '../../../design/primitives/Sheet';
import { Text } from '../../../design/primitives/Text';
import { space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { PhotoViewer, type SelectedPhoto } from '../../../media/PhotoViewer';
import { DraftAttachments, draftPhotos } from './DraftAttachments';
import type { useEditor } from './useEditor';

interface Props {
  draft: ReturnType<typeof useEditor>;
  generation: string;
  bot: string;
  connected: boolean;
}

// Closing on another device must not strand local work. Never offer to resend
// it or move it into the main conversation.
export function ClosedBotDraft({ draft, generation, bot, connected }: Props) {
  const { t } = useLanguage();
  const [open, setOpen] = useState(false);
  const showDialog = useDialog();
  const { run, busy } = useCommand();
  const { text, locked, editor, reload, saveFailed, files, attachments, hasUnsentFiles } = draft;
  const [viewer, setViewer] = useState<SelectedPhoto>();
  const photos = useMemo(() => draftPhotos(files, generation), [files, generation]);
  const title = t(locked ? 'viewClosedReceipt' : 'viewLocalDraft');
  const detail = hasUnsentFiles
    ? t(files.length === 1 ? 'closedWithAttachment' : 'closedWithAttachments', {
        count: files.length,
      })
    : t('closed');

  function discard() {
    setOpen(false);
    showDialog(t(locked ? 'deleteRetry' : 'deleteClosedDraft'), undefined, [
      { text: t('cancel'), style: 'cancel' },
      {
        text: t('discard'),
        style: 'destructive',
        onPress: () =>
          run(async () => {
            if (locked) {
              await native.bot(generation, bot, 'release', await editor.flush());
            } else if (text) {
              editor.update({ text: '', replyTo: null });
              await editor.flush();
            }
            attachments.discardUnsent();
            await reload();
          }),
      },
    ]);
  }
  if (!text && !locked && !hasUnsentFiles)
    return (
      <Text tone="secondary" style={{ padding: space.section }}>
        {t('closed')}
      </Text>
    );

  return (
    <>
      <Row
        title={title}
        detail={detail}
        icon={FileText}
        onPress={() => setOpen(true)}
        disabled={busy}
      />
      {open && (
        <Sheet title={title} dismiss={() => setOpen(false)}>
          <Text variant="detail" tone="secondary">
            {t(locked ? 'closedDelivery' : hasUnsentFiles ? 'closedDraftFiles' : 'localDraftOnly')}
          </Text>
          {hasUnsentFiles && (
            <DraftAttachments
              generation={generation}
              files={files}
              photos={photos}
              openPhoto={setViewer}
              remove={(file) => attachments.remove(file)}
              disabled={busy}
            />
          )}
          {viewer && (
            <PhotoViewer
              photos={photos}
              selection={viewer}
              onSelect={setViewer}
              dismiss={() => setViewer(undefined)}
            />
          )}
          {!!text && (
            <>
              <Text selectable>{text}</Text>
              <Action
                label={t('copy')}
                icon={Copy}
                busy={busy}
                tone="surface"
                onPress={() =>
                  run(async () => {
                    await native.copyText(text);
                    setOpen(false);
                  })
                }
              />
            </>
          )}
          {!saveFailed && !attachments.inFlight && (!locked || connected) && (
            <Action
              label={t(locked ? 'discardRetry' : 'deleteLocalDraft')}
              tone="danger"
              disabled={busy}
              onPress={discard}
            />
          )}
        </Sheet>
      )}
    </>
  );
}
