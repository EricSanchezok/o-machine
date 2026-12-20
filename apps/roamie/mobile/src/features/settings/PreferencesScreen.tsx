// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { Bell, Check, ChevronRight, Languages, Mic, Moon, Settings2 } from 'lucide-react-native';
import { useState } from 'react';
import { native } from '../../bridge/client';
import { useCommand } from '../../bridge/operations';
import type { DevicePreferences, SavePreference } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { Group, Page, Sheet } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { size } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import type { MessageKey } from '../../i18n/locale';

const choices = {
  language: { system: 'system', en: 'english', 'zh-Hans': 'chinese' },
  appearance: { system: 'system', light: 'light', dark: 'dark' },
  voiceInput: { dictation: 'useDictation', audio_message: 'recordOnly' },
} as const satisfies { [K in keyof DevicePreferences]: Record<DevicePreferences[K], MessageKey> };

const titles = { language: 'language', appearance: 'theme', voiceInput: 'voiceMode' } as const;

export function PreferencesScreen({
  preferences,
  save,
  back,
  notifications,
}: {
  preferences: DevicePreferences;
  save: SavePreference;
  back: () => void;
  notifications: () => void;
}) {
  const { t } = useLanguage();
  const { colors } = useTheme();
  const [selecting, select] = useState<keyof DevicePreferences>();
  const { run, busy } = useCommand();
  const next = <ChevronRight size={size.smallIcon} color={colors.secondary} />;
  return (
    <Page title={t('settings')} back={back}>
      <Group title={t('localOnly')}>
        <Row
          icon={Languages}
          title={t('language')}
          detail={t(choices.language[preferences.language])}
          onPress={() => select('language')}
          trailing={next}
        />
        <Row
          icon={Moon}
          title={t('theme')}
          detail={t(choices.appearance[preferences.appearance])}
          onPress={() => select('appearance')}
          trailing={next}
        />
        <Row
          icon={Mic}
          title={t('voiceMode')}
          detail={t(choices.voiceInput[preferences.voiceInput])}
          onPress={() => select('voiceInput')}
          trailing={next}
        />
        <Row icon={Bell} title={t('notifications')} onPress={notifications} trailing={next} />
      </Group>
      <Text variant="detail" tone="secondary">
        {t(preferences.voiceInput === 'dictation' ? 'speechConsent' : 'recordOnly')}
      </Text>
      <Action
        icon={Settings2}
        label={t('permissionAccess')}
        tone="surface"
        onPress={() => native.openSettings()}
      />
      {selecting && (
        <Sheet title={t(titles[selecting])} dismiss={() => select(undefined)}>
          {Object.entries(choices[selecting]).map(([value, label]) => {
            const active = value === preferences[selecting];
            return (
              <Row
                key={value}
                title={t(label)}
                accessibilityRole="radio"
                accessibilityState={{ checked: active }}
                disabled={busy}
                trailing={active ? <Check size={size.icon} color={colors.live} /> : undefined}
                onPress={() =>
                  void run(async () => {
                    await save(selecting, value as DevicePreferences[typeof selecting]);
                    select(undefined);
                  })
                }
              />
            );
          })}
        </Sheet>
      )}
    </Page>
  );
}
