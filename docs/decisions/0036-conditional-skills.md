# Match skill prerequisites against mounted operations

## Status
Accepted
Class: architecture

## Context and Problem Statement
Guidance spanning multiple extensions can suggest operations that a Bot lacks. Instance names and deployment topology change independently of an interface.

## Decision Drivers
Keep authorization in policy. Support partial mounts and replacement of remote groups. Avoid domain-specific matching in the kernel.

## Considered Options
1. Publish every guide and let the model infer availability.
2. Couple extensions to deployment names.
3. Declare versioned interface and operation requirements on remote skills.

## Decision Outcome
Choose option 3. Each requirement must match one compatible group with all its operations mounted. Check the current caller surface for discovery and explicit reads. Conjunction can span multiple providers. Requirements confer no privileges. The extension resolves declared JSON attachments as bounded data.

## Pros and Cons of the Options
1. Simple publication risks misleading the actor.
2. A fixed name is easy to match but breaks under renaming.
3. Portable contracts add validation work and allow deployments to evolve independently.

## Links
- [Scoped Body work](../specs/0035-embodied-work.md)
