import type { AvatarIntent, AvatarInteraction } from '@/bridge/generated';

export interface AvatarViewProps {
  intent: AvatarIntent;
  onInteract: (interaction: AvatarInteraction) => void;
}
