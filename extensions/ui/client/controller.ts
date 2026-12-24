// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { AnswerIdentity, AnswerRequest, AnswerView, Interaction } from './contract';

type Snapshot = { view?: AnswerView; busy: boolean; failed: boolean };

// One instance per mounted occurrence. Every edit uses the revision returned
// by the previous edit. Collapse consecutive moves on a slider, never button
// presses. A conflict or an ambiguous result requires a fresh read.
export class AnswerController {
  private readonly subscribers = new Set<() => void>();
  private readonly queue: Interaction[] = [];
  private readonly identity: AnswerIdentity;
  private readonly send: (request: AnswerRequest) => Promise<AnswerView>;
  private snapshot: Snapshot = { busy: false, failed: false };

  constructor(identity: AnswerIdentity, send: (request: AnswerRequest) => Promise<AnswerView>) {
    this.identity = identity;
    this.send = send;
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
    let view = this.snapshot.view;
    this.publish({ view, busy: true, failed: false });
    try {
      do {
        const request =
          view && interaction
            ? { ...this.identity, interaction, revision: view.revision }
            : this.identity;
        const result = await this.send(request);
        view = { ...result, images: interaction && view ? view.images : result.images };
        interaction = this.queue.shift();
        this.publish({ view, busy: !!interaction, failed: false });
      } while (interaction);
    } catch {
      this.queue.length = 0;
      this.publish({ view, busy: false, failed: true });
    }
  }
}
