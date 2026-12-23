// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { AttachmentPosition, LibraryItem, LocalFile } from '../../../bridge/types';

type ExistingFile = {
  id: string;
  blobId: string;
  name: string;
  mime: string;
  position: AttachmentPosition;
};
export type DraftFile = LocalFile | ExistingFile;
export type FileSelection = { files: DraftFile[]; hasUnsentFiles: boolean };

// A selection belongs to one editor. Keep its private files alive while the
// confirmed delivery is waiting for a draft save, an upload or a receipt.
export class DraftFiles {
  private selected: DraftFile[] = [];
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
      this.discardUnsent();
    };
  }

  get hasUnsent() {
    return !this.sending && this.selected.length > 0;
  }

  attach(item: LibraryItem, fallback: string) {
    if (!this.attached || this.sending) return false;
    const { blob, position } = item;
    const id = `history/${position.event_id}/${position.part_index}`;
    if (this.selected.some((file) => file.id === id)) return true;
    if (this.selected.length >= 8) return false;
    this.selected = this.selected.concat({
      id,
      blobId: blob.blob_id,
      mime: blob.mime,
      name: blob.name || fallback,
      position,
    });
    this.publish();
    return true;
  }

  add(files: LocalFile[]) {
    if (!this.attached || this.sending || this.selected.length + files.length > 8) {
      for (const file of files) this.release(file.id);
      return false;
    }
    this.selected = this.selected.concat(files);
    this.publish();
    return true;
  }

  remove(file: DraftFile) {
    if (this.sending || !this.selected.includes(file)) return;
    this.selected = this.selected.filter((item) => item !== file);
    if (!('position' in file)) this.release(file.id);
    this.publish();
  }

  get mounted() {
    return this.attached;
  }

  get inFlight() {
    return this.sending;
  }

  beginSend() {
    if (!this.attached || this.sending) throw new Error('Selection unavailable');
    this.sending = true;
    if (this.selected.length) this.publish();
    const files: string[] = [];
    const references: { position: AttachmentPosition; draft_index: number; blob_id: string }[] = [];
    this.selected.forEach((file, index) => {
      if ('position' in file)
        references.push({ draft_index: index, position: file.position, blob_id: file.blobId });
      else files.push(file.id);
    });
    return { files, references };
  }

  finishSend(consumed: boolean) {
    this.sending = false;
    if (consumed || !this.attached) this.discardUnsent();
    else if (this.selected.length) this.publish();
  }

  discardUnsent() {
    if (!this.hasUnsent) return;
    for (const file of this.selected) if (!('position' in file)) this.release(file.id);
    this.selected = [];
    if (this.attached) this.publish();
  }

  private publish() {
    this.changed({ files: this.selected, hasUnsentFiles: this.hasUnsent });
  }
}
