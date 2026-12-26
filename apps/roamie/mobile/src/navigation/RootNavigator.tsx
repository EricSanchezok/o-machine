// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  type ReactNode,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { Dimensions, Keyboard, Platform, View } from 'react-native';
import { publishAudio } from '../bridge/audio';
import { native } from '../bridge/client';
import { failureCode, failureTitle } from '../bridge/failure';
import { connectedHome, isSelectableMachine } from '../bridge/home';
import { ReportFailure, useCommand } from '../bridge/operations';
import { PhotoSessionContext } from '../bridge/photo';
import type { ActiveHome, Bot, DevicePreferences, Home, SavePreference } from '../bridge/types';
import { DialogContext, useDialogHost } from '../design/primitives/Dialog';
import { RouteActive } from '../design/primitives/Overlay';
import { usePageBack } from '../design/primitives/Page';
import { BotsScreen } from '../features/bots/BotsScreen';
import { ActivityScreen } from '../features/chat/ActivityScreen';
import { BotThreadScreen } from '../features/chat/BotThreadScreen';
import { ChannelHistoryScreen } from '../features/chat/ChannelHistoryScreen';
import { ChannelsScreen } from '../features/chat/ChannelsScreen';
import { type ChatActions, ChatScreen } from '../features/chat/ChatScreen';
import { ConnectionStorageScreen } from '../features/chat/ConnectionStorageScreen';
import { ConversationProfileScreen } from '../features/chat/ConversationProfileScreen';
import { ShareScreen } from '../features/chat/ShareScreen';
import { LibraryScreen } from '../features/library/LibraryScreen';
import { MachinesScreen } from '../features/machines/MachinesScreen';
import { OnboardingScreen } from '../features/onboarding/OnboardingScreen';
import { ServiceScreen, ServicesScreen } from '../features/services/ServicesScreen';
import { MachineSettings } from '../features/settings/MachineSettings';
import { NotificationSettings } from '../features/settings/NotificationSettings';
import { PreferencesScreen } from '../features/settings/PreferencesScreen';
import { SpeechSettings } from '../features/voice/SpeechSettings';
import { VoiceScreen } from '../features/voice/VoiceScreen';
import { useLanguage } from '../i18n/Language';
import { OverlayHost } from './OverlayHost';
import {
  type CallBoundary,
  type Route,
  type RouteSnapshot,
  rememberRoutes,
  restoreCallBoundary,
  restoreRoutes,
} from './routes';
import { SideMenu } from './SideMenu';
import type { useExternalEntry } from './useExternalEntry';

// Android can recreate its Activity without restarting the JavaScript runtime.
// Only navigation survives a display change. No dialog, entry or editor payload
// is replayed, and a process launch always starts at the main conversation.
let lastWindow: RouteSnapshot | undefined;

interface NavigatorProps extends ReturnType<typeof useExternalEntry> {
  home: Home;
  visible: boolean;
  preferences: DevicePreferences;
  savePreference: SavePreference;
}

