import type { MotionValue } from 'motion/react';
import type { MouseEventHandler, RefObject } from 'react';
import type { AvatarIntent, AvatarInteraction, PetDockSide } from '@/bridge/generated';

/**
 * Low-frequency visual intent passed to `BoopFaceAvatar` via React props.
 * High-frequency 20Hz cursor `gaze` updates bypass React reconciliation via imperative store
 * subscription inside `useBoopFaceGaze` so `PetSurface` and `PetBubble` never re-render on move.
 */
export type AvatarVisualIntent = Omit<AvatarIntent, 'gaze'>;

export interface AvatarViewProps {
  intent: AvatarVisualIntent;
  panelSkin: string;
  avatarSkin: string;
  avatarRoundness: number;
  avatarSize: number;
  stageWidthPx: number;
  avatarCenterXPt: number;
  unreadBadgeCount: number;
  bodyRef?: RefObject<HTMLDivElement | null>;
  fileDropHover: boolean;
  pressActive: boolean;
  lifting: boolean;
  nearEdge: PetDockSide;
  tiltDeg: MotionValue<number>;
  tapNonce: number;
  dizzyNonce: number;
  onOpenUnreadBadge?: () => void;
  onContextMenu?: MouseEventHandler<HTMLDivElement>;
  onInteract: (interaction: AvatarInteraction) => void;
}
