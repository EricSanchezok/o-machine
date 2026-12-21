# 0071 — Read a Bot conversation from the Bot's perspective

## Status

Accepted
Class: feature

## Context and Problem Statement

A Bot receives instructions from a person, the main conversation, another Bot or an extension. Each can lead to several operations and replies. A separate task card per source makes it difficult to follow which input led to each answer. Showing the operations inline also moves text while someone is reading.

## Decision Drivers

- Direction must remain stable when the same input arrives through another client.
- A person needs to see whether work failed and be able to inspect the order of events without reading implementation identifiers in the conversation.
- Actions on an old instruction must preserve work already performed and protect a new draft.
- Live updates, pagination and a request to return to the latest message can overlap.

## Considered Options

1. Align only this phone's input to the right and show every other source on the left.
2. Keep instructions and execution in expandable cards above each answer.
3. Put all external input on the right, mark its source briefly and give consecutive operations a shared summary.

## Decision Outcome

Choose option 3. The [Bot timeline](../../apps/roamie/mobile/src/features/chat/timeline/botConversation.ts) derives direction from the committed origin. This phone needs no tag. The Bot answers on the left. Opening an input offers the original text for copying. Reusing a plain instruction from this phone starts a new draft in an empty editor. It requires a separate send.

Keep the summary in the transcript and open [execution details](../../apps/roamie/mobile/src/features/chat/progress/ProcessSheet.tsx) in a sheet. Preserve event order, individual outcomes, interruptions and unknown tool names. Group adjacent identical calls only. Show elapsed time per call because parallel operations can overlap. A thought with no inspectable calls has no disclosure button.

Both conversations use the same [reading position](../../apps/roamie/mobile/src/features/chat/timeline/useConversationList.ts). A shallow drag may pause following without showing a button. Navigation back to the live Bot also resets its history cursor. Serialize cursor changes within one opening and discard older results after a return.

## Pros and Cons of the Options

- Device-relative alignment makes the author's own messages easy to find but interleaves delegated instructions with Bot answers.
- Cards give all steps immediate prominence but interrupt reading and can push the answer out of view.
- A source tag and one summary leave room for the conversation. The user needs a tap for details, and the available event data limits what can be explained about each call.

## Links

- [Bot thread contract](../specs/0049-roamie-bot-threads.md) and [main conversation interactions](0070-roamie-conversation-interactions.md).
- Homie's [message stream](../../apps/homie/web/src/features/bots/components/BotMessageStream.tsx) and [process view](../../apps/homie/web/src/features/bots/components/BotProcessBlockView.tsx) informed the source and grouping rules.
- [Grok for Android](https://play.google.com/store/apps/details?id=ai.x.grok), version 1.2.66 on Android 16, observed on 2026-12-21. Direct observations informed the input controls, text hierarchy, working indicator and detail sheet. The implementation uses Roamie's own components.
