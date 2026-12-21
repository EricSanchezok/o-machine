// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { NavigationBar } from 'expo-navigation-bar';
import * as SplashScreen from 'expo-splash-screen';
import { StatusBar } from 'expo-status-bar';
import { useCallback, useEffect, useState } from 'react';
import { ActivityIndicator, AppState, Platform, View } from 'react-native';
import { GestureHandlerRootView } from 'react-native-gesture-handler';
import { SafeAreaProvider } from 'react-native-safe-area-context';
import { native, readHome } from '../bridge/client';
import { failureTitle } from '../bridge/failure';
import { HomeReader } from '../bridge/home';
import type { DevicePreferences, Home } from '../bridge/types';
import { Action } from '../design/primitives/Action';
import { DialogProvider } from '../design/primitives/Dialog';
import { Page } from '../design/primitives/Page';
import { Text } from '../design/primitives/Text';
import { ThemeProvider, useTheme } from '../design/Theme';
import { space } from '../design/tokens';
import { LanguageProvider, useLanguage } from '../i18n/Language';
import { RootNavigator } from '../navigation/RootNavigator';
import { useExternalEntry } from '../navigation/useExternalEntry';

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
    <GestureHandlerRootView style={{ flex: 1 }}>
      <SafeAreaProvider>
        <ThemeProvider preference={preferences.appearance}>
          <LanguageProvider preference={preferences.language}>
            <Application preferences={preferences} restore={setPreferences} save={savePreference} />
          </LanguageProvider>
        </ThemeProvider>
      </SafeAreaProvider>
    </GestureHandlerRootView>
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
  const [error, setError] = useState<ReturnType<typeof failureTitle>>();
  const [attempt, setAttempt] = useState(0);
  const [visible, setVisible] = useState(AppState.currentState === 'active');
  useEffect(() => {
    if (attempt > 0) setError(undefined);
    let live = true;
    function failed(reason: unknown) {
      if (!live) return;
      setHome(undefined);
      setError(failureTitle(reason));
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
        void reader.start();
      })
      .catch(failed);
    return () => {
      live = false;
      reader.stop();
      changed.remove();
      state.remove();
    };
  }, [restore, attempt]);

  // The local snapshot restores language and appearance without waiting for
  // the network. Initialization failures must reveal the retry action too.
  const ready = !!home || !!error;
  useEffect(() => {
    if (ready) SplashScreen.hide();
  }, [ready]);
  const entries = useExternalEntry(!!home && !error);
  // Avoid resetting the navigation bar after Android has destroyed its Activity.
  useEffect(() => {
    if (Platform.OS === 'android' && visible) NavigationBar.setStyle(dark ? 'light' : 'dark');
  }, [dark, visible]);

  return (
    <>
      <StatusBar style={dark ? 'light' : 'dark'} />
      {home && !error ? (
        <DialogProvider key={home.active}>
          <RootNavigator
            home={home}
            visible={visible}
            {...entries}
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
