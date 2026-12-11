import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { homieBridge } from '@/bridge/client';
import type { PetDockSide, PetStageEnvelope, PetStageInput, PetTrayMode } from '@/bridge/generated';

const MIN_AVATAR_SIZE_PX = 72;
const MAX_AVATAR_SIZE_PX = 160;
const PET_AVATAR_WIDTH_PAD_PX = 32;
const PET_AVATAR_HEIGHT_PAD_PX = 28;
const PET_BUBBLE_TOP_PX = 304;
const PET_BUBBLE_MIN_WIDTH_PX = 348;
const PET_ACTIONS_BOTTOM_PX = 64;
const PET_ACTIONS_MIN_WIDTH_PX = 224;
const PET_COMPOSER_BOTTOM_PX = 88;
const PET_COMPOSER_MIN_WIDTH_PX = 312;

export type PetAnchorMode = 'top' | 'bottom';
export type PetHorizontalAlign = 'left' | 'center' | 'right';

/**
 * Pure single-source envelope math mirroring `o_machine_homie_core::contract::PetStageEnvelope::compute`
 * 1:1 so browser preview and native Tauri runtime agree on every logical pixel.
 */
export function computePetStageEnvelope(
  avatarSize: number,
  hasBubble: boolean,
  tray: PetTrayMode,
  dockSide: PetDockSide,
): PetStageEnvelope {
  const clamped = Math.max(
    MIN_AVATAR_SIZE_PX,
    Math.min(MAX_AVATAR_SIZE_PX, Math.round(avatarSize)),
  );
  const tightW = clamped + PET_AVATAR_WIDTH_PAD_PX;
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
  const widthPt = Math.max(tightW, trayMinW, bubbleMinW);
  const heightPt = topPt + avatarSlotPt + bottomPt;
  const halfTight = Math.floor(tightW / 2);
  const avatarCenterXPt =
    dockSide === 'left'
      ? halfTight
      : dockSide === 'right'
        ? Math.max(0, widthPt - halfTight)
        : Math.floor(widthPt / 2);

  return {
    widthPt,
    heightPt,
    topPt,
    avatarSlotPt,
    bottomPt,
    avatarCenterXPt,
  };
}

/**
 * Derives crisp inward alignment (`left` / `center` / `right`) for bubble cards, action orbs, and
 * mini-composer from Homie's horizontal center inside the active envelope.
 */
export function resolvePetHorizontalAlign(
  dockSide: PetDockSide,
  envelope: PetStageEnvelope,
): PetHorizontalAlign {
  if (dockSide === 'left') return 'left';
  if (dockSide === 'right') return 'right';
  if (envelope.avatarCenterXPt < envelope.widthPt * 0.42) return 'left';
  if (envelope.avatarCenterXPt > envelope.widthPt * 0.58) return 'right';
  return 'center';
}

export interface UsePetStageEnvelopeOptions {
  avatarSize: number;
  bubbleVisible: boolean;
  trayMode: PetTrayMode;
  dockSide: PetDockSide;
}

export interface UsePetStageEnvelopeResult {
  envelope: PetStageEnvelope;
  anchorMode: PetAnchorMode;
  align: PetHorizontalAlign;
  onBubbleExitComplete: () => void;
  onTrayExitComplete: () => void;
}

/**
 * Coordinates Box 1 (`pet`)'s dynamic tight OS window envelope with React/Motion exit animations
 * and horizontal anchor locking so Homie stays strictly 0px-jump across every bubble, action-bar,
 * composer, dock-edge, and size transition.
 */
export function usePetStageEnvelope({
  avatarSize,
  bubbleVisible,
  trayMode,
  dockSide,
}: UsePetStageEnvelopeOptions): UsePetStageEnvelopeResult {
  const [bubbleEnvelopeOpen, setBubbleEnvelopeOpen] = useState(bubbleVisible);
  const [trayEnvelopeMode, setTrayEnvelopeMode] = useState<PetTrayMode>(trayMode);
  const [anchorMode, setAnchorMode] = useState<PetAnchorMode>('top');
  const [resolvedAnchor, setResolvedAnchor] = useState<{
    widthPt: number;
    avatarCenterXPt: number;
  } | null>(null);

  const bubbleVisibleRef = useRef(bubbleVisible);
  bubbleVisibleRef.current = bubbleVisible;
  const trayModeRef = useRef(trayMode);
  trayModeRef.current = trayMode;

  const appliedRef = useRef<PetStageInput>({ hasBubble: false, tray: 'closed' });
  const prevDockRef = useRef<PetDockSide>(dockSide);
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
  // ('bottom' for top-height changes, 'top' for bottom-height changes) before each atomic resize,
  // and capturing the exact horizontal anchor returned by Rust for undocked edge-clamped frames.
  useEffect(() => {
    const desired: PetStageInput = {
      hasBubble: bubbleEnvelopeOpen,
      tray: trayEnvelopeMode,
    };
    const prev = appliedRef.current;
    const isInitial = !mountedRef.current;
    mountedRef.current = true;
    const dockChanged = prevDockRef.current !== dockSide;
    prevDockRef.current = dockSide;

    const topChanged = desired.hasBubble !== prev.hasBubble;
    const bottomChanged = desired.tray !== prev.tray;
    if (!isInitial && !topChanged && !bottomChanged && !dockChanged) return;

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
          const applied = await homieBridge.setPetStage(desired);
          setResolvedAnchor({
            widthPt: applied.widthPt,
            avatarCenterXPt: applied.avatarCenterXPt,
          });
          return;
        }

        if (needTop) {
          setAnchorMode('bottom');
        } else {
          setAnchorMode('top');
        }
        appliedRef.current = desired;
        const applied = await homieBridge.setPetStage(desired);
        setResolvedAnchor({
          widthPt: applied.widthPt,
          avatarCenterXPt: applied.avatarCenterXPt,
        });
      })
      .catch(() => {
        // Native resize failures are non-fatal; keep visual layout consistent.
      });
  }, [bubbleEnvelopeOpen, dockSide, trayEnvelopeMode]);

  const computed = computePetStageEnvelope(
    avatarSize,
    bubbleEnvelopeOpen,
    trayEnvelopeMode,
    dockSide,
  );
  // Docked left/right are synchronously exact on frame 0; for undocked frames near a monitor edge,
  // adopt Rust's clamped `avatarCenterXPt` once widths match.
  const envelope: PetStageEnvelope =
    dockSide === 'none' && resolvedAnchor && resolvedAnchor.widthPt === computed.widthPt
      ? { ...computed, avatarCenterXPt: resolvedAnchor.avatarCenterXPt }
      : computed;

  const align = resolvePetHorizontalAlign(dockSide, envelope);

  return {
    envelope,
    anchorMode,
    align,
    onBubbleExitComplete,
    onTrayExitComplete,
  };
}
