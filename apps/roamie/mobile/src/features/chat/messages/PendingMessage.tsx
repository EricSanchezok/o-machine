// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Trash2 from 'lucide-react-native/icons/trash';
import { View } from 'react-native';
import { request } from '../../../bridge/client';
import { useCommand } from '../../../bridge/operations';
import { Action } from '../../../design/primitives/Action';
import { useDialog } from '../../../design/primitives/Dialog';
import { Text } from '../../../design/primitives/Text';
import { space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import type { QuotePreview } from '../timeline/messageText';
import type { PendingRow } from '../timeline/outbox';
import { MessageBody } from './MessageBody';

export function PendingMessage({
  row,
  generation,
  quote,
  locateQuote,
}: {
  row: PendingRow;
  generation: string;
  quote?: QuotePreview;
  locateQuote?: () => void;
}) {
  const { t } = useLanguage();
  const showDialog = useDialog();
  const { run, busy } = useCommand();
  const canDiscard = row.delivery === 'queued' || row.delivery === 'rejected';

  const uploadFailed = row.parts.some((part) => part.kind === 'staged' && part.upload?.error);
  const failed = uploadFailed || row.delivery === 'rejected';

  function confirmDiscard() {
    showDialog(t('discard'), t('discardMessage'), [
      { text: t('cancel'), style: 'cancel' },
      {
        text: t('discard'),
        style: 'destructive',
        onPress: () => run(() => request(generation, 'discard_message', { message: row.id })),
      },
    ]);
  }

  return (
    <View style={{ gap: space.tiny }}>
      <MessageBody
        user
        generation={generation}
        parts={row.parts}
        quote={quote}
        locateQuote={locateQuote}
      />
      {(canDiscard || failed || row.delivery === 'outcome_unknown') && (
        <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'flex-end' }}>
          <Text variant="caption" tone={failed ? 'danger' : 'secondary'} style={{ flexShrink: 1 }}>
            {t(uploadFailed ? 'uploadFailed' : row.delivery)}
          </Text>
          {canDiscard && (
            <Action
              icon={Trash2}
              iconOnly
              busy={busy}
              label={t('discard')}
              onPress={confirmDiscard}
            />
          )}
        </View>
      )}
    </View>
  );
}
