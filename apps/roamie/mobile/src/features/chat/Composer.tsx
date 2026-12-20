// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ArrowUp from 'lucide-react-native/icons/arrow-up';
import AudioLines from 'lucide-react-native/icons/audio-lines';
import Camera from 'lucide-react-native/icons/camera';
import File from 'lucide-react-native/icons/file';
import ImageIcon from 'lucide-react-native/icons/image';
import Paperclip from 'lucide-react-native/icons/paperclip';
import Plus from 'lucide-react-native/icons/plus';
import Reply from 'lucide-react-native/icons/reply';
import Square from 'lucide-react-native/icons/square';
import X from 'lucide-react-native/icons/x';
import { useEffect, useMemo, useRef, useState } from 'react';
import { Keyboard, ScrollView, useWindowDimensions, View } from 'react-native';
import { native } from '../../bridge/client';
import type { Editor } from '../../bridge/editor';
import { useCommand } from '../../bridge/operations';
import type { Draft, InputSource, LocalFile } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Field } from '../../design/primitives/Field';
import { Sheet, useKeyboardLayout } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { ToggleRow } from '../../design/primitives/ToggleRow';
import { useTheme } from '../../design/Theme';
import { radius, size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatBytes } from '../../i18n/locale';
import { Attachment } from './Attachment';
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
  quote?: string;
  unquote: () => void;
  reload: () => Promise<Draft | undefined>;
  canSubmit: boolean;
  ready: boolean;
  saveFailed: boolean;
  locked: boolean;
  recordingOptions?: RecordingOptions;
  voice?: () => void;
  playing?: boolean;
};

export function Composer(props: ComposerProps) {
  const { generation, bot, editor, control, quote, locked, voice, recordingOptions, text } = props;
  const { colors } = useTheme();
  const { width, fontScale } = useWindowDimensions();
  const { compact, constrained } = useKeyboardLayout();
  const shortHint = width / fontScale < 340 || props.placeholder.length > 30;
  const { t, language } = useLanguage();
  const showDialog = useDialog();
  const { busy, run } = useCommand();
  const [files, setFiles] = useState<LocalFile[]>([]);
  const [sheet, setSheet] = useState<'add' | 'review'>();
  const [original, setOriginal] = useState(false);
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
      const received = await native.pick(source);
      for (const file of received) {
        if (mounted.current) owned.add(file.id);
        else native.releaseFile(file.id);
      }
      if (mounted.current) setFiles((previous) => previous.concat(received));
    });
  }

  function remove(file: LocalFile) {
    native.releaseFile(file.id);
    owned.delete(file.id);
    setFiles((previous) => previous.filter((item) => item.id !== file.id));
  }

  function submit() {
    void run(async () => {
      const revision = await editor.flush();
      try {
        await native.submit(
          generation,
          bot,
          revision,
          locked ? [] : files.map((file) => file.id),
          original,
        );
        props.submitted();
      } finally {
        // A reserved Bot instruction already owns the uploaded parts, even
        // when its receipt was lost. A retry must reuse those exact parts.
        const current = await props.reload();
        if (current && (current.awaitingReceipt || current.revision !== revision)) {
          files.forEach(remove);
        }
      }
    });
  }

  function reviewSelection() {
    Keyboard.dismiss();
    setSheet('review');
  }

  const reply = quote ? (
    <Row
      title={quote}
      titleLines={compact && sheet !== 'review' ? 1 : 2}
      style={{ backgroundColor: colors.raised }}
      disabled={busy}
      accessibilityHint={t('cancel')}
      onPress={props.unquote}
      trailing={<X size={size.smallIcon} color={colors.secondary} />}
    />
  ) : null;
  const selectionDetails = (
    <>
      {reply}
      {files.map((file) => (
        <Attachment
          key={file.id}
          generation={generation}
          id={file.id}
          kind="local"
          compact
          name={file.name}
          mime={file.mime}
          detail={formatBytes(file.bytes, language)}
          trailing={
            <Action
              iconOnly
              icon={X}
              disabled={busy}
              label={t('removeFile', { name: file.name })}
              onPress={() => remove(file)}
            />
          }
        />
      ))}

      {files.some((file) => file.photo) && (
        <ToggleRow title={t('original')} checked={original} change={setOriginal} disabled={busy} />
      )}
    </>
  );

  return (
    <View
      style={{
        paddingHorizontal: space.medium,
        paddingVertical: constrained ? space.tiny : space.small,
      }}
    >
      {!constrained &&
        (files.length === 0 ? (
          reply
        ) : compact ? (
          <Action label={selection} onPress={reviewSelection} icon={Paperclip} />
        ) : (
          <ScrollView
            keyboardShouldPersistTaps="handled"
            style={{ maxHeight: size.field * 4 }}
            contentContainerStyle={{ gap: space.tiny, paddingBottom: space.small }}
          >
            {selectionDetails}
          </ScrollView>
        ))}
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
        style={{
          flexDirection: 'row',
          alignItems: 'flex-end',
          backgroundColor: colors.surface,
          borderRadius: radius.sheet,
          padding: space.tiny,
          shadowColor: colors.shadow,
          shadowOffset: { width: 0, height: 3 },
          shadowOpacity: 0.12,
          shadowRadius: 12,
          elevation: 5,
        }}
      >
        {constrained && selection ? (
          <Action
            iconOnly
            icon={files.length ? Paperclip : Reply}
            label={selection}
            onPress={reviewSelection}
          />
        ) : (
          control &&
          !locked && (
            <Action
              label={t('add')}
              iconOnly
              icon={Plus}
              disabled={disabled}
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
          maxLength={60000}
          editable={!disabled && !locked}
          style={{
            flex: 1,
            minHeight: size.action,
            maxHeight: size.action * (constrained ? 1 : compact ? 1.75 : 3),
            paddingVertical: compact ? space.small : space.medium,
          }}
        />
        {hasMessage || locked || !voice ? (
          <Action
            label={t(locked ? 'retry' : 'send')}
            testID="send"
            iconOnly
            icon={ArrowUp}
            tone="primary"
            busy={busy}
            disabled={disabled || !props.canSubmit || props.saveFailed || (!hasMessage && !locked)}
            onPress={submit}
          />
        ) : (
          <>
            {recordingOptions && !props.playing && (
              <PushToTalk
                generation={generation}
                {...recordingOptions}
                disabled={busy || !props.ready}
                state={recordingState}
                feedback={setRecordingState}
              />
            )}
            <Action
              iconOnly
              icon={props.playing ? Square : AudioLines}
              tone="primary"
              label={t(props.playing ? 'stopPlayback' : 'handsFree')}
              disabled={disabled}
              onPress={
                props.playing ? () => run(() => native.voice(generation, 'cancel', '')) : voice
              }
            />
          </>
        )}
      </View>
      {sheet === 'review' && !!selection && (
        <Sheet title={selection} dismiss={() => setSheet(undefined)}>
          {selectionDetails}
        </Sheet>
      )}
      {sheet === 'add' && (
        <Sheet title={t('add')} dismiss={() => setSheet(undefined)}>
          <Row title={t('camera')} icon={Camera} onPress={() => pick('camera')} />
          <Row title={t('photo')} icon={ImageIcon} onPress={() => pick('photo')} />
          <Row title={t('file')} icon={File} onPress={() => pick('file')} />
        </Sheet>
      )}
    </View>
  );
}
