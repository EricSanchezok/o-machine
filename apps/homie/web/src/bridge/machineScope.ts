import type { MachineSnapshot } from '@/bridge/generated';

// A reconnect rotates the session, while the local draft still belongs to
// the same pairing. Display labels and transport changes never own a draft.
export function activePairingKey(machine: MachineSnapshot): string {
  const profile = machine.machines.find((item) => item.name === machine.activeMachine);
  return JSON.stringify([machine.activeMachine, profile?.machineId, profile?.sourceId]);
}

export function sameSession(before: MachineSnapshot, after: MachineSnapshot): boolean {
  return (
    before === after ||
    (before.session === after.session && activePairingKey(before) === activePairingKey(after))
  );
}
