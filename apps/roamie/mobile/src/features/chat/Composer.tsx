// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  ArrowUp,
  AudioLines,
  Camera,
  File,
  Image as ImageIcon,
  Plus,
  Square,
  X,
} from 'lucide-react-native';
import { useEffect, useMemo, useRef, useState } from 'react';
import { Keyboard, ScrollView, useWindowDimensions, View } from 'react-native';
import { native } from '../../bridge/client';
import type { Editor } from '../../bridge/editor';
import { useCommand } from '../../bridge/operations';
import type { Draft, InputSource, LocalFile } from '../../bridge/types';
import { Attachment } from '../../design/media/Attachments';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Field } from '../../design/primitives/Field';
import { Sheet, useKeyboardVisible } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { radius, size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatBytes } from '../../i18n/locale';

import { type HoldState, HoldToTalk } from './HoldToTalk';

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
  voiceInput?: 'dictation' | 'audio_message';
  voice?: () => void;
  playing?: boolean;
};

export function Composer(props: ComposerProps) {
  const { generation, bot, editor, control, quote, locked, voice, voiceInput, text } = props;
  const { colors } = useTheme();
  const { width, height, fontScale } = useWindowDimensions();
  const keyboard = useKeyboardVisible();
  const compact = keyboard && (height < 740 || fontScale > 1.15);
  const shortHint = width / fontScale < 340 || props.placeholder.length > 30;
  const { t, language } = useLanguage();
  const showDialog = useDialog();
  const { busy, run } = useCommand();
  const [files, setFiles] = useState<LocalFile[]>([]);
  const [picking, setPicking] = useState(false);
  const [original, setOriginal] = useState(false);
  const [hold, setHold] = useState<HoldState>('idle');
  const recording = hold !== 'idle';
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
  const hasMessage = !!text.trim() || files.length > 0;
  const disabled = busy || !props.ready || recording;

  function pick(source: InputSource) {
    setPicking(false);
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

  return (
    <View
      style={{
        paddingHorizontal: space.medium,
        paddingBottom: space.small,
        paddingTop: space.small,
      }}
    >
      {quote && (!compact || !files.length) && (
        <Row
          title={quote}
          titleLines={compact ? 1 : 2}
          style={{ backgroundColor: colors.raised }}
          disabled={busy}
          accessibilityHint={t('cancel')}
          onPress={props.unquote}
          trailing={<X size={size.smallIcon} color={colors.secondary} />}
        />
      )}
      {compact && !!files.length && (
        <Action
          label={[quote && t('reply'), t('selectedFiles', { count: files.length })]
            .filter(Boolean)
            .join(' · ')}
          onPress={Keyboard.dismiss}
        />
      )}
      {!compact && files.length > 0 && (
        <ScrollView
          keyboardShouldPersistTaps="handled"
          style={{ maxHeight: size.field * 2.5 }}
          contentContainerStyle={{ gap: space.tiny, marginBottom: space.small }}
        >
          {files.map((file) => (
            <Attachment
              key={file.id}
              name={file.name}
              mime={file.mime}
              detail={formatBytes(file.bytes, language)}
              open={() =>
                run(() => native.openFile(generation, 'local', file.id, file.mime, file.name))
              }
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
        </ScrollView>
      )}
      {!compact && files.some((file) => file.mime.startsWith('image/')) && (
        <Action
          label={t(original ? 'original' : 'optimized')}
          accessibilityRole="switch"
          accessibilityState={{ checked: original }}
          onPress={() => setOriginal(!original)}
        />
      )}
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
      {locked && (
        <View style={{ gap: space.small }}>
          <Text tone="secondary">{t('unconfirmed')}</Text>
          <Action
            tone="danger"
            label={t('discardRetry')}
            onPress={() =>
              run(async () => {
                if (bot) await native.bot(generation, bot, 'release', await editor.flush());
                await props.reload();
              })
            }
          />
        </View>
      )}
      {recording && (
        <Text
          tone={hold === 'releaseCancel' ? 'danger' : 'live'}
          variant="detail"
          accessibilityLiveRegion="polite"
          style={{ padding: space.small, textAlign: 'center' }}
        >
          {t(hold)}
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
        {control && !locked && (
          <Action
            label={t('add')}
            iconOnly
            icon={Plus}
            disabled={disabled}
            onPress={() => setPicking(true)}
          />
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
            maxHeight: size.action * (compact ? 1.75 : 3),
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
            {voiceInput && !props.playing && (
              <HoldToTalk
                generation={generation}
                input={voiceInput}
                disabled={busy || !props.ready}
                state={hold}
                feedback={setHold}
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
      {picking && (
        <Sheet title={t('add')} dismiss={() => setPicking(false)}>
          <Row title={t('camera')} icon={Camera} onPress={() => pick('camera')} />
          <Row title={t('photo')} icon={ImageIcon} onPress={() => pick('photo')} />
          <Row title={t('file')} icon={File} onPress={() => pick('file')} />
        </Sheet>
      )}
    </View>
  );
}
