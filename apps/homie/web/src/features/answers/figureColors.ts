// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { type DrawingColor, drawingColors } from '@o-machine/interactive-answers';

// The document theme supplies the shared palette, including on WebKit
// versions that predate the CSS light-dark() function.
export function figureColor(name: DrawingColor) {
  switch (name) {
    case 'ink':
      return 'var(--ink-primary)';
    case 'muted':
      return 'var(--ink-secondary)';
    case 'paper':
      return 'var(--surface-elevated)';
    case 'none':
      return 'none';
    default:
      return `var(--figure-${name}, ${drawingColors.light[name]})`;
  }
}
