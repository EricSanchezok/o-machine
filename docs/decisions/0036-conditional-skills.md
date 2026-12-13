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
Choose option 3. Cloud (`SkillPutRequest`) and remote (`RemoteSkillSpec`) skills may declare `requires: Vec<InterfaceRequirement>` referencing portable `InterfaceContract` versions and unqualified operation names. Each requirement must match one compatible mounted `CapabilityGroup` (`interface: Option<InterfaceContract>`) with all listed operations available on the caller's surface (unrestricted Bot capability pool on Foreground's `# Delegatable Bot Skills`, policy-filtered surface on Bots for discovery and `read_skill`). Conjunction can span multiple providers. Requirements confer no privileges and are committed into `tree_sha256`. Separately in `extensions/embodied`, Bodies may declare `tool_blob_inputs` on `BodyHandshake` so verified host blobs travel out-of-band in `BodyInvokeToolCommand.blobs` without mutating schema-validated `args`.

## Pros and Cons of the Options
1. Simple publication risks misleading the actor.
2. A fixed name is easy to match but breaks under renaming.
3. Portable contracts add validation work and allow deployments to evolve independently.

## Links
- [Scoped Body work](../specs/0035-embodied-work.md)
