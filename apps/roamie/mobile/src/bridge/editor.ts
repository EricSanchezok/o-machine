// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { native } from './client';
import type { Draft } from './types';

export const draftTextLimit = 60_000;

type DraftStore = Pick<typeof native, 'openDraft' | 'saveDraft'>;
type Edit = { text: string; replyTo: string | null };

// Reopening a recipient waits for its previous save or confirmed submission.
const writes = new Map<string, Promise<void>>();

export class Editor {
  private readonly key: string;
  private revision?: string;
  private pending?: Edit;
  private writing?: Promise<void>;
  private submitting = false;
  private failure?: unknown;

  constructor(
    private readonly store: DraftStore,
    private readonly instance: string,
    private readonly bot: string | null,
    private readonly report: (error: unknown) => void,
  ) {
    this.key = JSON.stringify([instance, bot]);
  }

  async open(): Promise<Draft> {
    while (writes.has(this.key)) await writes.get(this.key);
    const draft = await this.store.openDraft(this.instance, this.bot);
    this.revision = draft.revision;
    this.failure = undefined;
    this.pending = undefined;
    return draft;
  }

  update(edit: Edit): boolean {
    // A late input or quote event must not replace the delivery barrier.
    if (this.submitting) return false;
    this.pending = edit;
    if (this.writing || this.failure || !this.revision) return true;
    this.writing = Promise.resolve().then(() => this.drain());
    writes.set(this.key, this.writing);
    return true;
  }

  private async drain() {
    try {
      while (this.pending && this.revision) {
        const edit = this.pending;
        this.pending = undefined;
        this.revision = await this.store.saveDraft(
          this.instance,
          this.bot,
          this.revision,
          edit.text,
          edit.replyTo,
        );
      }
    } catch (error) {
      this.failure = error;
      this.report(error);
    } finally {
      if (writes.get(this.key) === this.writing) writes.delete(this.key);
      this.writing = undefined;
    }
  }

  // Set the recipient's barrier before the first suspension. A different
  // screen can then reopen the stored result, including an uncertain receipt.
  async submit(deliver: (revision: string) => Promise<void>): Promise<void> {
    if (this.submitting) throw new Error('Submission in progress');
    this.submitting = true;
    const request = this.flush().then(deliver);
    // Only the original caller reports a failure. The new editor reads the
    // authoritative draft after either result.
    const settled = request.catch(() => {});
    writes.set(this.key, settled);
    try {
      await request;
    } finally {
      this.submitting = false;
      if (writes.get(this.key) === settled) writes.delete(this.key);
    }
  }

  async flush(): Promise<string> {
    while (this.writing) await this.writing;
    if (this.failure) throw this.failure;
    if (!this.revision || this.pending) throw new Error('Editor unavailable');
    return this.revision;
  }
}
