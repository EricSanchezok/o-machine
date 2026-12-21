// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

export type Extent = { width: number; height: number };
export type PhotoOrigin = Extent & { left: number; top: number; viewport: Extent };
export type PhotoAnchor = { initial: PhotoOrigin; measure: () => PhotoOrigin | undefined };
export type Transform = { scale: number; x: number; y: number };

export const originalFit: Transform = { scale: 1, x: 0, y: 0 };
export const doubleTapZoom = 2.5;

export function fittedSize(photo: Extent, frame: Extent): Extent {
  if (photo.width <= 0 || photo.height <= 0) return frame;
  const scale = Math.min(frame.width / photo.width, frame.height / photo.height);
  return { width: photo.width * scale, height: photo.height * scale };
}

// Return to the tile only while the two coordinate systems still match.
// A cropped thumbnail must never stretch the original to fit its bounds.
export function thumbnailTransform(origin: PhotoOrigin | undefined, fitted: Extent, frame: Extent) {
  if (
    !origin ||
    origin.viewport.width !== frame.width ||
    origin.viewport.height !== frame.height ||
    origin.width <= 0 ||
    origin.height <= 0 ||
    fitted.width <= 0 ||
    fitted.height <= 0 ||
    origin.left + origin.width <= 0 ||
    origin.left >= frame.width ||
    origin.top + origin.height <= 0 ||
    origin.top >= frame.height
  )
    return undefined;
  return {
    x: origin.left + origin.width / 2 - frame.width / 2,
    y: origin.top + origin.height / 2 - frame.height / 2,
    scale: Math.min(origin.width / fitted.width, origin.height / fitted.height),
  };
}

// The finger moves farther than the photo. Keep the backdrop and controls
// tied to the gesture even on a cancelled drag or a return to the tile.
export function pullToClose(distance: number, height: number) {
  'worklet';
  const progress = Math.min(1, Math.abs(distance) / Math.max(1, height * 0.33));
  return {
    y: distance * 0.28,
    scale: 1 - 0.06 * progress,
    backdrop: 1 - progress,
    controls: Math.max(0, 1 - 4 * progress),
  };
}

function clampOffset(value: number, content: number, viewport: number) {
  'worklet';
  if (content <= viewport) return 0;
  const limit = (content - viewport) / 2;
  return Math.max(-limit, Math.min(limit, value));
}

// Coordinates are relative to the center of the viewport. A pan cannot
// move a letterboxed edge past its resting place.
export function constrainPhoto(transform: Transform, photo: Extent, frame: Extent): Transform {
  'worklet';
  const { x, y, scale } = transform;
  return {
    scale,
    x: clampOffset(x, photo.width * scale, frame.width),
    y: clampOffset(y, photo.height * scale, frame.height),
  };
}

type Point = { x: number; y: number };

export function zoomPhoto(
  start: Transform,
  origin: Point,
  focal: Point,
  scale: number,
  photo: Extent,
  frame: Extent,
) {
  'worklet';
  const next = Math.max(1, Math.min(5, scale));
  const ratio = next / start.scale;
  return constrainPhoto(
    {
      x: focal.x - (origin.x - start.x) * ratio,
      y: focal.y - (origin.y - start.y) * ratio,
      scale: next,
    },
    photo,
    frame,
  );
}

// Choose one axis when the pan starts. A zoomed image always consumes the
// drag, even when one edge is already flush with the viewport.
export function photoDragMode(scale: number, horizontal: number, vertical: number) {
  'worklet';
  if (scale > 1) return 'pan';
  return Math.abs(horizontal) > Math.abs(vertical) ? 'page' : 'close';
}

export function shouldMovePhoto(distance: number, velocity: number, length: number) {
  'worklet';
  const forward = distance * velocity > 0;
  return (
    Math.abs(distance) > Math.min(length * 0.23, 122) ||
    (Math.abs(distance) > 24 && forward && Math.abs(velocity) > 840)
  );
}
