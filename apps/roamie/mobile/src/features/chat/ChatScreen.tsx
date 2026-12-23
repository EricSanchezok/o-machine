// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Reply from 'lucide-react-native/icons/reply';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { Keyboard } from 'react-native';
import { useCallCountdown, useCallStatus } from '../../bridge/audio';
import { blobPhoto } from '../../bridge/photo';
import type { DevicePreferences, LibraryItem } from '../../bridge/types';
import { useDialog } from '../../design/primitives/Dialog';
import { useKeyboardLayout } from '../../design/primitives/keyboard';
import { Page } from '../../design/primitives/Page';
import { useLanguage } from '../../i18n/Language';
import { fileTypeLabel } from '../../i18n/locale';
import { PhotoViewer } from '../../media/PhotoViewer';
import { ConversationFeed, type ConversationProps } from './ConversationFeed';
import { CallStrip, conversationStatus } from './ConversationHeader';
import { Composer } from './composer/Composer';
import { useEditor } from './composer/useEditor';
import type { SelectedMessagePhoto } from './messages/MessageGesture';
import { NotificationOffer } from './NotificationOffer';
import { conversationTimeline } from './timeline/conversation';
import { messageParts } from './timeline/messageParts';
import { quoteLookup } from './timeline/messageText';
import { useConversationList } from './timeline/useConversationList';

// The conversation owns presentation only. See ADR 0070 for gesture and
// visual references, the boundary with Activity and event-level replies.
export function ChatScreen({
  preferences,
  notifications,
  library,
  pendingAttachment,
  attachmentHandled,
  ...conversation
}: ConversationProps & {
  preferences: DevicePreferences;
  notifications: () => void;
  library: () => void;
  pendingAttachment?: LibraryItem;
  attachmentHandled: () => void;
}) {
  const { home, locate, voice } = conversation;
  const { session, machine, uploads } = home;
  const { generation, environment, messages } = session;
  const { t } = useLanguage();
  const { constrained } = useKeyboardLayout();
  const editor = useEditor(home.active, null);
  const dialog = useDialog();
  const { attachments } = editor;
  useEffect(() => {
    if (!pendingAttachment || !conversation.visible) return;
    if (!attachments.attach(pendingAttachment, t(fileTypeLabel(pendingAttachment.blob.mime))))
      dialog(t('fileLimit'));
    attachmentHandled();
  }, [pendingAttachment, conversation.visible, attachments, t, dialog, attachmentHandled]);
  const callStatus = useCallStatus(session);
  const seconds = useCallCountdown(constrained && callStatus === 'listening');
  const status = conversationStatus(session);
  const quote = useMemo(() => quoteLookup(messages, t), [messages, t]);
  const { rows, preparingReply } = useMemo(
    () => conversationTimeline(session, uploads),
    [session, uploads],
  );
  const viewport = useConversationList(rows);
  const [focusRequest, setFocusRequest] = useState(0);
  const { reply: quoteMessage, replyTo } = editor;
  const reply = useCallback(
    (eventId: string) => {
      quoteMessage(eventId);
      setFocusRequest((current) => current + 1);
    },
    [quoteMessage],
  );
  // Own the selection outside the virtualized row, in the same window as the
  // conversation. A native dialog would take focus away from the live chat
  // and could briefly activate Android's Overview protection.
  const [selection, setSelection] = useState<SelectedMessagePhoto>();
  const openPhoto = useCallback((photo: SelectedMessagePhoto) => {
    Keyboard.dismiss();
    setSelection(photo);
  }, []);
  const selected = selection && messages.find((item) => item.event_id === selection.eventId);
  useEffect(() => {
    if (!selected || conversation.target) setSelection(undefined);
  }, [selected, conversation.target]);
  const canReply = editor.ready && !editor.locked && !editor.saveFailed;
  const compactTitle = constrained
    ? [
        seconds && t('utteranceRemaining', { count: seconds }),
        machine.label,
        status !== 'connected' && t(status),
        !seconds && callStatus && t(callStatus),
      ]
        .filter(Boolean)
        .join(' · ')
    : undefined;
  return (
    <>
      <Page scroll={false} title={compactTitle}>
        <ConversationFeed
          {...conversation}
          openPhoto={openPhoto}
          preview={conversation.visible ? selection : undefined}
          viewport={viewport}
          preparingReply={preparingReply}
          quote={quote}
          reply={canReply ? reply : undefined}
        />
        {callStatus && !constrained && (
          <CallStrip generation={generation} status={callStatus} voice={voice} />
        )}
        {machine.control && (
          <NotificationOffer
            key={generation}
            generation={generation}
            visible={
              conversation.visible &&
              !callStatus &&
              !constrained &&
              !selected &&
              status === 'connected' &&
              session.voice.capture.state === 'idle'
            }
            openSettings={notifications}
          />
        )}
        <Composer
          {...editor}
          bot={null}
          library={library}
          canSubmit
          generation={generation}
          control={machine.control}
          quote={quote(replyTo)}
          locateQuote={replyTo ? () => locate(replyTo) : undefined}
          focusRequest={focusRequest}
          submitted={viewport.goToLatest}
          placeholder={t('ask', { name: machine.label })}
          playing={!callStatus && session.voice.playback.state === 'playing'}
          recordingOptions={
            machine.control && !callStatus
              ? {
                  input: preferences.voiceInput,
                  capture: session.voice.capture,
                  microphonePermitted: environment.device.voice.microphone_permitted,
                }
              : undefined
          }
        />
      </Page>
      {selected && selection && conversation.visible && (
        <PhotoViewer
          photos={messageParts(selected.parts, selected.role === 'user', true).photos.map((blob) =>
            blobPhoto(generation, blob, t('fileImage')),
          )}
          selection={selection}
          onSelect={(photo) => setSelection({ ...photo, eventId: selected.event_id })}
          primaryAction={
            canReply
              ? {
                  label: t('replyToPhoto'),
                  testID: 'reply-to-photo',
                  icon: Reply,
                  onPress: () => {
                    setSelection(undefined);
                    reply(selected.event_id);
                  },
                }
              : undefined
          }
          dismiss={() => setSelection(undefined)}
        />
      )}
    </>
  );
}
