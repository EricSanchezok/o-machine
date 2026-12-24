# 0051 — Foreground Contact actions and explicit conversation reads

## Status

Accepted
Class: feature

## Context and Problem Statement

The Contact extension has a Bot-only reply surface and an authorized local CLI profile for external coding agents. Owners need to initiate Contact actions from Foreground while preserving the dedicated Contact Bot boundary for unsolicited peer content and keeping CLI profile credentials away from Foreground.

## Decision Drivers

- Keep one signed O-Machine identity and avoid giving Foreground or CLI agents a second `MachineId`.
- Keep the Foreground Contact interface unavailable unless the Contact extension is installed and running.
- Keep external peer messages out of Foreground unless the owner explicitly asks to inspect one accepted conversation.
- Make Contact actions narrow, typed, auditable, and scoped to verified contacts.
- Reuse the local `om contact` profile for external coding agents without giving them a general Control Plane credential.
- Keep the first Agent integration aligned with the existing embedded Skill distribution and `om contact` CLI.

## Considered Options

1. Keep all owner and Agent Contact work in the CLI and retain Bot-only model capabilities.
2. Expose Contact Control Plane actions or a general CLI runner to Foreground.
3. Add a separate Foreground-only Contact capability group, use the machine owner as its caller, and return bounded conversation text only on an explicit read request; extend the existing `omachine-ops` Skill for external CLI agents.

## Decision Outcome

Chosen option: **Option 3 — Separate owner actions from Bot replies and preserve explicit conversation reads**.

The Contact extension registers Bot-only reply and Memory capabilities separately from a Foreground-only owner group. The Foreground group resolves accepted contacts, creates or accepts signed invitations, sends explicit text messages, checks bounded delivery status, and reads at most five recent messages from one accepted contact when the owner asks. It does not receive automatic message injection, attachments, or Bot-private history. Read messages are marked as untrusted data.

The internal `foreground` profile ID identifies Foreground-created invitations and accepted relationships without a CLI credential. Foreground may use a contact's existing local profile binding for owner-requested actions. CLI profile initialization and revocation reserve `foreground` and continue to authorize external clients independently.

The external Agent workflow remains a local CLI workflow. The `omachine-ops` Skill documents Contact profile setup and invocation through `om contact`; the O-Machine stores only the profile credential digest and the Skill contains no credential.

## Pros and Cons of the Options

### Option 1: Keep Contact CLI-only for owners and external agents

- Good, because it preserves the current Foreground model surface with no new message access.
- Bad, because owners cannot make a Contact request directly in O-Machine chat.
- Bad, because CLI agent usage remains less discoverable without a Contact-specific guide.

### Option 2: Expose Control Plane actions or a general CLI runner to Foreground

- Good, because it could reuse management RPCs or existing commands with little surface-specific code.
- Bad, because a general runner or Control interface gives the model authority beyond Contact actions.
- Bad, because full conversation records and credentials risk entering the model context.

### Option 3: Separate Foreground-only Contact capabilities with explicit reads

- Good, because each action has a narrow schema and is available only while Contact is running.
- Good, because an explicit read can support owner-requested chat while unsolicited peer content remains outside Foreground by default.
- Good, because external agents keep a revocable Contact profile and the existing O-Machine identity.
- Bad, because capability schemas and read-output framing add maintenance work to the Contact extension.
- Bad, because messages sent by Foreground through an existing profile binding share that binding's remote profile attribution.

## Links

- [Contact Extension specification](../specs/0041-contact-extension.md)
- [0048 — Contact Federation and Isolated Bot Delivery](0048-contact-federation-and-isolated-bot-delivery.md)
- [0050 — Share Contact invitations as links and keep conversation access explicit](0050-contact-links-nicknames-and-cli-conversations.md)
- [0041 — External AI Coding-Agent Skills Distribution](0041-external-agent-skills-and-cli-self-update.md)
