// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { AnswerIdentity, AnswerRequest, AnswerView, Interaction } from './contract';

type Send = (request: AnswerRequest) => Promise<AnswerView>;
type Snapshot = { view?: AnswerView; busy: boolean; failed: boolean; inputEpoch: number };

// One instance per mounted occurrence. Every edit uses the revision returned
// by the previous edit. Collapse consecutive moves on a slider, never button
// presses. A conflict or an ambiguous result requires a fresh read.
export class AnswerController {
  private readonly subscribers = new Set<() => void>();
  private readonly queue: Interaction[] = [];
  private readonly identity: AnswerIdentity;
  private send: Send;
  private requestSequence = 0;
  private connected?: boolean;
  private recoverOnFailure?: number;
  private snapshot: Snapshot = { busy: false, failed: false, inputEpoch: 0 };

  constructor(identity: AnswerIdentity, send: Send) {
    this.identity = identity;
    this.send = send;
  }

  // Only the connection to the same mounted occurrence may rotate. A
  // settled view remains valid. An interrupted edit may already have been
  // saved, so reload its revision without replaying any queued interactions.
  reconnect(send: Send, visible = true) {
    if (this.send === send) return;
    this.send = send;
    if (!this.snapshot.busy && !this.snapshot.failed) return;
    this.queue.length = 0;
    if (visible) {
      void this.run();
    } else {
      // Retire the old generation immediately. A later open reads the
      // authoritative revision without fetching an off-screen document.
      this.requestSequence++;
      this.publish({ ...this.snapshot, busy: false, failed: true });
    }
  }

  // List rows can pass through the viewport in a single frame. Only open
  // after a short dwell. Already prepared documents can also open offline.
  observe(send: Send, visible: boolean, connected: boolean) {
    // The same transport can come online before a pending read or edit
    // reports its failure. Reconcile it once, only if it actually fails.
    if (!visible || !connected) this.recoverOnFailure = undefined;
    else if (this.connected === false && this.snapshot.busy) {
      this.recoverOnFailure = this.requestSequence;
    }
    this.connected = connected;
    this.reconnect(send, visible && connected);
    const { busy, failed, view } = this.snapshot;
    if (!visible || busy || (failed ? !connected : !!view)) return;
    const timer = setTimeout(this.open, 140);
    return () => clearTimeout(timer);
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
    if (
      interaction.type === 'reset' &&
      (this.snapshot.busy || this.snapshot.view.reset !== 'modified')
    )
      return;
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
    let { view, inputEpoch } = this.snapshot;
    this.publish({ ...this.snapshot, busy: true });
    try {
      do {
        const request =
          view && interaction
            ? { ...this.identity, interaction, revision: view.revision }
            : this.identity;
        const result = await this.send(request);
        if (sequence !== this.requestSequence) return;
        // Preserve in-progress text across ordinary change acknowledgments.
        // A reset or recovery read invalidates drafts, even while focused.
        if (view && (!interaction || interaction.type === 'reset')) inputEpoch++;
        view = { ...result, images: interaction && view ? view.images : result.images };
        this.recoverOnFailure = undefined;
        interaction = this.queue.shift();
        this.publish({ view, busy: !!interaction, failed: false, inputEpoch });
      } while (interaction && sequence === this.requestSequence);
    } catch {
      if (sequence !== this.requestSequence) return;
      this.queue.length = 0;
      if (this.recoverOnFailure === sequence && this.subscribers.size) {
        void this.run();
        return;
      }
      this.publish({ view, busy: false, failed: true, inputEpoch });
    }
  }
}
