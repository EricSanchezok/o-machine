import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { homieBridge } from '@/bridge/client';
import type { PetStageEnvelope, PetStageInput, PetTrayMode } from '@/bridge/generated';

const MIN_AVATAR_SIZE_PX = 72;
const MAX_AVATAR_SIZE_PX = 160;
const PET_AVATAR_WIDTH_PAD_PX = 32;
const PET_AVATAR_HEIGHT_PAD_PX = 28;
const PET_BUBBLE_TOP_PX = 212;
const PET_BUBBLE_MIN_WIDTH_PX = 312;
const PET_ACTIONS_BOTTOM_PX = 64;
const PET_ACTIONS_MIN_WIDTH_PX = 224;
const PET_COMPOSER_BOTTOM_PX = 88;
const PET_COMPOSER_MIN_WIDTH_PX = 312;

export type PetAnchorMode = 'top' | 'bottom';

/**
 * Pure single-source envelope math mirroring `o_machine_homie_core::contract::PetStageEnvelope::compute`
 * 1:1 so browser preview and native Tauri runtime agree on every logical pixel.
 */
export function computePetStageEnvelope(
  avatarSize: number,
  hasBubble: boolean,
  tray: PetTrayMode,
): PetStageEnvelope {
  const clamped = Math.max(
    MIN_AVATAR_SIZE_PX,
    Math.min(MAX_AVATAR_SIZE_PX, Math.round(avatarSize)),
  );
  const avatarSlotPt = clamped + PET_AVATAR_HEIGHT_PAD_PX;
  const topPt = hasBubble ? PET_BUBBLE_TOP_PX : 0;
  let bottomPt = 0;
  let trayMinW = 0;
  if (tray === 'actions') {
    bottomPt = PET_ACTIONS_BOTTOM_PX;
    trayMinW = PET_ACTIONS_MIN_WIDTH_PX;
  } else if (tray === 'composer') {
    bottomPt = PET_COMPOSER_BOTTOM_PX;
    trayMinW = PET_COMPOSER_MIN_WIDTH_PX;
  }
  const bubbleMinW = hasBubble ? PET_BUBBLE_MIN_WIDTH_PX : 0;
  const widthPt = Math.max(clamped + PET_AVATAR_WIDTH_PAD_PX, trayMinW, bubbleMinW);
  const heightPt = topPt + avatarSlotPt + bottomPt;
  return {
    widthPt,
    heightPt,
    topPt,
    avatarSlotPt,
    bottomPt,
  };
}

export interface UsePetStageEnvelopeOptions {
  avatarSize: number;
  bubbleVisible: boolean;
  trayMode: PetTrayMode;
}

export interface UsePetStageEnvelopeResult {
  envelope: PetStageEnvelope;
  anchorMode: PetAnchorMode;
  onBubbleExitComplete: () => void;
  onTrayExitComplete: () => void;
}

/**
 * Coordinates Box 1 (`pet`)'s dynamic tight OS window envelope with React/Motion exit animations
 * so Homie stays strictly 0px-jump across every bubble, action-bar, composer, and size transition.
 */
export function usePetStageEnvelope({
  avatarSize,
  bubbleVisible,
  trayMode,
}: UsePetStageEnvelopeOptions): UsePetStageEnvelopeResult {
  const [bubbleEnvelopeOpen, setBubbleEnvelopeOpen] = useState(bubbleVisible);
  const [trayEnvelopeMode, setTrayEnvelopeMode] = useState<PetTrayMode>(trayMode);
  const [anchorMode, setAnchorMode] = useState<PetAnchorMode>('top');

  const bubbleVisibleRef = useRef(bubbleVisible);
  bubbleVisibleRef.current = bubbleVisible;
  const trayModeRef = useRef(trayMode);
  trayModeRef.current = trayMode;

  const appliedRef = useRef<PetStageInput>({ hasBubble: false, tray: 'closed' });
  const queueRef = useRef<Promise<void>>(Promise.resolve());
  const mountedRef = useRef(false);

  // Expand top slot immediately before bubble mounts with bottom-anchor locked synchronously
  // so `topSlot` (`flex-1`) stays 0px until the OS frame expands upward (strictly 0px jump).
  useLayoutEffect(() => {
    if (bubbleVisible) {
      setAnchorMode('bottom');
      setBubbleEnvelopeOpen(true);
    }
  }, [bubbleVisible]);

  // Expand bottom slot immediately before tray/composer mounts with top-anchor locked synchronously
  // so `bottomSlot` (`flex-1`) stays 0px until the OS frame expands downward (strictly 0px jump).
  useLayoutEffect(() => {
    if (trayMode === 'closed') return;
    setTrayEnvelopeMode((cur) => {
      if (cur === 'closed') {
        setAnchorMode('top');
        return trayMode;
      }
      if (cur === 'actions' && trayMode === 'composer') {
        setAnchorMode('top');
        return 'composer';
      }
      return cur;
    });
  }, [trayMode]);

  const onBubbleExitComplete = useCallback(() => {
    if (!bubbleVisibleRef.current) {
      setAnchorMode('bottom');
      setBubbleEnvelopeOpen(false);
    }
  }, []);

  const onTrayExitComplete = useCallback(() => {
    setAnchorMode('top');
    setTrayEnvelopeMode(trayModeRef.current);
  }, []);

  // Synchronize OS window frame strictly in FIFO order, picking the exact invariant CSS anchor
  // ('bottom' for top-height changes, 'top' for bottom-height changes) before each atomic resize.
  useEffect(() => {
    const desired: PetStageInput = {
      hasBubble: bubbleEnvelopeOpen,
      tray: trayEnvelopeMode,
    };
    const prev = appliedRef.current;
    const isInitial = !mountedRef.current;
    mountedRef.current = true;

    const topChanged = desired.hasBubble !== prev.hasBubble;
    const bottomChanged = desired.tray !== prev.tray;
    if (!isInitial && !topChanged && !bottomChanged) return;

    queueRef.current = queueRef.current
      .then(async () => {
        const cur = appliedRef.current;
        const needTop = desired.hasBubble !== cur.hasBubble;
        const needBottom = desired.tray !== cur.tray;

        if (needTop && needBottom) {
          setAnchorMode('bottom');
          const mid: PetStageInput = { hasBubble: desired.hasBubble, tray: cur.tray };
          appliedRef.current = mid;
          await homieBridge.setPetStage(mid);

          setAnchorMode('top');
          appliedRef.current = desired;
          await homieBridge.setPetStage(desired);
          return;
        }

        if (needTop) {
          setAnchorMode('bottom');
        } else {
          setAnchorMode('top');
        }
        appliedRef.current = desired;
        await homieBridge.setPetStage(desired);
      })
      .catch(() => {
        // Native resize failures are non-fatal; keep visual layout consistent.
      });
  }, [bubbleEnvelopeOpen, trayEnvelopeMode]);

  const envelope = computePetStageEnvelope(avatarSize, bubbleEnvelopeOpen, trayEnvelopeMode);

  return {
    envelope,
    anchorMode,
    onBubbleExitComplete,
    onTrayExitComplete,
  };
}
