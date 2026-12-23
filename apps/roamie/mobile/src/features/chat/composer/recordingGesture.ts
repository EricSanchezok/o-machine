// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

export type TouchPoint = {
  pageX?: number;
  pageY?: number;
  identifier?: string | number;
};

// Tracks one press-and-hold gesture synchronously outside React's render cycle
// so multi-touch events, threshold haptics, and non-touch activations stay exact.
export class HoldGesture {
  private origin: { x: number; y: number; identifier?: string | number } | null = null;
  private cancelling = false;
  private activePressId = 0;

  constructor(private readonly cancelDistance: number) {}

  get pressId() {
    return this.activePressId;
  }

  pressIn({ pageX, pageY, identifier }: TouchPoint) {
    this.activePressId++;
    this.cancelling = false;
    this.origin =
      typeof pageX === 'number' && typeof pageY === 'number'
        ? { x: pageX, y: pageY, identifier }
        : null;
  }

  beginHold() {
    this.cancelling = false;
  }

  matchesTouch({ identifier }: TouchPoint) {
    if (!this.origin || this.origin.identifier === undefined || identifier === undefined) {
      return true;
    }
    return this.origin.identifier === identifier;
  }

  isOutside(point: TouchPoint) {
    if (!this.origin || !this.matchesTouch(point)) return false;
    if (typeof point.pageX !== 'number' || typeof point.pageY !== 'number') return false;
    return (
      Math.max(Math.abs(this.origin.x - point.pageX), Math.abs(this.origin.y - point.pageY)) >=
      this.cancelDistance
    );
  }

  move(point: TouchPoint): 'hold' | 'holdCancel' | null {
    if (!this.matchesTouch(point)) return null;
    const next = this.isOutside(point);
    if (next === this.cancelling) return null;
    this.cancelling = next;
    return next ? 'holdCancel' : 'hold';
  }

  reset() {
    this.activePressId++;
    this.origin = null;
    this.cancelling = false;
  }
}
