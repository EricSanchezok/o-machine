Produce a concise, factual replacement handoff summary for the archived Bot execution log.

If `<previous_summary>` is present, merge it with `<events_to_archive>` into one self-contained summary: drop superseded intermediate chatter while retaining every verified milestone, concrete identifier, and resolved error. Note that the latest user task instruction is preserved separately in `<task_anchor>`, so summarize scope briefly without duplicating it verbatim.

Archived `[Assistant]` entries record tool invocations as `-> call(...)` lines paired with `[Result ...]` outcomes. Ground every claim strictly in observed results without fabricating unverified state or pasting long raw logs.

Organize the summary using only the applicable Markdown sections below (omit empty sections):

## Goal & Scope
- Concise task objective and active constraints.

## Completed Progress
- Verified milestones, files created or modified, commands run, and key outcomes.

## Key State & Identifiers
- Exact file paths, line numbers, process IDs, tab IDs, URLs, `blob_id`s (with filenames/types), config values, and discovered facts needed to resume cleanly.

## Issues Encountered & Resolutions
- Errors hit, confirmed root causes, and failed approaches not to repeat.

## Remaining Work & Next Step
- Exact remaining items and the immediate next action to take upon resume.

Output plain Markdown summary text only (no outer XML wrapper).
