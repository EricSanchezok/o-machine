// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import { native } from '../../../bridge/client';
import { draftTextLimit, Editor } from '../../../bridge/editor';
import { ReportFailure } from '../../../bridge/operations';
import { DraftFiles, type FileSelection } from './draftFiles';

export function useEditor(instance: string, bot: string | null) {
  const report = useContext(ReportFailure);
  const reportRef = useRef(report);
  useEffect(() => {
    reportRef.current = report;
  }, [report]);
  const [selection, setSelection] = useState<FileSelection>({ files: [], hasUnsentFiles: false });
  const [attachments] = useState(
    () => new DraftFiles((id) => native.releaseFile(id), setSelection),
  );
  useEffect(() => attachments.mount(), [attachments]);
  const [saveFailed, setSaveFailed] = useState(false);
  const editor = useMemo(
    () => new Editor(native, instance, bot, () => setSaveFailed(true)),
    [instance, bot],
  );
  const [value, setValue] = useState({
    text: '',
    replyTo: null as string | null,
    ready: false,
    locked: false,
  });
  const latest = useRef(value);
  const readVersion = useRef(0);
  const reload = useCallback(async () => {
    const version = ++readVersion.current;
    const draft = await editor.open().catch((error) => {
      if (version === readVersion.current) setSaveFailed(true);
      throw error;
    });
    if (version !== readVersion.current) return;
    setSaveFailed(false);
    const next = {
      text: draft.text,
      replyTo: draft.replyTo,
      ready: true,
      locked: draft.awaitingReceipt,
    };
    latest.current = next;
    setValue(next);
    return draft;
  }, [editor]);

  useEffect(() => {
    const loading = { ...latest.current, ready: false };
    latest.current = loading;
    setValue(loading);
    let current = true;
    void reload().catch((error) => {
      if (!current) return;
      reportRef.current(error);
    });
    return () => {
      current = false;
      readVersion.current++;
    };
  }, [reload]);
  const update = useCallback(
    (fields: { text?: string; replyTo?: string | null }) => {
      if (!latest.current.ready || latest.current.locked || attachments.inFlight) return false;
      const next = { ...latest.current, ...fields };
      if (!editor.update({ text: next.text, replyTo: next.replyTo })) return false;
      latest.current = next;
      setValue(next);
      return true;
    },
    [editor, attachments],
  );
  const reply = useCallback((replyTo: string) => update({ replyTo }), [update]);
  async function send(generation: string, onSent: () => void) {
    const { files, references } = attachments.beginSend();
    let sentRevision: string | undefined;
    let consumed = false;
    try {
      await editor.submit((revision) => {
        sentRevision = revision;
        return native.submit(
          generation,
          bot,
          revision,
          latest.current.locked ? [] : files,
          JSON.stringify(latest.current.locked ? [] : references),
        );
      });
      consumed = true;
      if (attachments.mounted) onSent();
    } finally {
      // A lost receipt can still mean the native editor has reserved the
      // submitted instruction. Never attach those files to a different send.
      try {
        if (sentRevision && attachments.mounted) {
          const draft = await reload();
          if (draft && (draft.awaitingReceipt || draft.revision !== sentRevision)) consumed = true;
        }
      } finally {
        attachments.finishSend(consumed);
      }
    }
  }

  return {
    attachments,
    ...selection,
    send,
    editor,
    reload,
    text: value.text,
    ready: value.ready,
    saveFailed,
    locked: value.locked,
    replyTo: value.replyTo,
    change: (text: string) => update({ text }),
    append(text: string) {
      const current = latest.current.text;
      const combined = current ? `${current}\n${text}` : text;
      return combined.length <= draftTextLimit && update({ text: combined });
    },
    reply,
    unquote: () => update({ replyTo: null }),
  };
}
