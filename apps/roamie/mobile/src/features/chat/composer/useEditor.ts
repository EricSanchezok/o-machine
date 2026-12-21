// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import { native } from '../../../bridge/client';
import { Editor } from '../../../bridge/editor';
import { ReportFailure } from '../../../bridge/operations';

export function useEditor(instance: string, bot: string | null) {
  const report = useContext(ReportFailure);
  const reportRef = useRef(report);
  useEffect(() => {
    reportRef.current = report;
  }, [report]);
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
      if (latest.current.locked || !latest.current.ready) return;
      const next = { ...latest.current, ...fields };
      latest.current = next;
      setValue(next);
      editor.update({ text: next.text, replyTo: next.replyTo });
    },
    [editor],
  );
  const reply = useCallback((replyTo: string) => update({ replyTo }), [update]);
  return {
    editor,
    reload,
    text: value.text,
    ready: value.ready,
    saveFailed,
    locked: value.locked,
    replyTo: value.replyTo,
    change: (text: string) => update({ text }),
    reply,
    unquote: () => update({ replyTo: null }),
  };
}