export function RootNavigator(props: NavigatorProps) {
  const { home, visible, entry, consumeEntry, resolveDestination, discardShare } = props;
  const active = connectedHome(home);
  const hasActiveSession = !!active;
  useLayoutEffect(() => {
    if (!hasActiveSession) lastWindow = undefined;
  }, [hasActiveSession]);
  const canChoose = home.machines.some(isSelectableMachine);
  const offered = useRef<string | null>(null);
  const [initialNotificationsDone, setInitialNotificationsDone] = useState(false);
  const initialNotificationsInFlight = useRef(false);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  useEffect(() => {
    if (!visible || entry || initialNotificationsDone || home.session?.voice.mode) return;
    let live = true;
    let retries = 0;
    let retryTimer: ReturnType<typeof setTimeout> | undefined;
    const attempt = () => {
      if (!live || initialNotificationsInFlight.current) return;
      initialNotificationsInFlight.current = true;
      void native
        .requestInitialNotifications()
        .then(() => {
          if (mounted.current) setInitialNotificationsDone(true);
        })
        .catch((error) => {
          const code = failureCode(error);
          if (
            live &&
            retries < 6 &&
            (code === 'stale_operation' || code === 'operation_cancelled')
          ) {
            retries++;
            retryTimer = setTimeout(attempt, 350);
          }
        })
        .finally(() => {
          initialNotificationsInFlight.current = false;
        });
    };
    const foregrounded = native.addListener('changed', attempt);
    attempt();
    return () => {
      live = false;
      foregrounded.remove();
      if (retryTimer) clearTimeout(retryTimer);
    };
  }, [visible, entry, initialNotificationsDone, home.session?.voice.mode]);
  const { t } = useLanguage();
  const { showDialog, confirmation } = useDialogHost();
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
    const listener = native.addListener('audio', ({ error, interruptedRecording: _, ...state }) => {
      publishAudio(state);
      if (error) report(error);
    });
    return () => listener.remove();
  }, [report]);

  useEffect(() => {
    if (!visible || !entry) return;
    if (entry.kind === 'share' && !canChoose) {
      void discardShare(entry.id, true);
    } else if (entry.kind === 'unavailable' || entry.kind === 'failed') {
      consumeEntry();
      showDialog(t(entry.kind === 'failed' ? entry.message : 'entryUnavailable'));
    } else if (
      (entry.kind === 'notification' || entry.kind === 'progress') &&
      offered.current !== entry.id
    ) {
      offered.current = entry.id;
      const generation = home.session?.generation;
      if (generation && home.session?.voice.mode) {
        showDialog(t('destinationInterrupt'), undefined, [
          {
            text: t('cancel'),
            style: 'cancel',
            onPress: () => void resolveDestination(entry.id, false),
          },
          {
            text: t('confirm'),
            onPress: () => void resolveDestination(entry.id, true, generation),
          },
        ]);
      } else void resolveDestination(entry.id, true);
    } else if (entry.kind === 'verified') {
      if (entry.destination.kind === 'confirmed') {
        consumeEntry();
        showDialog(t('notificationVerified'));
        return;
      }
      // Activation and the native home stream arrive independently. Never apply
      // a late result to the next machine or block later entry requests forever.
      const timer = setTimeout(() => {
        consumeEntry();
        showDialog(t('destinationUnavailable'));
      }, 10000);
      return () => clearTimeout(timer);
    }
  }, [
    entry,
    visible,
    canChoose,
    discardShare,
    home.session?.voice.mode,
    home.session?.generation,
    resolveDestination,
    consumeEntry,
    t,
    showDialog,
  ]);

  return (
    <DialogContext.Provider value={showDialog}>
      <ReportFailure.Provider value={report}>
        <OverlayHost confirmation={confirmation}>
          {active ? (
            <ConversationNavigator {...props} home={active} key={active.active} />
          ) : (
            <PairingNavigator {...props} />
          )}
        </OverlayHost>
      </ReportFailure.Provider>
    </DialogContext.Provider>
  );
}

// Mount only while there is no active session. An invitation takes priority
// over settings, and a pending share must still offer a recipient.
function PairingNavigator({
  home,
  entry,
  consumeEntry,
  discardShare,
  visible,
  preferences,
  savePreference,
}: NavigatorProps) {
  const [route, setRoute] = useState<'pair' | 'settings'>();
  const link = entry?.kind === 'pair' ? entry.id : null;
  const hasMachines = home.machines.length > 0;
  const cancelShare =
    entry?.kind === 'share' && home.machines.some(isSelectableMachine)
      ? () => void discardShare(entry.id, false)
      : undefined;
  const showSettings = !link && !cancelShare && route === 'settings';
  const showPairing = !!link || !hasMachines || (route === 'pair' && !cancelShare);

  function back() {
    setRoute(undefined);
    if (link) consumeEntry();
  }
  usePageBack(showSettings || (showPairing && hasMachines) ? back : cancelShare);

  if (showSettings) {
    return <PreferencesScreen preferences={preferences} save={savePreference} back={back} />;
  }
  if (showPairing) {
    return (
      <OnboardingScreen
        visible={visible}
        link={link}
        consumeLink={consumeEntry}
        back={hasMachines ? back : undefined}
        settings={!hasMachines && !link ? () => setRoute('settings') : undefined}
        paired={() => setRoute(undefined)}
      />
    );
  }
  return (
    <MachinesScreen
      home={home}
      add={() => setRoute('pair')}
      selected={back}
      settings={cancelShare ? undefined : () => setRoute('settings')}
      cancelShare={cancelShare}
    />
  );
}

