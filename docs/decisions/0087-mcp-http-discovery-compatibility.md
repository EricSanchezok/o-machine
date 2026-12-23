# Bound legacy MCP negotiation to the HTTP discovery request

## Status

Accepted
Class: bug-fix

## Context and Problem Statement

Some gateways serve the 2025 handshake successfully but return a generic HTTP 500 for an unknown method. The SDK handles standard protocol negotiation. An HTTP failure without a usable JSON-RPC response can end its worker before it sends `initialize`. Repeating the same discovery request on every connection attempt eventually opens the circuit.

## Decision Drivers

Keep modern servers working. Preserve authentication challenges, explicit version errors, rate limits and the supervisor's time budget. Never replay a tool operation to detect a server's protocol.

## Considered Options

1. Require the operator to select a protocol for each endpoint.
2. Try `initialize` after any failed connection.
3. Allow a single legacy handshake for a narrow class of discovery failures.

## Decision Outcome

Choose option 3. Start in the SDK's automatic mode. Only an HTTP 500 or 501 without a retained `Retry-After` on the initial `server/discover` send qualifies. Match the SDK's phase field and typed HTTP status. Unrecognized errors keep their original meaning.

Start a fresh transport with the same client, headers, limits, cancellation source and absolute deadline. Let the SDK negotiate the server's legacy version. Preserve both errors if initialization also fails. The supervisor counts that pair as one failed connection. A new connection probes again so a server upgrade takes effect without clearing local state.

Within that deadline, rmcp 3.12.1 gives automatic discovery ten seconds. When this interval elapses the SDK attempts initialization on the existing transport. A late discovery failure can close that transport. The extension cannot infer a rejected discovery from a closed connection and does not start another handshake on that evidence.

The custom HTTP client preserves the SDK's redirect policy throughout the session. A change of scheme, host or effective port would forward caller-supplied credentials or session data to a different origin. A redirect that changes POST to GET would lose the protocol message.

## Pros and Cons of the Options

- A configuration switch avoids a failed probe but requires operators to know each server's protocol and maintain it across upgrades.
- Retrying every failure can mask a busy server or repeat an initialization the SDK already attempted.
- A bounded attempt handles misclassified method errors without provider-specific logic. An actual HTTP 500 on discovery may cost one extra handshake. A changed SDK phase label will disable this compatibility path until the integration test and adapter are reviewed.

## Links

- The pinned rmcp implementation of [automatic discovery](https://github.com/modelcontextprotocol/rust-sdk/blob/f68d901718a0df0d05ac8d205bc883d93f09aa3e/crates/rmcp/src/service/client.rs#L909-L953) and [Streamable HTTP redirects](https://github.com/modelcontextprotocol/rust-sdk/blob/f68d901718a0df0d05ac8d205bc883d93f09aa3e/crates/rmcp/src/transport/common/reqwest/streamable_http_client.rs#L583-L625).

- [MCP versioning](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning), [Streamable HTTP backward compatibility](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http#backward-compatibility) and [2025 initialization](https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle).
- [MCP adapter](0007-mcp-adapter-and-control-namespaces.md), [handshake policy](../../extensions/mcp/src/supervisor/handshake.rs) and [HTTP negotiation tests](../../extensions/mcp/tests/integration/lifecycle_oauth/http_negotiation.rs).
