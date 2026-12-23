// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { size, space, typography } from '../../design/tokens';

// Measure the space between the header and controls. Both can wrap when
// people enlarge the system font or resize a floating window.
export function callLayout(width: number, height: number, fontScale: number) {
  const line = Math.ceil(typography.body.lineHeight * fontScale) + space.hair;
  const face = Math.min(width * 0.42, size.thumbnail * 2);
  const compact = height < face + space.wide * 2 + space.large * 3 + line * 6;
  const gap = compact ? space.small : space.large;
  const inset = compact ? space.small : space.wide;
  // Leave room for two lines of status, including the final countdown.
  const available = height - inset * 2 - line * 2;
  const avatar = compact
    ? Math.max(0, Math.min(size.thumbnail, face, available - gap * 2 - line * 2))
    : face;
  const avatarSize = avatar >= size.buttonFace ? avatar : 0;
  // Use the same size on entry. Only very short windows need to trade
  // the idle face for the status when a call starts.
  const idleCandidate = Math.max(0, Math.min(face, height - inset * 2));
  const idleAvatarSize = avatarSize || (idleCandidate >= size.buttonFace ? idleCandidate : 0);
  const captions = available - (avatarSize ? avatarSize + gap : 0);
  const captionCount: 0 | 1 | 2 = captions < line + gap ? 0 : compact ? 1 : 2;
  const captionLines = captionCount
    ? Math.min(5, Math.floor((captions / captionCount - gap) / line))
    : 0;
  return { avatarSize, idleAvatarSize, captionCount, captionLines, gap, inset };
}
