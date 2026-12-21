// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { native } from './client';
import type { Draft } from './types';

export const draftTextLimit = 60_000;

type DraftStore = Pick<typeof native, 'openDraft' | 'saveDraft'>;
type Edit = { text: string; replyTo: string | null };

// A new screen for the same recipient must see the previous screen's last write.
const writes = new Map<string, Promise<void>>();

export class Editor {
  private readonly key: string;
  private revision?: string;
  private pending?: Edit;
  private writing?: Promise<void>;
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
    await writes.get(this.key);
    const draft = await this.store.openDraft(this.instance, this.bot);
    this.revision = draft.revision;
    this.failure = undefined;
    this.pending = undefined;
    return draft;
  }

  update(edit: Edit) {
    this.pending = edit;
    if (this.writing || this.failure || !this.revision) return;
    this.writing = Promise.resolve().then(() => this.drain());
    writes.set(this.key, this.writing);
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

  async flush(): Promise<string> {
    while (this.writing) await this.writing;
    if (this.failure) throw this.failure;
    if (!this.revision || this.pending) throw new Error('Editor unavailable');
    return this.revision;
  }
}
