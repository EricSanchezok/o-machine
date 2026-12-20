// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useEffect, useState } from 'react';
import { BackHandler, View } from 'react-native';
import { publishAudio } from '../bridge/audio';
import { native } from '../bridge/client';
import { failureCode, failureTitle } from '../bridge/failure';
import { connectedHome } from '../bridge/home';
import { ReportFailure, useCommand } from '../bridge/operations';
import { serviceKind } from '../bridge/services';
import type {
  ActiveHome,
  Bot,
  DevicePreferences,
  ExternalEntry,
  Home,
  SavePreference,
  Service,
} from '../bridge/types';
import { useDialog } from '../design/primitives/Dialog';
import { ActivityScreen } from '../features/bots/ActivityScreen';
import { BotsScreen } from '../features/bots/BotsScreen';
import { BotThreadScreen } from '../features/chat/BotThreadScreen';
import { ChannelsScreen } from '../features/chat/ChannelsScreen';
import { ChatScreen } from '../features/chat/ChatScreen';
import { ShareScreen } from '../features/chat/ShareScreen';
import { MachinesScreen } from '../features/machines/MachinesScreen';
import { OnboardingScreen } from '../features/onboarding/OnboardingScreen';
import { ServiceScreen, ServicesScreen } from '../features/services/ServicesScreen';
import { DiagnosticsScreen } from '../features/settings/DiagnosticsScreen';
import { MachineSettings } from '../features/settings/MachineSettings';
import { PreferencesScreen } from '../features/settings/PreferencesScreen';
import { SpeechSettings } from '../features/voice/SpeechSettings';
import { VoiceScreen } from '../features/voice/VoiceScreen';
import { useLanguage } from '../i18n/Language';
import type { Destination } from './routes';
import { SideMenu } from './SideMenu';

type Route = Destination | { bot: Bot } | { service: Service };
interface NavigatorProps {
  home: Home;
  visible: boolean;
  preferences: DevicePreferences;
  savePreference: SavePreference;
  entry: ExternalEntry | null;
  consumeEntry: () => void;
}

export function RootNavigator(props: NavigatorProps) {
  const { home, visible, entry, consumeEntry } = props;
  const { t } = useLanguage();
  const showDialog = useDialog();
  const [adding, setAdding] = useState(false);
  const report = useCallback(
    (error: unknown) => {
      if (failureCode(error) === 'operation_cancelled') return;
      showDialog(
        t(failureTitle(error)),
        undefined,
        failureCode(error) === 'permission_required'
          ? [
              { text: t('cancel'), style: 'cancel' },
              { text: t('openSettings'), onPress: () => native.openSettings() },
            ]
          : undefined,
      );
    },
    [t, showDialog],
  );

  useEffect(() => {
    const listener = native.addListener('audio', (event) => {
      publishAudio(event);
      if (event.error) report(event.error);
    });
    return () => listener.remove();
  }, [report]);

  useEffect(() => {
    if (entry?.kind === 'unavailable') {
      consumeEntry();
      showDialog(t('entryUnavailable'));
    }
  }, [entry, consumeEntry, t, showDialog]);
  const active = connectedHome(home);
  function finishPairing() {
    setAdding(false);
    if (entry?.kind === 'pair') consumeEntry();
  }

  return (
    <ReportFailure.Provider value={report}>
      {active ? (
        <ConversationNavigator {...props} home={active} key={active.active} />
      ) : !home.machines.length || adding || entry?.kind === 'pair' ? (
        <OnboardingScreen
          visible={visible}
          link={entry?.kind === 'pair'}
          back={home.machines.length ? finishPairing : undefined}
          paired={finishPairing}
        />
      ) : (
        <MachinesScreen home={home} add={() => setAdding(true)} selected={finishPairing} />
      )}
    </ReportFailure.Provider>
  );
}

