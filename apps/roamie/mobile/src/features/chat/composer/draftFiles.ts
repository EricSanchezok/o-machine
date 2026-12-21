// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { LocalFile } from '../../../bridge/types';

export type FileSelection = { files: LocalFile[]; hasUnsentFiles: boolean };

// A selection belongs to one editor. Keep its private files alive while the
// confirmed delivery is waiting for a draft save, an upload or a receipt.
export class DraftFiles {
  private selected: LocalFile[] = [];
  private sending = false;
  private attached = false;

  constructor(
    private readonly release: (id: string) => void,
    private readonly changed: (selection: FileSelection) => void,
  ) {}

  mount() {
    this.attached = true;
    return () => {
      this.attached = false;
      if (!this.sending) this.clear();
    };
  }

  get hasUnsent() {
    return !this.sending && this.selected.length > 0;
  }

  add(files: LocalFile[]) {
    if (!this.attached || this.sending) {
      for (const file of files) this.release(file.id);
      return;
    }
    this.selected = this.selected.concat(files);
    this.publish();
  }

  remove(file: LocalFile) {
    if (this.sending || !this.selected.includes(file)) return;
    this.selected = this.selected.filter((item) => item !== file);
    this.release(file.id);
    this.publish();
  }

  get mounted() {
    return this.attached;
  }

  get inFlight() {
    return this.sending;
  }

  beginSend(): string[] {
    if (!this.attached || this.sending) throw new Error('Selection unavailable');
    this.sending = true;
    if (this.selected.length) this.publish();
    return this.selected.map((file) => file.id);
  }

  finishSend(consumed: boolean) {
    this.sending = false;
    if (consumed || !this.attached) this.clear();
    else if (this.selected.length) this.publish();
  }

  private clear() {
    if (!this.selected.length) return;
    for (const file of this.selected) this.release(file.id);
    this.selected = [];
    if (this.attached) this.publish();
  }

  private publish() {
    this.changed({ files: this.selected, hasUnsentFiles: this.hasUnsent });
  }
}