// The native view retains scroll position and drafts. Its overlays render in
// another tree, so tie their visibility to the same selection.
function RetainedPage({ selected, children }: { selected: boolean; children: ReactNode }) {
  const active = useContext(RouteActive);
  return (
    <RouteActive.Provider value={selected && active}>
      <View style={{ flex: 1, display: selected ? 'flex' : 'none' }}>{children}</View>
    </RouteActive.Provider>
  );
}

function currentCallBoundary(session: ActiveHome['session']): CallBoundary {
  const eventId = session.messages.at(-1)?.event_id;
  if (eventId !== undefined) return { eventId };
  return session.history.synchronization === 'current' ? {} : { startedAtMs: Date.now() };
}

function ConversationNavigator({
  home,
  preferences,
  savePreference,
  visible,
  entry,
  consumeEntry,
}: NavigatorProps & { home: ActiveHome }) {
  const { report } = useCommand();
  const { generation } = home.session;
  const [stack, setStack] = useState<Route[]>(() =>
    restoreRoutes(lastWindow, home.active, Dimensions.get('window')),
  );
  // The expanded voice page unmounts when collapsed. Keep only the starting
  // caption boundary with this conversation and across Android display changes.
  const [callBoundary, setCallBoundary] = useState<CallBoundary>(
    () =>
      restoreCallBoundary(lastWindow, home.active, Dimensions.get('window')) ??
      currentCallBoundary(home.session),
  );
  useLayoutEffect(() => {
    if (Platform.OS !== 'android') return;
    lastWindow = rememberRoutes(home.active, Dimensions.get('window'), stack, callBoundary);
  }, [home.active, stack, callBoundary]);
  const [menu, setMenu] = useState(false);
  const chat = useRef<ChatActions>(null);
  const route = stack.at(-1);
  const sharing = entry?.kind === 'share';
  const allowPhotoDownloads =
    visible &&
    home.machine.control &&
    home.session.environment.network !== 'offline' &&
    home.session.environment.data === 'connected';
  const photoSession = useMemo(
    () => ({ pairing: home.active, generation, allowAutomatic: allowPhotoDownloads }),
    [home.active, generation, allowPhotoDownloads],
  );
  const open = useCallback((next: Route) => {
    Keyboard.dismiss();
    setMenu(false);
    setStack((previous) => (previous.at(-1) === next ? previous : [...previous, next]));
  }, []);
  const main = useCallback(() => {
    setMenu(false);
    setStack([]);
  }, []);
  const showMessage = useCallback(
    (eventId: string) => {
      main();
      chat.current?.locate(eventId);
    },
    [main],
  );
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
    if (entry?.kind === 'share') {
      Keyboard.dismiss();
      setMenu(false);
    }
    if (entry?.kind !== 'verified' || !visible) return;
    const destination = entry.destination;
    if (
      destination.kind === 'confirmed' ||
      home.active !== destination.pairing ||
      destination.generation !== generation
    )
      return;
    if (home.session.history.synchronization !== 'current') return;
    setMenu(false);
    setStack(destination.kind === 'bot' ? [{ bot: destination }] : []);
    if (destination.kind === 'reply') chat.current?.locate(destination.event_id);
    consumeEntry();
  }, [
    entry,
    open,
    home.active,
    home.session.history.synchronization,
    visible,
    generation,
    consumeEntry,
  ]);

  const inBot = typeof route === 'object' && 'bot' in route;
  usePageBack(route && !inBot ? back : undefined);

  function screen() {
    switch (route) {
      case undefined:
      case 'bots':
      case 'channels':
        return null;
      case 'machines':
        return <MachinesScreen home={home} back={back} add={() => open('pair')} selected={main} />;
      case 'pair':
        return (
          <OnboardingScreen
            back={back}
            visible={visible && !sharing}
            link={entry?.kind === 'pair' ? entry.id : null}
            consumeLink={consumeEntry}
            paired={main}
          />
        );
      case 'activity':
        return (
          <ActivityScreen
            home={home}
            back={back}
            manage={() => open('bots')}
            open={thread}
            showMessage={showMessage}
          />
        );
      case 'library':
      case 'pickLibrary':
        return (
          <LibraryScreen
            home={home}
            back={back}
            picking={route === 'pickLibrary'}
            showMessage={showMessage}
            attach={(item) => {
              chat.current?.attach(item);
              main();
            }}
          />
        );
      case 'profile':
        return (
          <ConversationProfileScreen
            home={home}
            visible={visible && !sharing}
            back={back}
            library={() => open('library')}
            activity={() => open('activity')}
            bots={() => open('bots')}
            services={() => open('services')}
            speech={() => open('speech')}
            notifications={() => open('notifications')}
            machineSettings={() => open('machineSettings')}
            diagnostics={() => open('diagnostics')}
          />
        );
      case 'diagnostics':
        return <ConnectionStorageScreen home={home} back={back} />;
      case 'machineSettings':
        return <MachineSettings home={home} back={back} speech={() => open('speech')} />;
      case 'notifications':
        return <NotificationSettings home={home} back={back} />;
      case 'settings':
        return (
          <PreferencesScreen
            preferences={preferences}
            back={back}
            save={savePreference}
            connected={{ openNotifications: () => open('notifications') }}
          />
        );
      case 'services':
        return (
          <ServicesScreen
            generation={generation}
            back={back}
            open={(service, kind) => open({ service, kind })}
          />
        );
      case 'speech':
        return <SpeechSettings home={home} visible={visible && !sharing} back={back} />;
      case 'voice':
        return (
          <VoiceScreen
            home={home}
            callBoundary={callBoundary}
            onCallStart={() => setCallBoundary(currentCallBoundary(home.session))}
            visible={visible && !sharing}
            minimize={back}
            onEnded={main}
          />
        );
      default:
        if ('channel' in route) {
          return (
            <ChannelHistoryScreen
              key={route.channel}
              visible={visible && !sharing && !menu}
              connected={
                home.session.environment.data === 'connected' &&
                home.session.environment.network !== 'offline'
              }
              generation={generation}
              sourceId={route.channel}
              title={route.title}
              back={back}
            />
          );
        }
        if ('service' in route) {
          const { kind } = route;
          if (kind === 'push') return <NotificationSettings home={home} back={back} />;
          if (kind === 'speech')
            return (
              <SpeechSettings
                home={home}
                visible={visible && !sharing}
                back={back}
                instance={route.service.namespace}
              />
            );
          return (
            <ServiceScreen
              kind={kind}
              generation={generation}
              target={route.service}
              bots={home.bots}
              machineName={home.machine.label}
              back={back}
            />
          );
        }
        return (
          <BotThreadScreen
            key={route.bot.bot_id}
            visible={visible && !sharing && !menu}
            home={home}
            bot={route.bot}
            back={back}
          />
        );
    }
  }

  return (
    <>
      <PhotoSessionContext.Provider value={photoSession}>
        <RouteActive.Provider value={!sharing && !menu}>
          <RetainedPage selected={!route}>
            <ChatScreen
              home={home}
              visible={visible && !route && !menu && !sharing}
              ref={chat}
              preferences={preferences}
              menu={() => {
                Keyboard.dismiss();
                setMenu(true);
              }}
              notifications={() => open('notifications')}
              details={() => open('profile')}
              library={() => open('pickLibrary')}
              activity={() => open('activity')}
              voice={() => open('voice')}
            />
          </RetainedPage>
          {/* Keep a directory search, pages and scroll position while inspecting a Bot. */}
          {stack.includes('bots') && (
            <RetainedPage selected={route === 'bots'}>
              <BotsScreen home={home} back={back} open={thread} />
            </RetainedPage>
          )}
          {stack.includes('channels') && (
            <RetainedPage selected={route === 'channels'}>
              <ChannelsScreen
                generation={generation}
                back={back}
                open={(channel, title) => open({ channel, title })}
              />
            </RetainedPage>
          )}
          {/* Keep the open conversation and staged attachments alive until the share resolves. */}
          {screen()}
        </RouteActive.Provider>
      </PhotoSessionContext.Provider>
      {sharing && (
        <ShareScreen
          key={entry.id}
          home={home}
          share={entry}
          close={(sent) => {
            consumeEntry();
            if (sent === undefined) return;
            if (sent && inBot && sent.bot_id === route.bot.bot_id) return;
            main();
            if (sent) thread(sent);
          }}
        />
      )}
      {menu && !sharing && (
        <SideMenu visible={visible} home={home} open={open} dismiss={() => setMenu(false)} />
      )}
    </>
  );
}
