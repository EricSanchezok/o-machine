import type { RefObject } from 'react';
import type { AvatarIntent, AvatarInteraction } from '@/bridge/generated';

/** Instantaneous OS window drag velocity in logical pixels per frame. */
export interface DragVelocitySample {
  vx: number;
  vy: number;
  dragging: boolean;
}

export interface AvatarViewProps {
  intent: AvatarIntent;
  skin: string;
  dragVelocityRef: RefObject<DragVelocitySample>;
  fileDropHover: boolean;
  onInteract: (interaction: AvatarInteraction) => void;
}
