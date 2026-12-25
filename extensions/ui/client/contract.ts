// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { Drawing } from './drawing';

// These are the projected, trusted native fields. Authored code, application
// callbacks, local memory and raw data resources are not part of the bridge.
export type AnswerIdentity = {
  document_id: string;
  thread: string;
  event_id: string;
};

export type Interaction =
  | { type: 'change'; id: string; value: string | number | boolean }
  | { type: 'press'; id: string }
  | { type: 'reset' };

export type AnswerRequest = AnswerIdentity &
  ({ interaction?: never; revision?: never } | { interaction: Interaction; revision: string });

export type TodoTarget = { bot: string; item: number; revision: string };
export type TodoReview = {
  target: TodoTarget;
  namespace: string;
  owner: string;
  title: string;
  goal: string | null;
};

export type Slider = {
  type: 'Slider';
  id: string;
  label: string;
  value: number;
  min: number;
  max: number;
  step: number;
};

export type AnswerField =
  | {
      type: 'NumberInput';
      id: string;
      label: string;
      value: number;
      min: number | null;
      max: number | null;
    }
  | { type: 'TextInput'; id: string; label: string; value: string };

export type ChartPoint = { label: string; value: number };
export type AnswerChart = {
  type: 'Chart';
  style: 'bar' | 'line';
  points: ChartPoint[];
  comparison?: { primary: string | null; others: { name: string; values: number[] }[] };
  positions?: number[];
  selected_index?: number;
};
export type AnswerTable = { type: 'Table'; columns: string[]; rows: string[][]; total: number };
export type AnswerPath = { type: 'Path'; label: string; points: [number, number][] };

export type Choice = {
  type: 'Select' | 'Tabs';
  id: string;
  label: string;
  options: string[];
  value: string;
};

export type AnswerElement =
  | { type: 'Row' | 'Stack' | 'Grid'; children: AnswerElement[] }
  | { type: 'Section' | 'Details'; label: string; children: AnswerElement[] }
  | { type: 'Text' | 'Heading'; text: string }
  | { type: 'Metric'; label: string; value: string }
  | { type: 'Image'; source: string; label: string }
  | AnswerChart
  | AnswerTable
  | AnswerPath
  | AnswerField
  | Slider
  | Choice
  | Drawing
  | { type: 'Toggle'; id: string; label: string; value: boolean }
  | { type: 'LocalButton'; id: string; label: string }
  | { type: 'Continue'; message: string }
  | ({ type: 'CompleteTodo' } & TodoTarget);

export type AnswerView = {
  revision: string;
  reset: 'hidden' | 'initial' | 'modified';
  elements: AnswerElement[];
  /** Reads carry all images. Edits return an empty map and reuse immutable images from the last read. */
  images: Record<string, string>;
};
