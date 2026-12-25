# Derive the attachment library from the paired conversation

## Status

Accepted
Class: architecture

## Context and Problem Statement

A person may want to find a PDF or reuse a photograph after it has left the screen. A machine's content store also holds private work with unrelated lifetimes. A content address is shared across messages and has no unique filename, conversation or visible owner.

## Decision Drivers

Preserve channel isolation, source navigation, offline access on phones, bounded desktop memory and the current retention rules. Avoid another mandatory service and avoid copying files into a second store.

## Considered Options

1. Expose a machine-wide list of blob records.
2. Add a library extension with a new mutable collection, independent retention and indexing.
3. Present occurrences of message attachments from the authenticated channel.

## Decision Outcome

Choose option 3. The key is the current pairing, event ID and original part index. Read explicit attachments of user and assistant messages only. Preserve duplicates and original names. A search is a literal substring of the filename or visible message text after lowercasing. The shared [category rules](../../crates/proto/src/attachment.rs) use the declared media type. A category is never permission to decode or open content.

Roamie stores a [derived index](../../apps/roamie/core/src/storage/attachment_repo.rs) in the same transaction as a local projection. Existing devices build it in bounded, restartable batches. The synchronization cursor limits visibility even if a live echo reached storage first. The search text is stored once per source and no content bytes enter the index. Removing a pairing cascades to the index. Evicting disposable files does not affect the list.

Homie reads bounded pages from the active channel through the existing gateway. Its desktop session owns the temporary projection and preview handles. A companion can put an existing reference in an editable draft. Reuse preserves the original metadata and requires an explicit send. It does not extend retention while browsing. A deleted or expired original may no longer be downloadable.

## Pros and Cons of the Options

- A blob inventory is cheap to imagine but lacks message attribution and risks disclosing unrelated activity.
- A separate collection supports organization, renames and independent deletion at the cost of new authorization and lifecycle rules.
- A conversation projection works with existing clients and needs no remote migration. Desktop history traversal can take several pages on a sparse channel. The mobile index consumes local metadata space and a legacy search can require one backfill.

## Links

- [Attachment contract](../specs/0060-conversation-attachments.md)
- [Mobile storage](0075-roamie-local-storage.md)
- [Private previews](0090-blob-previews.md)
- [History, migration and isolation tests](../../apps/roamie/core/tests/integration/local_storage/attachments.rs)
