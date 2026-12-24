// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { Bot, Connection, Timeline } from './types';

export type BotUpdate = {
  generation: string;
  bot: string;
  opening: string;
  connection: Connection;
  name?: string;
  status?: Bot['status'];
  timeline?: string;
};

export type BotConfirmation = {
  action: 'stop' | 'close';
  name: string;
  status: Bot['status'];
};

// Keep a decision only while observing the same work. Losing the connection
// or passing through idle invalidates it even if the Bot later starts again.
export function retainBotConfirmation(
  pending: BotConfirmation | undefined,
  update: BotUpdate,
): BotConfirmation | undefined {
  if (
    !pending ||
    update.connection !== 'connected' ||
    !update.timeline ||
    pending.name !== update.name ||
    pending.status !== update.status ||
    update.status === 'closed'
  )
    return undefined;
  if (pending.action === 'stop' && update.status !== 'running') return undefined;
  return pending;
}

// Paging belongs to one native opening. A jump supersedes older pages but
// must still run after any in-flight page that advances the native cursor.
export class BotHistoryCursor {
  private tail: Promise<unknown> = Promise.resolve();
  private version = 0;
  private closed = false;
  private atLatest = true;

  constructor(private command: (action: 'earlier' | 'latest') => Promise<string | null>) {}

  async earlier(): Promise<Timeline | undefined> {
    if (this.closed) return;
    this.atLatest = false;
    const version = this.version;
    const page = this.tail.then(() =>
      this.closed || version !== this.version ? null : this.command('earlier'),
    );
    this.tail = page.catch(() => null);
    try {
      const text = await page;
      if (text && !this.closed && version === this.version) return JSON.parse(text);
    } catch (error) {
      if (!this.closed && version === this.version) throw error;
    }
  }

  async latest() {
    if (this.closed || this.atLatest) return;
    this.atLatest = true;
    this.version++;
    const reset = this.tail.then(() => (this.closed ? null : this.command('latest')));
    this.tail = reset.catch(() => null);
    try {
      await reset;
    } catch (error) {
      if (!this.closed) throw error;
    }
  }

  close() {
    this.closed = true;
  }
}

type Reading = {
  connection: Connection;
  name?: string;
  status?: Bot['status'];
  opening?: string;
  live?: Timeline;
  history?: Timeline;
  viewport: number;
};

type Change =
  | { kind: 'open' | 'failed' | 'latest' }
  | { kind: 'snapshot'; update: BotUpdate }
  | { kind: 'earlier'; viewport: number; page: Timeline };

export const initialReading: Reading = { connection: 'connecting', viewport: 0 };

// A history request can finish after a terminal error, a retry, or a jump to
// the live tail. None of those transitions may revive the old browsing copy.
export function botReading(previous: Reading, change: Change): Reading {
  const next = previous.viewport + 1;
  // Rows belong to this paired Bot. A native paging cursor and any pending
  // decisions belong to only one opening. Never promote retained rows to live.
  const identity = {
    name: previous.name,
    status: previous.status === 'closed' ? previous.status : undefined,
  };
  switch (change.kind) {
    case 'open':
      return { ...previous, ...identity, connection: 'connecting', viewport: next };
    case 'failed':
      return { ...identity, connection: 'disconnected', viewport: next };
    case 'latest':
      return { ...previous, history: undefined, viewport: next };
    case 'earlier':
      if (
        !previous.live ||
        previous.connection !== 'connected' ||
        previous.viewport !== change.viewport ||
        change.page.generation !== previous.live.generation ||
        change.page.bot_id !== previous.live.bot_id
      )
        return previous;
      return { ...previous, history: change.page, viewport: next };
    case 'snapshot': {
      const { connection, generation, bot, opening, timeline } = change.update;
      const name = change.update.name ?? identity.name;
      const status = identity.status ?? change.update.status;
      if (
        !timeline &&
        (connection === 'connecting' || connection === 'reconnecting') &&
        previous.live?.bot_id === bot
      ) {
        return { ...previous, ...identity, name, connection, viewport: next };
      }
      if (connection === 'disconnected' || !timeline) {
        return { name, status, connection, viewport: next };
      }
      const live: Timeline = JSON.parse(timeline);
      if (live.generation !== generation || live.bot_id !== bot) {
        return { ...identity, connection: 'disconnected', viewport: next };
      }
      const sameCursor = previous.opening === opening && previous.live?.generation === generation;
      return {
        live,
        name,
        status,
        connection,
        opening,
        history: sameCursor ? previous.history : undefined,
        viewport: sameCursor ? previous.viewport : next,
      };
    }
  }
}
