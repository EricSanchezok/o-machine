import { useEffect, useRef } from 'react';
import type { BoopFaceBridgeHandle } from '@/avatar/boopface/useBoopFaceBridge';
import type { AvatarVisualIntent } from '@/avatar/types';

const IDLE_POWER_SAVE_MS = 15_000;
const DOCK_TUCKED_POWER_SAVE_MS = 2_000;

/** Strictly BoopFace's true continuous/looping modes (finite one-shots settle on their own). */
type ContinuousAvatarMode = 'idle' | 'waiting' | 'typing' | 'sleep' | 'voice';

export interface UseBoopFaceStateMachineOptions {
  bridge: BoopFaceBridgeHandle;
  intent: AvatarVisualIntent;
  fileDropHover: boolean;
  pressActive: boolean;
  lifting: boolean;
  tapNonce: number;
  dizzyNonce: number;
}

/**
 * Translates Homie's semantic `AvatarVisualIntent` (phases, moods, monotonic cues, voice levels,
 * click affirm, shake dizzy, and calm zero-CPU idle power-save) into clean BoopFace animations
 * without interrupting local gestures or snapping smooth voice transitions.
 */
export function useBoopFaceStateMachine({
  bridge,
  intent,
  fileDropHover,
  pressActive,
  lifting,
  tapNonce,
  dizzyNonce,
}: UseBoopFaceStateMachineOptions): void {
  const {
    avatarRef,
    boopFaceStateRef,
    isLocalInteractionActive,
    wakeMotion,
    setIdlePowerSavePolicy,
  } = bridge;

  const activeModeRef = useRef<ContinuousAvatarMode>('idle');
  const prevPhaseRef = useRef(intent.phase);
  const prevMoodRef = useRef(intent.mood);
  const prevFileDropRef = useRef(fileDropHover);
  const lastCueIdRef = useRef<number>(intent.cue?.id ?? 0);
  const lastTapNonceRef = useRef<number>(tapNonce);
  const lastDizzyNonceRef = useRef<number>(dizzyNonce);

  const dockTucked = !lifting && intent.dock.side !== 'none' && !intent.dock.peeking;

  // Arm zero-CPU static idle rest whenever Homie is calmly idle (or edge-tucked) with no active
  // semantic animation or user interaction; disarms immediately on any phase/mood/gesture shift.
  useEffect(() => {
    const idleEligible =
      !intent.dnd &&
      !fileDropHover &&
      !pressActive &&
      !lifting &&
      intent.phase === 'idle' &&
      (intent.mood === 'neutral' || dockTucked);
    const delayMs = dockTucked ? DOCK_TUCKED_POWER_SAVE_MS : IDLE_POWER_SAVE_MS;
    setIdlePowerSavePolicy(idleEligible, delayMs);
  }, [
    dockTucked,
    fileDropHover,
    intent.dnd,
    intent.mood,
    intent.phase,
    lifting,
    pressActive,
    setIdlePowerSavePolicy,
  ]);

  // Drive continuous modes (`sleep`, `waiting`, `typing`, `voice`) and finite phase entrances
  // (`observe`, `wary`, `inspect`, `bounce`).
  useEffect(() => {
    const el = avatarRef.current;
    if (!el) return;

    const prevMode = activeModeRef.current;
    const prevPhase = prevPhaseRef.current;
    const prevMood = prevMoodRef.current;
    const prevDrop = prevFileDropRef.current;

    prevPhaseRef.current = intent.phase;
    prevMoodRef.current = intent.mood;
    prevFileDropRef.current = fileDropHover;

    const transitionMode = (nextMode: ContinuousAvatarMode, keepSleepForWake = false) => {
      // Preserve BoopFace's native `bloom -> split -> speaking/listening` morph: only stop waiting
      // explicitly when NOT transitioning directly into a voice mode.
      if (prevMode === 'waiting' && nextMode !== 'waiting' && nextMode !== 'voice') {
        el.stopWaiting();
      }
      if (prevMode === 'typing' && nextMode !== 'typing') {
        void el.input(false);
      }
      if (prevMode === 'sleep' && nextMode !== 'sleep' && !keepSleepForWake) {
        // Cancel any in-flight `sleep()` coroutine or `_sleeping` flag before entering an active
        // phase (`thinking`, `speaking`, `fileDropHover`, etc.) so `noteActivity()` won't race.
        el.reset();
      }
      activeModeRef.current = nextMode;
    };

    const isSleepy = intent.phase === 'sleepy' || intent.dnd;
    if (isSleepy) {
      if (prevMode !== 'sleep') {
        wakeMotion();
        transitionMode('sleep');
        void el.sleep();
      }
      return;
    }

    if (fileDropHover) {
      wakeMotion();
      transitionMode('idle');
      if (!prevDrop) {
        void el.play('observe');
      }
      return;
    }

    switch (intent.phase) {
      case 'awaiting_approval':
        wakeMotion();
        transitionMode('idle');
        if (prevPhase !== 'awaiting_approval') {
          void el.play('wary');
        }
        return;
      case 'speaking':
        wakeMotion();
        transitionMode('voice');
        if (prevPhase !== 'speaking') {
          void el.startSpeaking();
        }
        return;
      case 'listening':
        wakeMotion();
        transitionMode('voice');
        if (prevPhase !== 'listening') {
          void el.startListening();
        }
        return;
      case 'inspecting':
        wakeMotion();
        transitionMode('idle');
        if (prevPhase !== 'inspecting') {
          void el.play('inspect');
        }
        return;
      case 'thinking':
        wakeMotion();
        transitionMode('waiting');
        if (prevPhase !== 'thinking') {
          void el.startWaiting({ variant: 'bloom' });
        }
        return;
      case 'typing':
        wakeMotion();
        transitionMode('typing');
        if (prevPhase !== 'typing') {
          void el.input(true);
        }
        return;
      case 'proactive':
        wakeMotion();
        transitionMode('idle');
        if (prevPhase !== 'proactive') {
          void el.play('bounce');
        }
        return;
      case 'idle': {
        const leavingSleep = prevMode === 'sleep';
        const leavingVoice = prevMode === 'voice';
        transitionMode('idle', true);

        if (leavingSleep) {
          wakeMotion();
          // `boopface-core.js` takes ~2.25s in `sleepy` before entering `sleep`. Calling `wake()`
          // during that window is a silent no-op that leaves Homie permanently stuck half-asleep;
          // `reset()` immediately aborts the in-flight `sleep()` coroutine and opens the eyes.
          if (boopFaceStateRef.current === 'sleep') {
            void el.wake();
          } else {
            el.reset();
          }
          return;
        }

        if (isLocalInteractionActive()) return;

        if (intent.mood === 'happy' && prevMood !== 'happy') {
          wakeMotion();
          void el.play('love');
        } else if (intent.mood === 'concerned' && prevMood !== 'concerned') {
          wakeMotion();
          void el.play('failure');
        } else if (leavingVoice) {
          wakeMotion();
          // Leaving continuous `speaking`/`listening` smoothly eases eyes back via `_voiceExit`.
          el.reset();
        }
        return;
      }
    }
  }, [
    avatarRef,
    boopFaceStateRef,
    fileDropHover,
    intent.dnd,
    intent.mood,
    intent.phase,
    isLocalInteractionActive,
    wakeMotion,
  ]);

  // Stream live voice amplitude into BoopFace without restarting `startSpeaking`/`startListening`.
  useEffect(() => {
    const el = avatarRef.current;
    if (!el) return;
    if ((intent.phase === 'speaking' || intent.phase === 'listening') && intent.audioLevel > 0.01) {
      el.setVoiceLevel(intent.audioLevel);
    }
  }, [avatarRef, intent.audioLevel, intent.phase]);

  // Monotonic one-shot AvatarCue dispatcher.
  useEffect(() => {
    const cue = intent.cue;
    if (!cue || cue.id <= lastCueIdRef.current) return;
    lastCueIdRef.current = cue.id;

    const el = avatarRef.current;
    if (!el || isLocalInteractionActive()) return;
    wakeMotion();

    switch (cue.kind) {
      case 'celebrate':
        void el.play('success');
        break;
      case 'noted':
        void el.play('affirm');
        break;
      case 'nudge':
        void el.play('surprise');
        break;
      case 'reconnected':
        void el.play('wink');
        break;
      case 'wake':
        if (boopFaceStateRef.current === 'sleep') {
          void el.wake();
        } else {
          el.reset();
        }
        break;
      case 'cancelled':
        void el.play('affirm');
        break;
      case 'error':
        void el.play('failure');
        break;
    }
  }, [avatarRef, boopFaceStateRef, intent.cue, isLocalInteractionActive, wakeMotion]);

  // Crisp, non-intrusive ~0.8s nod on single click (replaces 4.4s `bounce` gaze lock).
  useEffect(() => {
    if (tapNonce === lastTapNonceRef.current) return;
    lastTapNonceRef.current = tapNonce;
    if (intent.phase !== 'idle' || intent.dnd || isLocalInteractionActive()) return;
    const el = avatarRef.current;
    if (el) {
      wakeMotion();
      void el.play('affirm');
    }
  }, [avatarRef, intent.dnd, intent.phase, isLocalInteractionActive, tapNonce, wakeMotion]);

  // Fast-shake dizzy Easter egg triggered by rapid drag oscillations in `PetSurface`.
  useEffect(() => {
    if (dizzyNonce === lastDizzyNonceRef.current) return;
    lastDizzyNonceRef.current = dizzyNonce;
    const el = avatarRef.current;
    if (el) {
      wakeMotion();
      void el.play('dizzy');
    }
  }, [avatarRef, dizzyNonce, wakeMotion]);
}
