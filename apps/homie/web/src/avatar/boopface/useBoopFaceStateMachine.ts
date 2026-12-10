import { type RefObject, useEffect, useRef } from 'react';
import type { BoopFaceBridgeHandle } from '@/avatar/boopface/useBoopFaceBridge';
import type { AvatarVisualIntent } from '@/avatar/types';

const BORED_IDLE_MS = 35_000;
const BORED_CHECK_INTERVAL_MS = 5_000;

/** Strictly BoopFace's true continuous/looping modes (finite one-shots settle on their own). */
type ContinuousAvatarMode = 'idle' | 'waiting' | 'typing' | 'sleep' | 'voice';

export interface UseBoopFaceStateMachineOptions {
  bridge: BoopFaceBridgeHandle;
  intent: AvatarVisualIntent;
  fileDropHover: boolean;
  pressActive: boolean;
  tapNonce: number;
  dizzyNonce: number;
  remoteGazeActiveRef: RefObject<boolean>;
}

/**
 * Translates Homie's semantic `AvatarVisualIntent` (phases, moods, monotonic cues, voice levels,
 * click affirm, shake dizzy, and ambient stillness glance) into clean BoopFace animations without
 * interrupting local gestures or snapping smooth voice transitions.
 */
export function useBoopFaceStateMachine({
  bridge,
  intent,
  fileDropHover,
  pressActive,
  tapNonce,
  dizzyNonce,
  remoteGazeActiveRef,
}: UseBoopFaceStateMachineOptions): void {
  const { avatarRef, boopFaceStateRef, lastUserActivityAtRef, isLocalInteractionActive } = bridge;

  const activeModeRef = useRef<ContinuousAvatarMode>('idle');
  const prevPhaseRef = useRef(intent.phase);
  const prevMoodRef = useRef(intent.mood);
  const prevFileDropRef = useRef(fileDropHover);
  const lastCueIdRef = useRef<number>(intent.cue?.id ?? 0);
  const lastTapNonceRef = useRef<number>(tapNonce);
  const lastDizzyNonceRef = useRef<number>(dizzyNonce);
  const pressActiveRef = useRef(pressActive);
  pressActiveRef.current = pressActive;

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
        transitionMode('sleep');
        void el.sleep();
      }
      return;
    }

    if (fileDropHover) {
      transitionMode('idle');
      if (!prevDrop) {
        void el.play('observe');
      }
      return;
    }

    switch (intent.phase) {
      case 'awaiting_approval':
        transitionMode('idle');
        if (prevPhase !== 'awaiting_approval') {
          void el.play('wary');
        }
        return;
      case 'speaking':
        transitionMode('voice');
        if (prevPhase !== 'speaking') {
          void el.startSpeaking();
        }
        return;
      case 'listening':
        transitionMode('voice');
        if (prevPhase !== 'listening') {
          void el.startListening();
        }
        return;
      case 'inspecting':
        transitionMode('idle');
        if (prevPhase !== 'inspecting') {
          void el.play('inspect');
        }
        return;
      case 'thinking':
        transitionMode('waiting');
        if (prevPhase !== 'thinking') {
          void el.startWaiting({ variant: 'bloom' });
        }
        return;
      case 'typing':
        transitionMode('typing');
        if (prevPhase !== 'typing') {
          void el.input(true);
        }
        return;
      case 'proactive':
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
          void el.play('love');
        } else if (intent.mood === 'concerned' && prevMood !== 'concerned') {
          void el.play('failure');
        } else if (leavingVoice) {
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
  ]);

  // Stream live voice amplitude into BoopFace without restarting `startSpeaking`/`startListening`.
  useEffect(() => {
    const el = avatarRef.current;
    if (!el) return;
    if ((intent.phase === 'speaking' || intent.phase === 'listening') && intent.audioLevel > 0.01) {
      el.setVoiceLevel(intent.audioLevel);
    }
  }, [avatarRef, intent.audioLevel, intent.phase]);

  // Quiet idle "bored" micro-glance ONLY after 35s of true stillness (zero pointer movement,
  // zero active gesture/drag, and idle neutral state).
  useEffect(() => {
    if (intent.phase !== 'idle' || intent.dnd || intent.mood !== 'neutral' || fileDropHover) {
      return;
    }
    const timer = window.setInterval(() => {
      const el = avatarRef.current;
      if (!el) return;
      if (pressActiveRef.current || isLocalInteractionActive() || remoteGazeActiveRef.current) {
        return;
      }
      const now = performance.now();
      if (now - lastUserActivityAtRef.current < BORED_IDLE_MS) return;
      lastUserActivityAtRef.current = now;
      void el.play('bored');
    }, BORED_CHECK_INTERVAL_MS);
    return () => window.clearInterval(timer);
  }, [
    avatarRef,
    fileDropHover,
    intent.dnd,
    intent.mood,
    intent.phase,
    isLocalInteractionActive,
    lastUserActivityAtRef,
    remoteGazeActiveRef,
  ]);

  // Monotonic one-shot AvatarCue dispatcher.
  useEffect(() => {
    const cue = intent.cue;
    if (!cue || cue.id <= lastCueIdRef.current) return;
    lastCueIdRef.current = cue.id;

    const el = avatarRef.current;
    if (!el || isLocalInteractionActive()) return;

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
  }, [avatarRef, boopFaceStateRef, intent.cue, isLocalInteractionActive]);

  // Crisp, non-intrusive ~0.8s nod on single click (replaces 4.4s `bounce` gaze lock).
  useEffect(() => {
    if (tapNonce === lastTapNonceRef.current) return;
    lastTapNonceRef.current = tapNonce;
    if (intent.phase !== 'idle' || intent.dnd || isLocalInteractionActive()) return;
    const el = avatarRef.current;
    if (el) void el.play('affirm');
  }, [avatarRef, intent.dnd, intent.phase, isLocalInteractionActive, tapNonce]);

  // Fast-shake dizzy Easter egg triggered by rapid drag oscillations in `PetSurface`.
  useEffect(() => {
    if (dizzyNonce === lastDizzyNonceRef.current) return;
    lastDizzyNonceRef.current = dizzyNonce;
    const el = avatarRef.current;
    if (el) void el.play('dizzy');
  }, [avatarRef, dizzyNonce]);
}
