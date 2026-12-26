// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { Session } from '../../bridge/types';

type ConnectionSnapshot = {
  environment: Pick<Session['environment'], 'network' | 'data' | 'signal' | 'planes'>;
  history: Pick<Session['history'], 'synchronization'>;
};

export function conversationStatus({ environment, history }: ConnectionSnapshot) {
  if (environment.network === 'offline') return 'offline';
  if (environment.data === 'disconnected') return 'reconnecting';
  if (environment.data === 'connected' && history.synchronization !== 'current')
    return 'awaitingSync';
  return environment.data;
}

// Delayed activity updates do not block reading or sending messages.
export function connectionSummary(session: ConnectionSnapshot) {
  const status = conversationStatus(session);
  const { planes, signal } = session.environment;
  return status === 'connected' && planes.control && signal !== 'connected'
    ? 'activityDelayed'
    : status;
}
