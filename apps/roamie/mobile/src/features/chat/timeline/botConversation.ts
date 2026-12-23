// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { BotRow, Step } from '../../../bridge/types';
import type { translator } from '../../../i18n/locale';
import { fileKind } from '../../../media/fileType';
import { stepDescription } from './stepDescriptions';

type Translate = ReturnType<typeof translator>;
export type BotProcess = Extract<BotRow, { kind: 'process' }>;
export type BotMessage = Extract<BotRow, { kind: 'message' }>;
export type BotItem = { key: string; row: BotRow };

// The core folds adjacent operations together. Anchoring a block to the
// preceding message preserves the open sheet when a live call gains its ID.
export function botItems(rows: readonly BotRow[]): BotItem[] {
  let preceding: string | undefined;
  return rows.map((row) => {
    if (row.kind === 'message') {
      preceding = row.event_id;
      return { key: `message/${preceding}`, row };
    }
    const key = preceding ? `after/${preceding}` : `process/${row.first_event_id ?? 'pending'}`;
    return { key, row };
  });
}

const originLabels = {
  foreground: 'botInputMain',
  other_bot: 'botInputBot',
  other_source: 'botInputOther',
  extension: 'botInputExtension',
} as const;

export function botMessageStyle(origin: BotMessage['origin']) {
  return {
    incoming: origin === 'assistant',
    label: origin === 'assistant' || origin === 'this_device' ? undefined : originLabels[origin],
  };
}

// Only fold the two explicit forms of a delegated attachment reference.
// Expansion and copying always read the source. A hash elsewhere in prose,
// code or a person's own message is ordinary text.
export function botDisplayParts(message: BotMessage, t: Translate, expanded: boolean) {
  const { origin, parts } = message;
  if (expanded || (origin !== 'foreground' && origin !== 'other_bot')) return parts;
  const pictures = new Set(
    parts.flatMap((part) =>
      part.kind === 'blob' && fileKind(part.blob.mime) === 'image' ? [part.blob.blob_id] : [],
    ),
  );
  return parts.map((part) => {
    if (part.kind !== 'text') return part;
    const text = part.text.replace(
      /([（(])blob(?: ID[:：][ \t]*|[ \t]+)(sha256:[a-f0-9]{64})([)）])/g,
      (original, left: string, id: string, right: string) => {
        if ((left === '(') !== (right === ')')) return original;
        if (pictures.has(id)) return '';
        return t('attachmentReference');
      },
    );
    if (text === part.text) return part;
    // Keep one expandable caption even when every reference has a picture.
    return { ...part, text: text.trim() ? text : t('attachmentReference') };
  });
}

export function stepLabel(step: Step, t: Translate) {
  if (step.kind === 'thinking') return t(step.event_id ? 'thoughts' : 'thinking');
  const description = stepDescription(step.name);
  return description ? t(description) : step.name || t('unnamedStep');
}

export function isActiveStep(step: Step) {
  return step.kind === 'thinking'
    ? step.event_id === null
    : step.phase === 'running' || step.phase === 'staged';
}

export function processSummary(block: BotProcess, t: Translate) {
  const actions = block.steps.filter((step) => step.kind === 'capability');
  const active = block.interrupted ? undefined : block.steps.findLast(isActiveStep);
  let label: string;
  if (block.interrupted) label = t('interrupted');
  else if (active) label = stepLabel(active, t);
  else if (actions.length === 0) label = t('thoughts');
  else if (actions.length === 1) label = stepLabel(actions[0], t);
  else label = t('actionCount', { count: actions.length });
  const failures = actions.filter((step) => step.phase === 'failed').length;
  return { label, failures, active: !!active, expandable: actions.length > 0 };
}

// Preserve chronological order and all outcomes. Only adjacent calls with a
// known identical name share a disclosure. A result without a call is distinct.
export function groupSteps(steps: readonly Step[]) {
  const groups: { key: string; steps: Step[] }[] = [];
  for (const [index, step] of steps.entries()) {
    const group = groups.at(-1);
    const previous = group?.steps[0];
    if (
      group &&
      step.kind === 'capability' &&
      step.name &&
      previous?.kind === 'capability' &&
      previous.name === step.name
    ) {
      group.steps.push(step);
    } else {
      const name = step.kind === 'thinking' ? 'thinking' : step.name;
      groups.push({ key: `${index}/${name}`, steps: [step] });
    }
  }
  return groups;
}
