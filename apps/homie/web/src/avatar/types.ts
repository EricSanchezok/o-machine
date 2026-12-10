import type { AvatarIntent, AvatarInteraction } from '@/bridge/generated';

export interface AvatarViewProps {
  intent: AvatarIntent;
  uiSkin: string;
  avatarSkin: string;
  avatarRoundness: number;
  fileDropHover: boolean;
  dizzyNonce: number;
  onInteract: (interaction: AvatarInteraction) => void;
}
