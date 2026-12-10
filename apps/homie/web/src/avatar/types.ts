import type { AvatarIntent, AvatarInteraction } from '@/bridge/generated';

export interface AvatarViewProps {
  intent: AvatarIntent;
  uiSkin: string;
  avatarSkin: string;
  avatarRoundness: number;
  fileDropHover: boolean;
  pressActive: boolean;
  tapNonce: number;
  dizzyNonce: number;
  releaseNonce: number;
  onInteract: (interaction: AvatarInteraction) => void;
}
