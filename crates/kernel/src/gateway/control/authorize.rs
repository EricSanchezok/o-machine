// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Centralized least-privilege `SyscallScope` gate and transparent server-side key/slot scoping
//! for out-of-process extensions (`state.*`, `slot.*`, `secret.*`).

use proto::SyscallScope;

use crate::error::{KernelError, Result};
use crate::gateway::auth::TokenPolicy;

/// Returns `true` for non-sensitive read-only Control Plane metadata queries accessible to every
/// authenticated extension (`TokenPolicy::extension(...)`) and Control Plane operator.
#[inline]
#[must_use]
pub(crate) fn is_public_readonly_control_op(op: &str) -> bool {
    matches!(
        op,
        "status"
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
    )
}

/// Enforces [`proto::ExtensionPermissions`] on Control Plane RPCs (`extension: None` = full operator access).
pub(super) fn authorize_control_op(policy: &TokenPolicy, op: &str) -> Result<()> {
    let Some(perms) = &policy.extension else {
        return Ok(());
    };
    let ext_id = &perms.extension_id;

    if is_public_readonly_control_op(op) {
        return Ok(());
    }

    match op {
        "state.get" | "state.set" | "state.cas" | "state.delete" | "state.scan" | "blob.head" => {
            require_syscall(
                perms.allows_syscall(SyscallScope::Storage),
                ext_id,
                SyscallScope::Storage,
                op,
            )
        }
        "timeline.submit" | "timeline.cancel" => require_syscall(
            perms.allows_syscall(SyscallScope::TimelineSubmit),
            ext_id,
            SyscallScope::TimelineSubmit,
            op,
        ),
        // `event.list` is allowed with `TimelineRead` (all timelines) OR `BotControl` (enforced
        // in `timeline::handle_event_list` strictly for extension-owned `bot:<own_id>` timelines).
        "event.list" => require_syscall(
            perms.allows_syscall(SyscallScope::TimelineRead)
                || perms.allows_syscall(SyscallScope::BotControl),
            ext_id,
            SyscallScope::TimelineRead,
            op,
        ),
        "event.append" => require_syscall(
            perms.allows_syscall(SyscallScope::TimelineAppend),
            ext_id,
            SyscallScope::TimelineAppend,
            op,
        ),
        "bot.roster" | "bot.get" | "bot.query" => require_syscall(
            perms.allows_syscall(SyscallScope::BotControl)
                || perms.allows_syscall(SyscallScope::TimelineRead),
            ext_id,
            SyscallScope::BotControl,
            op,
        ),
        "bot.spawn" | "bot.patch" | "bot.talk" | "bot.stop" | "bot.close" => require_syscall(
            perms.allows_syscall(SyscallScope::BotControl),
            ext_id,
            SyscallScope::BotControl,
            op,
        ),
        "slot.list" | "slot.put" | "slot.delete" => require_syscall(
            perms.allows_syscall(SyscallScope::Prompt),
            ext_id,
            SyscallScope::Prompt,
            op,
        ),
        "inference.generate" => require_syscall(
            perms.allows_syscall(SyscallScope::Inference),
            ext_id,
            SyscallScope::Inference,
            op,
        ),
        "secret.get" | "secret.set" | "secret.cas" | "secret.delete" | "secret.list_keys" => {
            require_syscall(
                perms.allows_syscall(SyscallScope::Secrets),
                ext_id,
                SyscallScope::Secrets,
                op,
            )
        }
        "identity.sign" => require_syscall(
            perms.allows_syscall(SyscallScope::IdentitySign),
            ext_id,
            SyscallScope::IdentitySign,
            op,
        ),
        "skill.put" | "skill.delete" => require_syscall(
            perms.allows_syscall(SyscallScope::Skills),
            ext_id,
            SyscallScope::Skills,
            op,
        ),
        "signal.emit" => {
            if perms.signal_emit.is_empty() {
                Err(KernelError::Unauthorized(format!(
                    "extension '{ext_id}' lacks 'signal_emit' permission for 'signal.emit'"
                )))
            } else {
                Ok(())
            }
        }
        // Any authenticated extension may read its own host-managed declarative config (`ext.config.self`);
        // `ExtensionHost` derives the target extension strictly from `Actor::Extension { id }`.
        "ext.config.self" => Ok(()),
        other => {
            if perms.allows_control_call(other) {
                return Ok(());
            }
            Err(KernelError::Unauthorized(format!(
                "extension '{ext_id}' is not authorized to invoke control operation '{other}'"
            )))
        }
    }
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
