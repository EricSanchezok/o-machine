// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

export interface PairingDecision {
  id: string;
  fromLink: boolean;
}

export interface PairingResolver {
  clearPending: () => void;
  consumeLink: () => void;
  resolvePairing: (id: string, accept: boolean) => Promise<void>;
  paired: () => void;
}

// Consume an invitation link before native resolution activates the pairing and
// emits a home snapshot that can remount RootNavigator while the call awaits.
export async function settlePairingPreview(
  preview: PairingDecision,
  accept: boolean,
  actions: PairingResolver,
) {
  actions.clearPending();
  if (preview.fromLink) actions.consumeLink();
  await actions.resolvePairing(preview.id, accept);
  if (accept) actions.paired();
}
