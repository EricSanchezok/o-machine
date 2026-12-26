// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { directoryLabels } from './directoryLabels';
import type { Service } from './types';

export type TodoStatus = 'pending' | 'in_progress' | 'blocked' | 'done' | 'skipped';
export type TodoItem = { id: number; title: string; note: string | null; status: TodoStatus };
export type TodoList = {
  bot_id: string;
  goal: string | null;
  revision: string;
  state: 'active' | 'paused' | 'completed';
  progress: { total: number; done: number; blocked: number; skipped: number };
  items: TodoItem[];
};
export type ScheduledJob = {
  id: string;
  title: string;
  status: 'active' | 'paused' | 'completed' | 'cancelled';
  managed: boolean;
  updated_at_ms: number;
  last_fired_at_ms: number | null;
  next_fire_at_ms: number | null;
};
export type MemoryEntry = {
  id: string;
  bank: string;
  kind: 'world' | 'experience' | 'observation';
  content: string;
  tags: string[];
  ingested_at_ms: number;
};
export type ServerState =
  'disabled' | 'connecting' | 'ready' | 'needs_auth' | 'pin_mismatch' | 'degraded' | 'circuit_open';
export type ServerSummary = {
  name: string;
  state: ServerState;
  enabled: boolean;
  tools_count: number;
  filtered_tools_count: number;
  last_transition_ms: number | null;
};
export type DevicePhase =
  | 'detached'
  | 'safety_locked'
  | 'ready_idle'
  | 'cerebellum_active'
  | 'brain_tool_active'
  | 'emergency_hold'
  | 'paused_by_human';
export type BodySession = {
  body_id: string;
  display_name: string;
  kind_label: string | null;
  online: boolean;
  state: DevicePhase;
  bound_bot_id: string | null;
  safety_locked: boolean;
  last_perception_at_ms: number | null;
  total_steps: string;
};

// Match the to-do contract for paste, save and read-back after an uncertain result.
// The editor can wrap without storing line breaks in a task title or note.
export function todoFieldValue(text: string) {
  return text.match(/\P{White_Space}+/gu)?.join(' ') ?? '';
}

type Cursor = { cursor: string | null };
export type ServiceOperations = {
  list_todos: [Cursor, { lists: TodoList[]; next_cursor: string | null }];
  update_todo: [
    {
      bot_id: string;
      revision: string;
      edit: { id: number; title: string; note: string; status: TodoStatus };
    },
    null,
  ];
  list_jobs: [Cursor, { jobs: ScheduledJob[]; next_cursor: string | null }];
  set_job_paused: [{ job_id: string; updated_at_ms: number; paused: boolean }, null];
  search_memory: [{ query: string }, MemoryEntry[]];
  read_memory: [{ memory_id: string }, MemoryEntry];
  list_servers: [undefined, ServerSummary[]];
  list_tools: [{ server: string }, { name: string; mounted: boolean }[]];
  list_devices: [undefined, BodySession[]];
  inspect_device: [{ body_id: string }, BodySession];
};

const required = {
  location: ['watch', 'resolve'],
  push: ['status', 'register', 'update', 'presence', 'resolve', 'remove'],
  workspace: ['workspace.list'],
  todo: ['list'],
  scheduler: ['job.list'],
  memory: ['list', 'search'],
  mcp: ['list'],
  embodied: ['session.list'],
  speech: ['status', 'preview', 'synthesize', 'recognize'],
} as const;
export type ServiceKind = keyof typeof required;
export type ServiceDestination = Exclude<ServiceKind, 'workspace'>;

export function serviceKind({ interface: contract, actions }: Service): ServiceKind | null {
  const match = /^([a-z]+)@1\.([0-9]+)$/.exec(contract);
  const name = match?.[1];
  if (name === 'speech' && Number(match?.[2]) < 1) return null;
  if (!name || !Object.hasOwn(required, name)) return null;
  const kind = name as ServiceKind;
  return required[kind].every((action) => actions.includes(action)) ? kind : null;
}

// Distinguish every custom instance and every ambiguous choice. The default
// namespace adds no information when it is also the only service of its kind.
export function serviceDirectoryRows(services: readonly Service[]) {
  const counts = new Map<ServiceKind, number>();
  const entries: { service: Service; kind: ServiceKind | null; deviceWide: boolean }[] = [];
  const customNames = new Map<string, string>();
  for (const service of services) {
    const kind = serviceKind(service);
    // A device has one permission state and one set of delivery preferences.
    const deviceWide = kind === 'location' || kind === 'push';
    if (kind) {
      if (deviceWide && counts.has(kind)) continue;
      counts.set(kind, (counts.get(kind) ?? 0) + 1);
    } else {
      customNames.set(service.namespace, serviceTitle(service));
    }
    entries.push({ service, kind, deviceWide });
  }
  const titles = directoryLabels(customNames, { useIdAsName: true });
  return entries.map(({ service, kind, deviceWide }) => {
    const showInstance =
      kind && !deviceWide && (kind !== service.namespace || counts.get(kind) !== 1);
    return {
      service,
      kind,
      title: titles.get(service.namespace),
      detail: showInstance ? service.namespace : undefined,
    };
  });
}

// Older directories do not provide a display name. Use the configured name,
// never the wire interface or a list of operations.
function serviceTitle(service: Service) {
  return service.namespace.replace(/[._-]+/g, ' ').trim() || service.namespace;
}
