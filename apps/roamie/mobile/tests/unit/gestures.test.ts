// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import {
  constrainPhoto,
  doubleTapZoom,
  fittedSize,
  originalFit,
  photoDragMode,
  pullToClose,
  shouldMovePhoto,
  thumbnailTransform,
  zoomPhoto,
} from '../../src/features/chat/media/photoGeometry';
import {
  replyArmed,
  replyDisplacement,
  replyThreshold,
  shouldCommitReply,
} from '../../src/features/chat/messages/replyGesture';

test('a right swipe arms on entry, re-arms after retreat and commits only at release', () => {
  const travel = [0, 12, 47, 48, 46, 48, 45, 52, 36, 48, 49];
  let crossings = 0;
  let armed = false;
  for (const distance of travel) {
    const ready = replyArmed(distance, armed);
    if (!armed && ready) crossings++;
    armed = ready;
  }
  assert.equal(crossings, 2);
  const release = { distance: 47, armed: true, completed: true, enabled: true };
  assert.equal(shouldCommitReply(release), true);
  assert.equal(shouldCommitReply({ ...release, armed: false }), false);
  assert.equal(shouldCommitReply({ ...release, distance: 40 }), false);
  assert.equal(shouldCommitReply({ ...release, completed: false }), false);
  assert.equal(shouldCommitReply({ ...release, enabled: false }), false);
  assert.equal(shouldCommitReply({ ...release, distance: -150 }), false);
  assert.equal(shouldCommitReply({ ...release, distance: replyThreshold, armed: false }), true);
});

test('the bubble never moves left during a reply and resists long drags without a jump', () => {
  assert.equal(replyDisplacement(-20), 0);
  const edge = replyDisplacement(replyThreshold);
  assert.ok(edge > 33 && edge < 36);
  for (let distance = 1; distance <= 1200; distance++) {
    const step = replyDisplacement(distance) - replyDisplacement(distance - 1);
    assert.ok(step >= 0 && step < 1);
  }
  assert.ok(replyDisplacement(1200) < 54);
});

const portrait = { width: 400, height: 800 };
const landscape = { width: 800, height: 400 };
const center = { x: 0, y: 0 };

test('fit and pan limits follow the actual letterbox when the viewport rotates', () => {
  const photo = fittedSize(landscape, portrait);
  assert.deepEqual(photo, { width: 400, height: 200 });
  assert.deepEqual(fittedSize(portrait, landscape), { width: 200, height: 400 });
  assert.deepEqual(constrainPhoto({ scale: 2, x: 1111, y: -1111 }, photo, portrait), {
    scale: 2,
    x: 200,
    y: 0,
  });
  assert.deepEqual(
    constrainPhoto({ scale: 2, x: -1111, y: 1111 }, fittedSize(portrait, landscape), landscape),
    { scale: 2, x: 0, y: 200 },
  );
});

test('zoom preserves the touched pixel through a moving focal point and clamps both extremes', () => {
  const touch = { x: 60, y: 20 };
  const zoomed = zoomPhoto(originalFit, touch, touch, doubleTapZoom, portrait, portrait);
  assert.equal(touch.x * zoomed.scale + zoomed.x, touch.x);
  assert.equal(touch.y * zoomed.scale + zoomed.y, touch.y);
  const moved = zoomPhoto(zoomed, touch, { x: -15, y: 22 }, 3, portrait, portrait);
  assert.equal(touch.x * moved.scale + moved.x, -15);
  assert.equal(touch.y * moved.scale + moved.y, 22);
  assert.deepEqual(zoomPhoto(moved, touch, center, 0.25, portrait, portrait), originalFit);
  assert.equal(zoomPhoto(originalFit, center, center, 80, portrait, portrait).scale, 5);
});

test('a viewer returns to the source tile in the same viewport without stretching a crop', () => {
  const tile = { left: 120, top: 320, width: 240, height: 120, viewport: portrait };
  const fitted = { width: 360, height: 180 };
  assert.deepEqual(thumbnailTransform(tile, fitted, portrait), { x: 40, y: -20, scale: 2 / 3 });
  assert.equal(thumbnailTransform({ ...tile, height: 240 }, fitted, portrait)?.scale, 2 / 3);
  assert.equal(thumbnailTransform(tile, fitted, landscape), undefined);
  assert.equal(thumbnailTransform({ ...tile, top: -121 }, fitted, portrait), undefined);
  assert.equal(thumbnailTransform(undefined, fitted, portrait), undefined);
});

test('pulling either way dismisses the controls first and keeps the photo near the anchor', () => {
  assert.deepEqual(pullToClose(0, 800), { y: 0, scale: 1, backdrop: 1, controls: 1 });
  const half = pullToClose(132, 800);
  assert.equal(half.controls, 0);
  assert.equal(half.backdrop, 0.5);
  assert.ok(half.y > 0 && half.y < 66);
  assert.deepEqual(pullToClose(-132, 800), { ...half, y: -half.y });
  const end = pullToClose(320, 800);
  assert.equal(end.backdrop, 0);
  assert.ok(end.scale > 0.9);
});

test('a zoomed drag cannot switch or close a photo and a short reversed flick returns home', () => {
  assert.equal(photoDragMode(1, -65, 2), 'page');
  assert.equal(photoDragMode(1, 4, 50), 'close');
  assert.equal(photoDragMode(2.5, 0, 600), 'pan');
  assert.equal(photoDragMode(2.5, -100, 1), 'pan');
  assert.equal(shouldMovePhoto(4, 1000, 500), false);
  assert.equal(shouldMovePhoto(-39, 900, 500), false);
  assert.equal(shouldMovePhoto(-39, -900, 500), true);
  assert.equal(shouldMovePhoto(39, 900, 500), true);
  assert.equal(shouldMovePhoto(122, 0, 1000), false);
  assert.equal(shouldMovePhoto(-123, 0, 1000), true);
});
