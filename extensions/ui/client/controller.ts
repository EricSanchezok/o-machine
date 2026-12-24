// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { AnswerIdentity, AnswerRequest, AnswerView, Interaction } from './contract';

type Send = (request: AnswerRequest) => Promise<AnswerView>;
type Snapshot = { view?: AnswerView; busy: boolean; failed: boolean };

// One instance per mounted occurrence. Every edit uses the revision returned
// by the previous edit. Collapse consecutive moves on a slider, never button
// presses. A conflict or an ambiguous result requires a fresh read.
export class AnswerController {
  private readonly subscribers = new Set<() => void>();
  private readonly queue: Interaction[] = [];
  private readonly identity: AnswerIdentity;
  private send: Send;
  private requestSequence = 0;
  private snapshot: Snapshot = { busy: false, failed: false };

  constructor(identity: AnswerIdentity, send: Send) {
    this.identity = identity;
    this.send = send;
  }

  // Only the connection to the same mounted occurrence may rotate. A
  // settled view remains valid. An interrupted edit may already have been
  // saved, so reload its revision without replaying any queued interactions.
  reconnect(send: Send) {
    if (this.send === send) return;
    this.send = send;
    if (this.snapshot.busy) {
      this.queue.length = 0;
      void this.run();
    }
  }

  getSnapshot = () => this.snapshot;

  subscribe = (notify: () => void) => {
    this.subscribers.add(notify);
    return () => {
      this.subscribers.delete(notify);
      if (this.subscribers.size === 0) this.queue.length = 0;
    };
  };

  open = () => {
    if (!this.snapshot.busy && (!this.snapshot.view || this.snapshot.failed)) void this.run();
  };

  update = (interaction: Interaction) => {
    if (!this.snapshot.view || this.snapshot.failed || !this.subscribers.size) return;
    if (!this.snapshot.busy) {
      void this.run(interaction);
      return;
    }
    const last = this.queue.at(-1);
    if (interaction.type === 'change' && last?.type === 'change' && interaction.id === last.id) {
      this.queue.pop();
    }
    this.queue.push(interaction);
  };

  private publish(state: Snapshot) {
    this.snapshot = state;
    for (const notify of this.subscribers) notify();
  }

  private async run(interaction?: Interaction) {
    const sequence = ++this.requestSequence;
    let view = this.snapshot.view;
    this.publish({ view, busy: true, failed: false });
    try {
      do {
        const request =
          view && interaction
            ? { ...this.identity, interaction, revision: view.revision }
            : this.identity;
        const result = await this.send(request);
        if (sequence !== this.requestSequence) return;
        view = { ...result, images: interaction && view ? view.images : result.images };
        interaction = this.queue.shift();
        this.publish({ view, busy: !!interaction, failed: false });
      } while (interaction && sequence === this.requestSequence);
    } catch {
      if (sequence !== this.requestSequence) return;
      this.queue.length = 0;
      this.publish({ view, busy: false, failed: true });
    }
  }
}