function ConversationNavigator({
  home,
  preferences,
  savePreference,
  visible,
  entry,
  consumeEntry,
}: NavigatorProps & { home: ActiveHome }) {
  const { report, run } = useCommand();
  const [stack, setStack] = useState<Route[]>([]);
  const [menu, setMenu] = useState(false);
  const { generation } = home.session;
  const route = stack.at(-1);
  const sharing = entry?.kind === 'share';
  const open = useCallback((next: Route) => {
    setMenu(false);
    setStack((previous) => (previous.at(-1) === next ? previous : [...previous, next]));
  }, []);
  const main = useCallback(() => {
    setMenu(false);
    setStack([]);
  }, []);
  const back = useCallback(() => {
    if (route === 'pair' && entry?.kind === 'pair') consumeEntry();
    setStack((previous) => previous.slice(0, -1));
  }, [route, entry, consumeEntry]);
  // Leave the microphone live only in the conversation and its expanded call.
  useEffect(() => {
    if ((sharing || (route && route !== 'voice')) && home.session.voice.mode === 'hands_free') {
      void native.voice(generation, 'stop', '').catch(report);
    }
  }, [generation, home.session.voice.mode, report, route, sharing]);
  const thread = (bot: Bot) => open({ bot });

  useEffect(() => {
    if (entry?.kind === 'pair') open('pair');
    if (entry?.kind === 'share') setMenu(false);
  }, [entry, open]);

  useEffect(() => {
    if (sharing) return;
    const listener = BackHandler.addEventListener('hardwareBackPress', () => {
      if (!route) return false;
      back();
      return true;
    });
    return () => listener.remove();
  }, [route, back, sharing]);

  function screen() {
    switch (route) {
      case undefined:
        return null;
      case 'machines':
        return <MachinesScreen home={home} back={back} add={() => open('pair')} selected={main} />;
      case 'pair':
        return (
          <OnboardingScreen
            back={back}
            visible={visible}
            link={entry?.kind === 'pair'}
            paired={() => {
              consumeEntry();
              main();
            }}
          />
        );
      case 'bots':
        return <BotsScreen generation={generation} back={back} open={thread} />;
      case 'activity':
        return (
          <ActivityScreen
            home={home}
            back={back}
            manage={() => open('bots')}
            open={thread}
            conversation={main}
          />
        );
      case 'channels':
        return <ChannelsScreen generation={generation} back={back} />;
      case 'diagnostics':
        return <DiagnosticsScreen home={home} back={back} />;
      case 'machineSettings':
        return <MachineSettings home={home} back={back} speech={() => open('speech')} />;
      case 'settings':
        return (
          <PreferencesScreen
            preferences={preferences}
            back={back}
            save={savePreference}
            notifications={() => native.openSettings()}
          />
        );
      case 'services':
        return (
          <ServicesScreen
            generation={generation}
            back={back}
            open={(service) => open({ service })}
          />
        );
      case 'speech':
        return <SpeechSettings home={home} back={back} />;
      case 'voice':
        return (
          <VoiceScreen
            home={home}
            visible={visible}
            minimize={back}
            end={() => {
              void run(() => native.voice(generation, 'stop', '').then(main));
            }}
          />
        );
      default:
        if ('service' in route) {
          if (serviceKind(route.service) === 'speech')
            return <SpeechSettings home={home} back={back} instance={route.service.namespace} />;
          return (
            <ServiceScreen
              generation={generation}
              target={route.service}
              machineName={home.machine.display_name}
              back={back}
            />
          );
        }
        return <BotThreadScreen generation={generation} bot={route.bot} back={back} />;
    }
  }

  return (
    <>
      <View style={{ flex: 1, display: route || sharing ? 'none' : 'flex' }}>
        <ChatScreen
          home={home}
          visible={visible && !route && !menu && !sharing}
          preferences={preferences}
          menu={() => setMenu(true)}
          details={() => open('diagnostics')}
          activity={() => open('activity')}
          voice={() => open('voice')}
        />
      </View>
      {sharing ? (
        <ShareScreen
          key={entry.id}
          home={home}
          share={entry}
          close={(sent) => {
            consumeEntry();
            if (sent !== undefined) {
              main();
              if (sent) thread(sent);
            }
          }}
        />
      ) : (
        screen()
      )}
      {menu && <SideMenu home={home} open={open} dismiss={() => setMenu(false)} />}
    </>
  );
}
