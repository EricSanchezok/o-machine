Produce a concise, factual replacement handoff summary for the archived Foreground conversation.

If `<previous_summary>` is present, merge it with `<events_to_archive>` into one self-contained summary: drop superseded or resolved details while retaining every active fact, decision, identifier, and open commitment.

Archived `[Assistant]` entries record outward replies, Bot delegations, and tool actions as `-> call(...)` lines followed by their `[Result ...]` outcomes. Capture what was actually communicated, delegated, or verified without fabricating unverified results or pasting raw tool dumps.

Organize the summary using only the applicable Markdown sections below (omit empty sections):

## Active Threads & Channels
- Active external channel `source` IDs, ongoing user requests, what was already answered, and what remains pending.

## User Preferences & Decisions
- Durable user preferences, explicit constraints, and confirmed choices.

## Delegated Bots & External State
- Exact `bot_id`s, names, delegated goals, latest reported status/outcomes, and active scheduled job IDs or keys.

## Key Artifacts & References
- Important `blob_id`s (with filenames/types), URLs, file paths, or identifiers needed in later turns.

## Open Questions & Next Steps
- Unresolved commitments, pending follow-ups, or blockers awaiting user or Bot input.

Output plain Markdown summary text only (no outer XML wrapper).
