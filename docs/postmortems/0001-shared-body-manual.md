# Repeated Body manuals disconnected the extension

Artifact-Version: 1

## Executive summary

Running the same Body on two local worlds caused the supervised extension to exit repeatedly. Each connection supplied the same operating manual. The kernel requires unique skill names in a snapshot. The original integration test had only one publisher.

## Summary

The failure occurred in an isolated acceptance run. No remote installations changed. Two local sessions became unavailable until the extension was replaced.

## Timeline

On 2026-12-13 the first Body connected. Registering the second produced repeated clean exits followed by exhausted supervisor retries. With name consolidation enabled, both clients connected, joined different servers and received simultaneous decisions.

## Root cause

The registry concatenated per-connection manuals into an extension-wide list. The kernel rejected the duplicate name. A reconnect rebuilt the same invalid list from the stored Body entries.

## Guardrails

The registry now publishes one copy of an identical manual and withholds conflicting definitions. The [two-connection integration test](../../extensions/embodied/tests/integration/scenarios/agent_surface.rs) checks that the remaining Body keeps its manual when its peer leaves.
