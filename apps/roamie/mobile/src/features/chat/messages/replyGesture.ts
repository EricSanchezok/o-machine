// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Distances are logical points. Threshold follows the finger, not the
// resisting bubble. Give a resting thumb a small margin before disarming.
export const replyThreshold = 48;
const cancelThreshold = replyThreshold - 6;
export const timeRevealDistance = 80;
export const directionSlop = 12;

export function replyDisplacement(distance: number) {
  'worklet';
  const travel = Math.max(0, distance);
  return travel <= replyThreshold
    ? travel * 0.72
    : replyThreshold * 0.72 + 18 * (1 - Math.exp(-(travel - replyThreshold) / 54));
}

export function replyArmed(distance: number, armed: boolean) {
  'worklet';
  return distance >= (armed ? cancelThreshold : replyThreshold);
}

export function shouldCommitReply(release: {
  distance: number;
  armed: boolean;
  completed: boolean;
  enabled: boolean;
}) {
  'worklet';
  return release.completed && release.enabled && replyArmed(release.distance, release.armed);
}
