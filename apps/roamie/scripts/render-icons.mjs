// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Rebuild the checked-in PNGs with librsvg. Mobile builds only read the PNGs.
import { execFileSync } from 'node:child_process';
import { mkdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const mobile = fileURLToPath(new URL('../mobile/', import.meta.url));
const assets = join(mobile, 'assets');
const { light, dark } = JSON.parse(readFileSync(join(mobile, 'src/design/identity.json'), 'utf8'));
mkdirSync(assets, { recursive: true });

// Match the two round-ended strokes in the progress widget. The adaptive
// foreground occupies 56 of 108 units so Android can mask and move it.
function render(filename, diameter, palette, { opaque = false, stencil = false } = {}) {
  const scale = 1024 * diameter / 40;
  const canvas = opaque ? `<rect width="1024" height="1024" fill="${palette.canvas}"/>` : '';
  const eyes = (color) => `<path d="M-6,-3v6 M6,-3v6" stroke="${color}" stroke-width="5" stroke-linecap="round"/>`;
  const vector = `<svg xmlns="http://www.w3.org/2000/svg" width="1024" height="1024">
    ${canvas}
    <g transform="translate(512 512) scale(${scale})">
      <mask id="mask" x="-20" y="-20" width="40" height="40" maskUnits="userSpaceOnUse">
        <circle r="20" fill="white"/>
        ${stencil ? eyes('black') : ''}
      </mask>
      <rect x="-20" y="-20" width="40" height="40" fill="${palette.sphere}" mask="url(#mask)"/>
      ${stencil ? '' : eyes(palette.eyes)}
    </g>
  </svg>`;
  execFileSync('rsvg-convert', ['--output', join(assets, filename)], { input: vector });
}

render('icon.png', 0.71, light, { opaque: true });
render('icon-dark.png', 0.71, dark, { opaque: true });
render('icon-tinted.png', 0.71, { canvas: '#000000', sphere: '#FFFFFF', eyes: '#000000' }, { opaque: true });
render('foreground.png', 56 / 108, light);
render('foreground-dark.png', 56 / 108, dark);
render('monochrome.png', 56 / 108, dark, { stencil: true });
