// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ArrowUp from 'lucide-react-native/icons/arrow-up';
import Camera from 'lucide-react-native/icons/camera';
import File from 'lucide-react-native/icons/file';
import ImageIcon from 'lucide-react-native/icons/image';
import Paperclip from 'lucide-react-native/icons/paperclip';
import Plus from 'lucide-react-native/icons/plus';
import Reply from 'lucide-react-native/icons/reply';
import Square from 'lucide-react-native/icons/square';
import { useEffect, useMemo, useRef, useState } from 'react';
import { Keyboard, useWindowDimensions, View } from 'react-native';
import Animated, { FadeIn, ZoomIn } from 'react-native-reanimated';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { native } from '../../../bridge/client';
import { draftTextLimit, type Editor } from '../../../bridge/editor';
import { useCommand } from '../../../bridge/operations';
import type { Draft, InputSource, LocalFile } from '../../../bridge/types';
import { Action, Row } from '../../../design/primitives/Action';
import { AnchoredMenu } from '../../../design/primitives/AnchoredMenu';
import { useDialog } from '../../../design/primitives/Dialog';
import { Field } from '../../../design/primitives/Field';
import { useKeyboardLayout } from '../../../design/primitives/keyboard';
import { Sheet } from '../../../design/primitives/Sheet';
import { Text } from '../../../design/primitives/Text';
import { useTheme } from '../../../design/Theme';
import {
  floatingSurface,
  isNarrowColumn,
  motion,
  radius,
  size,
  space,
} from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { PhotoViewer, type SelectedPhoto } from '../media/PhotoViewer';
import { QuotePill } from '../messages/QuotePill';
import type { QuotePreview } from '../timeline/messageText';
import { DraftAttachments, draftPhotos } from './DraftAttachments';
import { PushToTalk, type RecordingOptions, type RecordingState } from './PushToTalk';

type ComposerProps = {
  generation: string;
  bot: string | null;
  editor: Editor;
  placeholder: string;
  submitted: () => void;
  control: boolean;
  text: string;
  change: (text: string) => void;
  quote?: QuotePreview;
  unquote: () => void;
  reload: () => Promise<Draft | undefined>;
  canSubmit: boolean;
  ready: boolean;
  saveFailed: boolean;
  locked: boolean;
  recordingOptions?: RecordingOptions;
  locateQuote?: () => void;
  focusRequest?: number;
  playing?: boolean;
  stopBot?: () => void;
};

