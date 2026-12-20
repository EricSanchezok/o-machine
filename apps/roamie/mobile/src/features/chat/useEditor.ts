// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useContext, useEffect, useMemo, useRef, useState } from 'react';
import { request } from '../../bridge/client';
import { Editor } from '../../bridge/editor';
import { ReportFailure } from '../../bridge/operations';

export function useEditor(generation: string, bot: string | null) {
  const report = useContext(ReportFailure);
  const reportRef = useRef(report);
  useEffect(() => {
    reportRef.current = report;
  }, [report]);
  const [saveFailed, setSaveFailed] = useState(false);
  const editor = useMemo(
    () => new Editor(request, generation, bot, () => setSaveFailed(true)),
    [generation, bot],
  );
  const [value, setValue] = useState({
    text: '',
    reply_to: null as string | null,
    ready: false,
    locked: false,
  });
  const latest = useRef(value);
  const readVersion = useRef(0);
  const reload = useCallback(async () => {
    const version = ++readVersion.current;
    const draft = await editor.open();
    if (version !== readVersion.current) return;
    setSaveFailed(false);
    const next = {
      text: draft.content.text,
      reply_to: draft.reply_to,
      ready: true,
      locked: draft.awaiting_receipt,
    };
    latest.current = next;
    setValue(next);
  }, [editor]);

  useEffect(() => {
    const loading = { ...latest.current, ready: false };
    latest.current = loading;
    setValue(loading);
    void reload().catch((error) => {
      setSaveFailed(true);
      reportRef.current(error);
    });
    return () => {
      readVersion.current++;
    };
  }, [reload]);
  function change(fields: { text?: string; reply_to?: string | null }) {
    if (latest.current.locked || !latest.current.ready) return;
    const next = { ...latest.current, ...fields };
    latest.current = next;
    setValue(next);
    editor.update({ text: next.text, reply_to: next.reply_to });
  }
  return {
    editor,
    reload,
    text: value.text,
    ready: value.ready,
    saveFailed,
    locked: value.locked,
    replyTo: value.reply_to,
    change: (text: string) => change({ text }),
    reply: (reply_to: string) => change({ reply_to }),
    unquote: () => change({ reply_to: null }),
  };
}
