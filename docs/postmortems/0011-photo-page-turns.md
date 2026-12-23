# Blank frames during photo navigation

Artifact-Version: 1

## Executive summary

Changing photos tore down the entire page before a replacement had decoded. Tests waited for the final image, so a blank interval passed unnoticed. The viewer needs independent lifetimes for the viewport, cached previews and active reads.

## Summary

The image and thumbnail strip blinked during consecutive swipes. Slow original downloads made the delay more noticeable. Even with every original cached and the network disconnected, the viewport briefly went dark.

## Timeline

The mobile viewer shipped with gesture geometry and final-state checks. A recording showed repeated black intervals on navigation. Replaying page changes on an isolated Android emulator with verified cache hits reproduced the gap without a network read.

## Root cause

The selected index was part of the React key for the whole gesture surface. Completing a swipe discarded the incoming neighbor, the strip and the controls. Recreating native views required new asynchronous reads and decodes. A decode completion could also reset the page offset during a drag.

## Guardrails

[Window tests](../../apps/roamie/mobile/tests/unit/photoPages.test.ts) exercise retained neighbors, bounded ownership, stale completions and replacement sessions. The [viewer](../../apps/roamie/mobile/src/media/PhotoViewer.tsx) scrolls across stable page coordinates and keeps cached pixels under the selected read. [Gesture tests](../../apps/roamie/mobile/tests/unit/gestures.test.ts) check the independent geometry.