export function Composer(props: ComposerProps) {
  const { generation, bot, editor, control, quote, locked, recordingOptions, text } = props;
  const { colors, reduceMotion } = useTheme();
  const insets = useSafeAreaInsets();
  const { width, fontScale } = useWindowDimensions();
  const { compact, constrained } = useKeyboardLayout();
  const shortHint = isNarrowColumn(width, fontScale) || props.placeholder.length > 30;
  const { t } = useLanguage();
  const showDialog = useDialog();
  const { busy, run } = useCommand();
  const [files, setFiles] = useState<LocalFile[]>([]);
  // The strip moves into a review sheet in compact layouts. Its selected
  // image must survive that move and rebind to the current generation.
  const [viewer, setViewer] = useState<SelectedPhoto>();
  const photos = useMemo(() => draftPhotos(files, generation), [files, generation]);
  const [sheet, setSheet] = useState<'add' | 'review'>();
  const [original, setOriginal] = useState(false);
  const [picking, setPicking] = useState(false);
  const [recordingState, setRecordingState] = useState<RecordingState>('idle');
  const recording = recordingState !== 'idle';
  const owned = useMemo(() => new Set<string>(), []);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      for (const id of owned) native.releaseFile(id);
      owned.clear();
    };
  }, [owned]);
  const selection = [
    quote && t('reply'),
    files.length > 0 && t('selectedFiles', { count: files.length }),
  ]
    .filter(Boolean)
    .join(' · ');
  useEffect(() => {
    if (props.saveFailed || locked || recording) Keyboard.dismiss();
  }, [props.saveFailed, locked, recording]);

  const hasMessage = !!text.trim() || files.length > 0;
  const disabled = busy || !props.ready || recording;

  useEffect(() => {
    if (sheet === 'review' && !selection) setSheet(undefined);
  }, [selection, sheet]);

  function pick(source: InputSource) {
    setSheet(undefined);
    void run(async () => {
      setPicking(true);
      const received = await native.pick(source).finally(() => {
        if (mounted.current) setPicking(false);
      });
      for (const file of received) {
        if (mounted.current) owned.add(file.id);
        else native.releaseFile(file.id);
      }
      if (mounted.current) setFiles((previous) => previous.concat(received));
    });
  }

  function remove(file: LocalFile) {
    if (!owned.delete(file.id)) return;
    native.releaseFile(file.id);
    setFiles((previous) => previous.filter((item) => item.id !== file.id));
  }

  function submit() {
    void run(async () => {
      // Transfer ownership synchronously, before even flushing the editor.
      // Unmount may release unsent files but must not race native staging.
      const ids = locked ? [] : files.map((file) => file.id);
      for (const id of ids) owned.delete(id);
      let consumed = false;
      let submittedRevision: string | undefined;
      try {
        try {
          await editor.submit((revision) => {
            submittedRevision = revision;
            return native.submit(generation, bot, revision, ids, original);
          });
          consumed = true;
          if (mounted.current) props.submitted();
        } finally {
          if (submittedRevision && mounted.current) {
            // A reserved instruction owns the uploads even if its receipt was lost.
            const draft = await props.reload();
            if (draft && (draft.awaitingReceipt || draft.revision !== submittedRevision))
              consumed = true;
          }
        }
      } finally {
        if (consumed || !mounted.current) {
          for (const id of ids) native.releaseFile(id);
          if (mounted.current)
            setFiles((current) => current.filter((file) => !ids.includes(file.id)));
        } else {
          for (const id of ids) owned.add(id);
        }
      }
    });
  }

  function reviewSelection() {
    Keyboard.dismiss();
    setSheet('review');
  }

  const selectionDetails = (
    <>
      {quote && (
        <QuotePill
          quote={quote}
          generation={generation}
          locate={props.locateQuote}
          disabled={disabled}
          remove={props.unquote}
        />
      )}
      {files.length > 0 && (
        <DraftAttachments
          generation={generation}
          files={files}
          photos={photos}
          openPhoto={(photo) => {
            Keyboard.dismiss();
            setViewer(photo);
          }}
          original={original}
          changeOriginal={setOriginal}
          remove={remove}
          disabled={disabled}
        />
      )}
    </>
  );
  const showSelection = !constrained && !!selection && (!compact || !files.length);
  // Let a Bot instruction use the entire first line. Keep the same native
  // text field mounted when a keyboard or a narrow window collapses the bar.
  const stacked = !!bot && !compact && !locked;
  const showSend = hasMessage || locked || (!recordingOptions && !props.playing);
  return (
    <View
      style={{
        paddingHorizontal: stacked ? space.small : space.regular,
        paddingVertical: constrained ? space.tiny : space.small,
      }}
    >
      {props.saveFailed && (
        <View style={{ gap: space.tiny }}>
          <Text tone="danger" variant="detail">
            {t('saveProblem')}
          </Text>
          <View style={{ flexDirection: 'row', flexWrap: 'wrap' }}>
            {!!text && (
              <Action label={t('copy')} onPress={() => run(() => native.copyText(text))} />
            )}
            <Action
              label={t('reloadDraft')}
              onPress={() =>
                showDialog(t('replaceDraft'), undefined, [
                  { text: t('cancel'), style: 'cancel' },
                  { text: t('reloadDraft'), onPress: () => run(props.reload) },
                ])
              }
            />
          </View>
        </View>
      )}
      {locked && bot && (
        <View style={{ gap: space.small }}>
          <Text tone="secondary">{t('unconfirmed')}</Text>
          <Action
            tone="danger"
            label={t('discardRetry')}
            disabled={busy || !props.canSubmit}
            onPress={() =>
              showDialog(t('deleteRetry'), undefined, [
                { text: t('cancel'), style: 'cancel' },
                {
                  text: t('discard'),
                  style: 'destructive',
                  onPress: () =>
                    run(async () => {
                      await native.bot(generation, bot, 'release', await editor.flush());
                      await props.reload();
                    }),
                },
              ])
            }
          />
        </View>
      )}
      {(recordingState === 'release' || recordingState === 'releaseCancel') && (
        <Text
          testID={recordingState === 'releaseCancel' ? 'cancel-on-release' : 'send-on-release'}
          tone={recordingState === 'releaseCancel' ? 'danger' : 'live'}
          variant="detail"
          accessibilityLiveRegion="polite"
          style={{ padding: space.small, textAlign: 'center' }}
        >
          {t(recordingState)}
        </Text>
      )}
      <View
        style={[floatingSurface(colors), { borderRadius: stacked ? radius.bubble : radius.sheet }]}
      >
        {showSelection && (
          <Animated.View
            entering={reduceMotion ? undefined : FadeIn.duration(motion.fade)}
            style={{ paddingTop: space.small, paddingHorizontal: space.small, gap: space.tiny }}
          >
            {selectionDetails}
          </Animated.View>
        )}
        <View
          style={{
            flexDirection: stacked ? 'column' : 'row',
            alignItems: 'flex-end',
            paddingHorizontal: space.hair,
          }}
        >
          {!showSelection && selection ? (
            <Action
              iconOnly
              insetIcon={!files.length}
              tone="surface"
              icon={files.length ? Paperclip : Reply}
              label={selection}
              testID="review-selection"
              style={files.length ? { paddingHorizontal: space.small, gap: space.tiny } : undefined}
              onPress={reviewSelection}
            >
              {files.length ? (
                <Text variant="caption" numberOfLines={1}>
                  {files.length}
                </Text>
              ) : null}
            </Action>
          ) : (
            control &&
            !locked && (
              <Action
                label={t('add')}
                iconOnly
                insetIcon
                icon={Plus}
                tone="surface"
                disabled={disabled}
                busy={picking}
                testID="add-attachment"
                style={stacked ? { position: 'absolute', bottom: 0, left: space.hair } : undefined}
                onPress={() => {
                  Keyboard.dismiss();
                  setSheet('add');
                }}
              />
            )
          )}
          <Field
            label={props.placeholder}
            placeholder={shortHint ? t('messageHint') : props.placeholder}
            value={text}
            onChangeText={props.change}
            embedded
            multiline
            testID="composer"
            focusRequest={props.focusRequest}
            maxLength={draftTextLimit}
            editable={!disabled && !locked}
            style={{
              flex: stacked ? undefined : 1,
              alignSelf: stacked ? 'stretch' : undefined,
              minHeight: size.action,
              maxHeight: size.action * (constrained ? 1 : compact ? 1.75 : 3),
              paddingVertical: space.small,
              paddingLeft: !stacked && control && !locked ? 0 : space.regular,
              paddingRight: stacked ? space.regular : space.tiny,
            }}
          />
          {props.stopBot && !hasMessage && !locked ? (
            <Action
              iconOnly
              insetIcon
              icon={Square}
              tone="primary"
              label={t('stop')}
              disabled={busy}
              onPress={props.stopBot}
            />
          ) : showSend ? (
            <Animated.View entering={reduceMotion ? undefined : ZoomIn.duration(motion.fade)}>
              <Action
                label={t(locked ? 'retry' : 'send')}
                testID="send"
                iconOnly
                insetIcon
                icon={ArrowUp}
                tone="primary"
                busy={busy}
                disabled={
                  disabled || !props.canSubmit || props.saveFailed || (!hasMessage && !locked)
                }
                onPress={submit}
              />
            </Animated.View>
          ) : props.playing ? (
            <Action
              iconOnly
              insetIcon
              icon={Square}
              tone="primary"
              label={t('stopPlayback')}
              disabled={disabled}
              onPress={() => run(() => native.voice(generation, 'cancel', ''))}
            />
          ) : (
            recordingOptions && (
              <PushToTalk
                generation={generation}
                {...recordingOptions}
                disabled={busy || !props.ready}
                state={recordingState}
                feedback={setRecordingState}
              />
            )
          )}
        </View>
      </View>
      {sheet === 'review' && !!selection && (
        <Sheet title={selection} dismiss={() => setSheet(undefined)}>
          {selectionDetails}
          {control && !locked && (
            <Action
              label={t('add')}
              icon={Plus}
              disabled={disabled}
              onPress={() => setSheet('add')}
            />
          )}
        </Sheet>
      )}
      {viewer && (
        <PhotoViewer
          photos={photos}
          selection={viewer}
          onSelect={setViewer}
          dismiss={() => setViewer(undefined)}
        />
      )}
      {sheet === 'add' && (
        <AnchoredMenu
          anchor={{ bottom: insets.bottom + size.action + space.large }}
          dismiss={() => setSheet(undefined)}
        >
          <Row title={t('photo')} icon={ImageIcon} onPress={() => pick('photo')} />
          <Row title={t('camera')} icon={Camera} onPress={() => pick('camera')} />
          <Row title={t('file')} icon={File} onPress={() => pick('file')} />
        </AnchoredMenu>
      )}
    </View>
  );
}
