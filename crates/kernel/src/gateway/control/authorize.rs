// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Centralized least-privilege `SyscallScope` gate and transparent server-side key/slot scoping
//! for out-of-process extensions (`state.*`, `slot.*`, `secret.*`).

use proto::SyscallScope;

use crate::error::{KernelError, Result};
use crate::gateway::Gateway;
use crate::gateway::auth::TokenPolicy;

/// Returns `true` for non-sensitive read-only Control Plane metadata queries accessible to every
/// authenticated extension (`TokenPolicy::extension(...)`) and Control Plane operator.
#[inline]
#[must_use]
pub(crate) fn is_public_readonly_control_op(op: &str) -> bool {
    matches!(
        op,
        "status"
            | "token.whoami"
            | "model.list"
            | "capability.list"
            | "control.list"
            | "signal.list"
            | "hook.list"
            | "usage.summary"
            | "identity.get"
            | "skill.list"
            | "skill.get"
            | "ext.list"
            | "ext.get"
            | "ext.graph"
    )
}

/// Enforces [`proto::ExtensionPermissions`] on Control Plane RPCs (`extension: None` = full operator access).
pub(super) fn authorize_control_op(gw: &Gateway, policy: &TokenPolicy, op: &str) -> Result<()> {
    let Some(perms) = &policy.extension else {
        return Ok(());
    };
    let ext_id = &perms.extension_id;

    if is_public_readonly_control_op(op) || op == "ext.config.self" {
        return Ok(());
    }

    if let Some((primary, fallback)) = required_syscall_for_op(op) {
        let allowed = perms.allows_syscall(primary)
            || fallback.is_some_and(|scope| perms.allows_syscall(scope));
        return require_syscall(allowed, ext_id, primary, op);
    }

    if op == "signal.emit" {
        return if perms.signal_emit.is_empty() {
            Err(KernelError::Unauthorized(format!(
                "extension '{ext_id}' lacks 'signal_emit' permission for 'signal.emit'"
            )))
        } else {
            Ok(())
        };
    }

    if perms.allows_control_call(op) {
        return Ok(());
    }
    if let Some((namespace, action)) = op.split_once('.')
        && let Some(interface) = gw.control_service_interface(namespace)
        && perms.allows_control_call_interface(&interface, action)
    {
        return Ok(());
    }
    Err(KernelError::Unauthorized(format!(
        "extension '{ext_id}' is not authorized to invoke control operation '{op}'"
    )))
}

fn required_syscall_for_op(op: &str) -> Option<(SyscallScope, Option<SyscallScope>)> {
    let pair = match op {
        "state.get" | "state.set" | "state.cas" | "state.delete" | "state.scan" | "blob.head"
        | "blob.presign" => (SyscallScope::Storage, None),
        "timeline.submit" | "timeline.cancel" => (SyscallScope::TimelineSubmit, None),
        // `timeline.compact`: `TimelineSubmit` for Foreground OR `BotControl` for own `bot:<id>`.
        "timeline.compact" => (SyscallScope::TimelineSubmit, Some(SyscallScope::BotControl)),
        "timeline.channels" => (SyscallScope::TimelineRead, None),
        // Timeline read ops: `TimelineRead` (all) OR `BotControl` (enforced strictly for own `bot:<id>`).
        "timeline.context" | "timeline.surface" | "event.list" | "event.get" | "event.search" => {
            (SyscallScope::TimelineRead, Some(SyscallScope::BotControl))
        }
        "event.append" => (SyscallScope::TimelineAppend, None),
        "bot.roster" | "bot.get" | "bot.query" => {
            (SyscallScope::BotControl, Some(SyscallScope::TimelineRead))
        }
        "bot.talk" => (
            SyscallScope::BotControl,
            Some(SyscallScope::CapabilityInvoke),
        ),
        "bot.spawn" | "bot.patch" | "bot.stop" | "bot.close" => (SyscallScope::BotControl, None),
        "capability.bot_list" | "capability.bot_invoke" => (SyscallScope::CapabilityInvoke, None),
        "slot.list" | "slot.put" | "slot.delete" => (SyscallScope::Prompt, None),
        "inference.generate" => (SyscallScope::Inference, None),
        "secret.get" | "secret.set" | "secret.cas" | "secret.delete" | "secret.list_keys" => {
            (SyscallScope::Secrets, None)
        }
        "identity.sign" => (SyscallScope::IdentitySign, None),
        "skill.put" | "skill.delete" => (SyscallScope::Skills, None),
        _ => return None,
    };
    Some(pair)
}

/// Validates and transparently namespaces a `StateStore` or `StaticSlot` identifier.
///
/// - Rejects any leading or trailing whitespace outright (prevents trim-mismatch prefix escapes).
/// - For extension tokens, enforces non-empty relative identifiers (unless `allow_empty` for prefix
///   scans) and automatically prepends `"ext:<extension_id>:"` so an extension can never address
///   keys outside its own sandbox.
/// - For full operator tokens, preserves the raw identifier unchanged (with `reject_ext_prefix_for_operator`
///   blocking accidental operator writes into `"ext:*"` slots that `ext.remove` would wipe).
pub(super) fn resolve_scoped_key(
    policy: &TokenPolicy,
    raw: &str,
    field: &str,
    allow_empty: bool,
    reject_ext_prefix_for_operator: bool,
) -> Result<String> {
    if raw.trim() != raw {
        return Err(KernelError::InvalidArgument(format!(
            "'{field}' must not contain leading or trailing whitespace"
        )));
    }
    if !allow_empty && raw.is_empty() {
        return Err(KernelError::InvalidArgument(format!(
            "missing non-empty string '{field}'"
        )));
    }
    if let Some(perms) = &policy.extension {
        let prefix = perms.extension_id.state_prefix();
        Ok(format!("{prefix}{raw}"))
    } else {
        if reject_ext_prefix_for_operator && raw.starts_with("ext:") {
            return Err(KernelError::InvalidArgument(format!(
                "operator '{field}' '{raw}' may not write into extension-owned 'ext:*' namespace"
            )));
        }
        Ok(raw.to_owned())
    }
}

/// Strips the extension's `"ext:<id>:"` prefix when returning keys/slots back to an extension token.
#[inline]
pub(super) fn expose_scoped_key<'a>(policy: &TokenPolicy, stored: &'a str) -> &'a str {
    if let Some(perms) = &policy.extension {
        let prefix = perms.extension_id.state_prefix();
        stored.strip_prefix(&prefix).unwrap_or(stored)
    } else {
        stored
    }
}

fn require_syscall(
    allowed: bool,
    ext_id: &proto::ExtensionId,
    scope: SyscallScope,
    op: &str,
) -> Result<()> {
    if allowed {
        Ok(())
    } else {
        Err(KernelError::Unauthorized(format!(
            "extension '{ext_id}' lacks '{}' syscall permission for '{op}'",
            scope.as_str()
        )))
    }
}
