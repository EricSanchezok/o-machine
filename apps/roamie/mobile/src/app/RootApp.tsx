// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { NavigationBar } from 'expo-navigation-bar';
import { StatusBar } from 'expo-status-bar';
import { useCallback, useEffect, useState } from 'react';
import { ActivityIndicator, AppState, View } from 'react-native';
import { SafeAreaProvider } from 'react-native-safe-area-context';
import { native, readHome } from '../bridge/client';
import { failureTitle } from '../bridge/failure';
import { HomeReader } from '../bridge/home';
import type { DevicePreferences, ExternalEntry, Home } from '../bridge/types';
import { Action } from '../design/primitives/Action';
import { DialogProvider } from '../design/primitives/Dialog';
import { Page } from '../design/primitives/Page';
import { Text } from '../design/primitives/Text';
import { ThemeProvider, useTheme } from '../design/Theme';
import { space } from '../design/tokens';
import { LanguageProvider, useLanguage } from '../i18n/Language';
import { RootNavigator } from '../navigation/RootNavigator';

const defaults: DevicePreferences = {
  appearance: 'system',
  language: 'system',
  voiceInput: 'dictation',
};

export function RootApp() {
  const [preferences, setPreferences] = useState(defaults);
  const savePreference = useCallback(
    async <K extends keyof DevicePreferences>(key: K, value: DevicePreferences[K]) => {
      await native.preference(key, value);
      setPreferences((previous) => ({ ...previous, [key]: value }));
    },
    [],
  );
  return (
    <SafeAreaProvider>
      <ThemeProvider preference={preferences.appearance}>
        <LanguageProvider preference={preferences.language}>
          <Application preferences={preferences} restore={setPreferences} save={savePreference} />
        </LanguageProvider>
      </ThemeProvider>
    </SafeAreaProvider>
  );
}

interface AppProps {
  preferences: DevicePreferences;
  restore: (preferences: DevicePreferences) => void;
  save: <K extends keyof DevicePreferences>(key: K, value: DevicePreferences[K]) => Promise<void>;
}

function Application({ preferences, restore, save }: AppProps) {
  const { colors, dark } = useTheme();
  const { t } = useLanguage();
  const [home, setHome] = useState<Home>();
  const [entry, setEntry] = useState<ExternalEntry | null>(null);
  const [error, setError] = useState<ReturnType<typeof failureTitle>>();
  const [attempt, setAttempt] = useState(0);
  const [visible, setVisible] = useState(AppState.currentState === 'active');
  useEffect(() => {
    if (attempt > 0) setError(undefined);
    let live = true;
    function failed(reason: unknown) {
      if (live) setError(failureTitle(reason));
    }
    const reader = new HomeReader(
      readHome,
      (next) => {
        setHome(next);
        setError(undefined);
      },
      failed,
    );
    const changed = native.addListener('changed', reader.refresh);
    const state = AppState.addEventListener('change', (value) => {
      setVisible(value === 'active');
      if (value === 'active') void reader.refresh();
    });
    void native
      .initialize()
      .then((initial) => {
        if (!live) return;
        restore(initial);
        void reader.refresh();
      })
      .catch(failed);
    return () => {
      live = false;
      reader.stop();
      changed.remove();
      state.remove();
    };
  }, [restore, attempt]);

  // External entries are consumed serially. Never replace an open confirmation.
  const canReceive = !!home && !entry && !error;
  useEffect(() => {
    if (!canReceive) return;
    let live = true;
    let reading = false;
    let dirty = false;
    async function nextEntry() {
      dirty = true;
      if (reading) return;
      reading = true;
      try {
        while (dirty && live) {
          dirty = false;
          const next = await native.nextEntry();
          if (live && next) {
            live = false;
            setEntry(next);
          }
        }
      } catch (reason) {
        if (live) setError(failureTitle(reason));
      } finally {
        reading = false;
      }
    }
    const opened = native.addListener('entry', nextEntry);
    void nextEntry();
    return () => {
      live = false;
      opened.remove();
    };
  }, [canReceive]);

  return (
    <>
      <NavigationBar style={dark ? 'light' : 'dark'} />
      <StatusBar style={dark ? 'light' : 'dark'} />
      {home && !error ? (
        <DialogProvider key={home.active}>
          <RootNavigator
            home={home}
            visible={visible}
            entry={entry}
            consumeEntry={() => setEntry(null)}
            preferences={preferences}
            savePreference={save}
          />
        </DialogProvider>
      ) : (
        <Page>
          <View
            style={{ flex: 1, justifyContent: 'center', alignItems: 'center', gap: space.regular }}
          >
            {error ? (
              <>
                <Text>{t(error)}</Text>
                <Action
                  label={t('retry')}
                  tone="primary"
                  onPress={() => {
                    setAttempt(attempt + 1);
                  }}
                />
              </>
            ) : (
              <ActivityIndicator color={colors.ink} accessibilityLabel={t('loading')} />
            )}
          </View>
        </Page>
      )}
    </>
  );
}
