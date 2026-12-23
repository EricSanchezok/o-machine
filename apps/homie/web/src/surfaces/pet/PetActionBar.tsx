import { Tooltip } from '@base-ui/react/tooltip';
import { motion, type Variants } from 'motion/react';
import type { ComponentType } from 'react';
import type { PetOverlayAlign, PetTrayPlacement } from '@/bridge/generated';
import { cn } from '@/design/cn';
import { ChatIcon, DndIcon, DockEdgeIcon, PanelExpandIcon } from '@/design/icons';
import { SPRING_SNAPPY } from '@/design/motion';

export interface PetActionBarProps {
  dnd: boolean;
  docked: boolean;
  panelFrontmost: boolean;
  align: PetOverlayAlign;
  placement?: PetTrayPlacement;
  stageWidthPx: number;
  avatarCenterXPt: number;
  className?: string;
  onOpenComposer: () => void;
  onToggleDnd: () => void;
  onToggleDock: () => void;
  onTogglePanel: () => void;
  onPointerActivity: () => void;
}

interface OrbSpec {
  id: string;
  title: string;
  icon: ComponentType<{ className?: string }>;
  tone: 'primary' | 'default';
  active: boolean;
  /** Gentle smile-arc vertical offset beneath Homie's rounded chin. */
  arcY: number;
  /** Horizontal offset from Homie's center so each orb blooms out of center on enter. */
  fromCenterX: number;
  onClick: () => void;
}

const ORB_BLOOM_SPRING = {
  type: 'spring' as const,
  stiffness: 420,
  damping: 24,
  mass: 0.75,
};

const TRAY_VARIANTS: Variants = {
  hidden: {},
  visible: {},
  exit: {},
};

const ORB_SLOT_VARIANTS: Variants = {
  hidden: (custom: { arcY: number; fromCenterX: number; sign: number }) => ({
    opacity: 0,
    scale: 0.25,
    x: custom.fromCenterX,
    y: -26 * custom.sign,
  }),
  visible: (custom: { index: number; arcY: number; sign: number }) => ({
    opacity: 1,
    scale: 1,
    x: 0,
    y: custom.arcY * custom.sign,
    transition: {
      ...ORB_BLOOM_SPRING,
      delay: custom.index * 0.04,
    },
  }),
  exit: (custom: { sign: number }) => ({
    opacity: 0,
    scale: 0.78,
    y: -6 * custom.sign,
    transition: {
      duration: 0.11,
      ease: 'easeOut',
    },
  }),
};

/**
 * Four standalone arc-floating circular droplet orbs blooming near Homie (`PetActionBar`).
 *
 * Strictly tokenized against `tokens.css` (Warm Ivory & Clear Glass, Light & Dark) with zero
 * outer container box and zero heavy Panel dependencies.
 */
export function PetActionBar({
  dnd,
  docked,
  panelFrontmost,
  align,
  placement = 'below',
  stageWidthPx,
  avatarCenterXPt,
  className,
  onOpenComposer,
  onToggleDnd,
  onToggleDock,
  onTogglePanel,
  onPointerActivity,
}: PetActionBarProps) {
  const sign = placement === 'above' ? -1 : 1;
  // Compute each 36px orb's bloom origin directly from Homie's stationary body X so orbs fan
  // naturally inward when docked Left or Right (bar total width = 4*36 + 3*10 = 174px).
  const BAR_WIDTH_PX = 174;
  const EDGE_INSET_PX = 12;
  const barLeftX =
    align === 'left'
      ? EDGE_INSET_PX
      : align === 'right'
        ? Math.max(EDGE_INSET_PX, stageWidthPx - BAR_WIDTH_PX - EDGE_INSET_PX)
        : (stageWidthPx - BAR_WIDTH_PX) * 0.5;
  const bloomFromX = (orbIndex: number) => {
    const orbCenterX = barLeftX + orbIndex * 46 + 18;
    return Math.round(avatarCenterXPt - orbCenterX);
  };

  const orbs: OrbSpec[] = [
    {
      id: 'chat',
      title: '聊一句',
      icon: ChatIcon,
      tone: 'primary',
      active: false,
      arcY: -5,
      fromCenterX: bloomFromX(0),
      onClick: onOpenComposer,
    },
    {
      id: 'dnd',
      title: dnd ? '关闭勿扰' : '勿扰休眠',
      icon: DndIcon,
      tone: 'default',
      active: dnd,
      arcY: 1,
      fromCenterX: bloomFromX(1),
      onClick: onToggleDnd,
    },
    {
      id: 'dock',
      title: docked ? '取消贴边躲藏' : '贴边半探头躲藏',
      icon: DockEdgeIcon,
      tone: 'default',
      active: docked,
      arcY: 1,
      fromCenterX: bloomFromX(2),
      onClick: onToggleDock,
    },
    {
      id: 'panel',
      title: panelFrontmost ? '收起主面板' : '打开主面板',
      icon: PanelExpandIcon,
      tone: 'default',
      active: panelFrontmost,
      arcY: -5,
      fromCenterX: bloomFromX(3),
      onClick: onTogglePanel,
    },
  ];

  const tooltipSide = placement === 'above' ? 'top' : 'bottom';

  return (
    <motion.div
      data-no-drag="true"
      variants={TRAY_VARIANTS}
      initial="hidden"
      animate="visible"
      exit="exit"
      onPointerEnter={onPointerActivity}
      onPointerMove={onPointerActivity}
      role="toolbar"
      aria-label="Homie 快捷动作"
      className={cn('inline-flex items-center gap-2.5 select-none', className)}
    >
      {orbs.map((orb, index) => {
        const Icon = orb.icon;
        const isToggle = orb.id === 'dnd' || orb.id === 'dock' || orb.id === 'panel';
        return (
          <motion.div
            key={orb.id}
            custom={{ index, arcY: orb.arcY, fromCenterX: orb.fromCenterX, sign }}
            variants={ORB_SLOT_VARIANTS}
          >
            <Tooltip.Root>
              <Tooltip.Trigger
                render={
                  <motion.button
                    type="button"
                    data-no-drag="true"
                    aria-label={orb.title}
                    aria-pressed={isToggle ? orb.active : undefined}
                    whileHover={{ scale: 1.12, y: -3 }}
                    whileTap={{ scale: 0.9 }}
                    transition={SPRING_SNAPPY}
                    onClick={orb.onClick}
                    className={cn(
                      'flex h-9 w-9 cursor-pointer items-center justify-center rounded-pill transition-colors outline-none focus:outline-none',
                      orb.active
                        ? 'homie-tactile-accent text-accent-fg'
                        : orb.tone === 'primary'
                          ? 'homie-tactile text-accent hover:text-accent-hover'
                          : 'homie-tactile text-secondary hover:text-primary',
                    )}
                  >
                    <Icon className="h-4 w-4" />
                  </motion.button>
                }
              />
              <Tooltip.Portal>
                <Tooltip.Positioner
                  side={tooltipSide}
                  sideOffset={8}
                  collisionPadding={8}
                  className="z-70"
                >
                  <Tooltip.Popup className="rounded-pill bg-floating px-2.5 py-1 text-2xs font-medium text-primary shadow-float transition-[transform,opacity] duration-150 ease-out select-none data-[ending-style]:scale-95 data-[ending-style]:opacity-0 data-[starting-style]:scale-95 data-[starting-style]:opacity-0">
                    {orb.title}
                  </Tooltip.Popup>
                </Tooltip.Positioner>
              </Tooltip.Portal>
            </Tooltip.Root>
          </motion.div>
        );
      })}
    </motion.div>
  );
}
