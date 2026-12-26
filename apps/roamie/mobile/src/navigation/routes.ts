// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { ServiceDestination } from '../bridge/services';
import type { BotTarget, Service } from '../bridge/types';

export type Destination =
  | 'machines'
  | 'machineSettings'
  | 'settings'
  | 'notifications'
  | 'profile'
  | 'library'
  | 'pickLibrary'
  | 'diagnostics'
  | 'voice'
  | 'speech'
  | 'services'
  | 'activity'
  | 'bots'
  | 'channels'
  | 'pair';

export type Route =
  | Destination
  | { bot: BotTarget }
  | { service: Service; kind: ServiceDestination }
  | { channel: string; title?: string };

type DisplayScale = { fontScale: number; scale: number };
export type CallBoundary = { eventId?: string; startedAtMs?: number };
export type RouteSnapshot = DisplayScale & {
  pairing: string;
  stack: Route[];
  callBoundary?: CallBoundary;
};

// A replacement Activity opens fresh readers. Never carry a ticket, verified
// notification payload or a catalog of permissions across that boundary.
export function rememberRoutes(
  pairing: string,
  { fontScale, scale }: DisplayScale,
  routes: readonly Route[],
  callBoundary?: CallBoundary,
): RouteSnapshot | undefined {
  const stack: Route[] = [];
  for (const route of routes) {
    if (route === 'pair') break;
    if (typeof route === 'string') stack.push(route);
    else if ('service' in route) break;
    else if ('channel' in route) stack.push(route);
    else {
      const { bot_id, name, status } = route.bot;
      stack.push({ bot: { bot_id, name, status } });
    }
  }
  if (!stack.length) return undefined;
  return stack.includes('voice') && callBoundary
    ? { pairing, fontScale, scale, stack, callBoundary }
    : { pairing, fontScale, scale, stack };
}

function canRestoreWindow(
  previous: RouteSnapshot | undefined,
  pairing: string,
  display: DisplayScale,
): previous is RouteSnapshot {
  if (!previous || previous.pairing !== pairing) return false;
  return previous.fontScale !== display.fontScale || previous.scale !== display.scale;
}

export function restoreRoutes(
  previous: RouteSnapshot | undefined,
  pairing: string,
  display: DisplayScale,
): Route[] {
  if (!canRestoreWindow(previous, pairing, display)) return [];
  return previous.stack.slice();
}

export function restoreCallBoundary(
  previous: RouteSnapshot | undefined,
  pairing: string,
  display: DisplayScale,
): CallBoundary | undefined {
  if (!canRestoreWindow(previous, pairing, display)) return undefined;
  return previous.callBoundary;
}
