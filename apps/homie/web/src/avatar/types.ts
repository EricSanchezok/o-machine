import type { AvatarIntent, AvatarInteraction } from '@/bridge/generated';

/**
 * Low-frequency visual intent passed to `AvatarView` via React props.
 * High-frequency 20Hz cursor `gaze` updates bypass React reconciliation via imperative store
 * subscription inside `useBoopFaceGaze` so `PetSurface` and `PetBubble` never re-render on move.
 */
export type AvatarVisualIntent = Omit<AvatarIntent, 'gaze'>;

export interface AvatarViewProps {
  intent: AvatarVisualIntent;
  panelSkin: string;
  avatarSkin: string;
  avatarRoundness: number;
  fileDropHover: boolean;
  pressActive: boolean;
  tapNonce: number;
  dizzyNonce: number;
  onInteract: (interaction: AvatarInteraction) => void;
}
