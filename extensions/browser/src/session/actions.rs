// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One ordered execution path for Bot actions and operator input.

mod validation;

use std::time::Duration;

use proto::Actor;
use sdk::CancelToken;

use self::validation::{Caller, validate_steps};
use super::{OwnedTab, SessionManager, unix_now_secs};
use crate::backend::{ActionEffect, BackendTab};
use crate::blob_bridge::{BlobBridge, prepare_upload_source};
use crate::contract::{
    ActRequest, ActResponse, ActStep, ActStepOutcome, BrowserError, BrowserTabInputRequest, Result,
    SnapAfter, SnapshotRequest, TabStatus,
};

impl SessionManager {
    /// Run one Bot request. Keep the instance locked through the optional observation.
    pub async fn act(
        &self,
        actor: &Actor,
        req: ActRequest,
        blobs: Option<&dyn BlobBridge>,
        cancel: &CancelToken,
    ) -> Result<ActResponse> {
        let owner = actor.label();
        let tab_id = self.resolve_owned_tab_id(&owner, req.tab.as_deref())?;
        let locked = self.lock_tab(&tab_id, Some(&owner), cancel).await?;
        locked.tab.require_active()?;
        validate_steps(
            &req.steps,
            &locked.tab,
            Caller::Bot {
                can_upload: blobs.is_some(),
            },
        )?;

        let mut response = self
            .run_steps(&locked.tab, &req.steps, blobs, cancel)
            .await?;
        if req.snap_after != SnapAfter::None && self.is_tab_tracked(&tab_id) {
            let snapshot = SnapshotRequest {
                diff: req.snap_after == SnapAfter::Diff,
                ..Default::default()
            };
            match self.snapshot_locked(&locked.tab, &snapshot, None, cancel).await {
                Ok((state, _)) => response.snapshot = Some(state),
                Err(_) => response.warnings.push(
                    "The steps completed. Take a new snapshot to see the result. Do not repeat the steps.".to_owned(),
                ),
            }
        }
        let destination_changed = self
            .read_table()
            .tabs
            .get(&tab_id)
            .is_none_or(|current| current.url != locked.tab.url);
        if destination_changed || !response.opened_tab_ids.is_empty() {
            response.tabs = self.caller_tab_summaries(&owner);
        }
        Ok(response)
    }

    /// Temporarily release a backend handoff for the operator. The local pause and instance
    /// lock stay in effect even if a request fails or cancellation interrupts the sequence.
    pub async fn operator_input(
        &self,
        req: BrowserTabInputRequest,
        cancel: &CancelToken,
    ) -> Result<Vec<ActStepOutcome>> {
        if req.steps.is_empty() {
            return Err(BrowserError::InvalidArgument(format!(
                "{}.tab.input requires at least one step.",
                self.control_namespace_label()
            )));
        }
        let locked = self.lock_tab(&req.tab_id, None, cancel).await?;
        validate_steps(&req.steps, &locked.tab, Caller::Operator)?;
        let TabStatus::PausedHandoff { reason } = &locked.tab.status else {
            return self
                .run_steps(&locked.tab, &req.steps, None, cancel)
                .await
                .map(|res| res.results);
        };
        self.backend.handoff_resume(&req.tab_id, cancel).await?;
        let result = self.run_steps(&locked.tab, &req.steps, None, cancel).await;
        if self.is_tab_tracked(&req.tab_id) {
            let restored = self
                .backend
                .handoff_pause(&req.tab_id, reason, &CancelToken::new())
                .await;
            if !restored.is_ok_and(|status| status.is_paused()) {
                return Err(BrowserError::Conflict {
                    code: "handoff_restore_failed".to_owned(),
                    message: "Operator input may have landed. The tab remains locally paused. Check handoff before continuing.".to_owned(),
                });
            }
        }
        result.map(|res| res.results)
    }

    async fn run_steps(
        &self,
        tab: &OwnedTab,
        steps: &[ActStep],
        blobs: Option<&dyn BlobBridge>,
        cancel: &CancelToken,
    ) -> Result<ActResponse> {
        // An empty baseline on error would turn every untracked tab into this actor's popup.
        let before = self.backend.list_tabs(&tab.instance_id, cancel).await?;
        let Some(current) = before.iter().find(|t| t.tab_id == tab.tab_id) else {
            self.forget_unavailable_tab(tab).await?;
            return Err(BrowserError::NotFound(
                "The tab closed. List open tabs to continue.".to_owned(),
            ));
        };
        if current.url != tab.url
            && steps
                .iter()
                .any(|step| !matches!(step, ActStep::Wait { .. }))
        {
            self.update_tab_meta(&tab.tab_id, &current.url, &current.title);
            return Err(BrowserError::Conflict {
                code: "navigation_changed".to_owned(),
                message:
                    "The page changed before the first step. No steps ran. Take a new snapshot."
                        .to_owned(),
            });
        }

        let execution = self.execute_steps(tab, steps, blobs, cancel).await;
        if execution.is_err() {
            self.set_refs_current(&tab.tab_id, false);
        }
        let mut opened_tab_ids = Vec::new();
        let mut warnings = Vec::new();
        // A failed step can still have opened a tab or navigated. Refresh even on that path.
        if let Some(after) = self.tabs_after_input(&tab.instance_id, cancel).await {
            opened_tab_ids = self.reconcile_tabs(tab, &before, &after);
            if !after.iter().any(|page| page.tab_id == tab.tab_id) {
                if self.forget_unavailable_tab(tab).await.is_err() {
                    tracing::warn!("Could not confirm shutdown of a browser with no live tabs");
                }
                warnings.push(
                    "The original tab closed. Use the remaining tabs to continue.".to_owned(),
                );
            }
        } else {
            self.set_refs_current(&tab.tab_id, false);
            warnings.push("Could not refresh tabs. Inspect the page before continuing.".to_owned());
        }
        Ok(ActResponse {
            tab_id: tab.tab_id.clone(),
            results: execution?,
            opened_tab_ids,
            tabs: Vec::new(),
            warnings,
            snapshot: None,
        })
    }

    // Keep observing the same request under the instance lock if cancellation races
    // the refresh. Bound the extra time spent accounting for popups after cancellation.
    async fn tabs_after_input(
        &self,
        instance_id: &str,
        cancel: &CancelToken,
    ) -> Option<Vec<BackendTab>> {
        let cleanup = CancelToken::new();
        let refresh = self.backend.list_tabs(instance_id, &cleanup);
        tokio::pin!(refresh);
        tokio::select! {
            result = &mut refresh => result.ok(),
            () = cancel.cancelled() => {
                tokio::time::timeout(Duration::from_secs(2), refresh).await.ok()?.ok()
            }
        }
    }

    fn reconcile_tabs(
        &self,
        tab: &OwnedTab,
        before: &[BackendTab],
        after: &[BackendTab],
    ) -> Vec<String> {
        let mut opened = Vec::new();
        for page in after {
            if page.tab_id == tab.tab_id {
                self.update_tab_meta(&tab.tab_id, &page.url, &page.title);
            } else if !before.iter().any(|old| old.tab_id == page.tab_id)
                && !self.is_tab_tracked(&page.tab_id)
            {
                self.register_tab(
                    &tab.owner,
                    tab.instance_key.clone(),
                    tab.instance_id.clone(),
                    page,
                    false,
                );
                opened.push(page.tab_id.clone());
            }
        }
        opened
    }

    async fn execute_steps(
        &self,
        tab: &OwnedTab,
        steps: &[ActStep],
        blobs: Option<&dyn BlobBridge>,
        cancel: &CancelToken,
    ) -> Result<Vec<ActStepOutcome>> {
        let mut outcomes = Vec::with_capacity(steps.len());
        let mut navigated = false;
        for (index, step) in steps.iter().enumerate() {
            let op = step.operation();
            if cancel.is_cancelled() {
                return Err(BrowserError::ActionStopped {
                    index,
                    op,
                    code: BrowserError::Cancelled.code().to_owned(),
                    message:
                        "Cancelled. This step was not started. Inspect the page before continuing."
                            .to_owned(),
                });
            }
            let effect = self
                .execute_step(tab, step, navigated, blobs, cancel)
                .await
                .map_err(|error| stopped_step(index, step, error))?;
            let detail = match effect {
                ActionEffect::Completed => None,
                ActionEffect::ClickDispatched => {
                    Some("Click dispatched once. Check the page for the result.".to_owned())
                }
                ActionEffect::Navigated => {
                    navigated = true;
                    self.set_refs_current(&tab.tab_id, false);
                    Some("Page changed. Use fresh refs from the destination.".to_owned())
                }
            };
            outcomes.push(ActStepOutcome {
                index,
                op: op.to_owned(),
                ok: true,
                detail,
            });
        }
        Ok(outcomes)
    }

    async fn execute_step(
        &self,
        tab: &OwnedTab,
        step: &ActStep,
        navigated: bool,
        blobs: Option<&dyn BlobBridge>,
        cancel: &CancelToken,
    ) -> Result<ActionEffect> {
        let tab_id = &tab.tab_id;
        if matches!(step, ActStep::Wait { .. }) {
            return self.backend.action(tab_id, step, cancel).await;
        }
        if navigated {
            return Err(page_changed(step));
        }
        match step {
            ActStep::FillSecret {
                r#ref,
                selector,
                credential,
                field,
            } => {
                let frame = self.backend.active_frame_url(tab_id, cancel).await?;
                self.verify_current_page(tab, step, cancel).await?;
                let resolved = self
                    .vault
                    .resolve_fill(credential, *field, unix_now_secs())?;
                self.security.validate_secret_origin(
                    &tab.url,
                    frame.as_deref(),
                    &resolved.domains,
                )?;
                self.backend
                    .fill_secret(
                        tab_id,
                        r#ref.as_deref(),
                        selector.as_deref(),
                        &resolved.value,
                        cancel,
                    )
                    .await
            }
            ActStep::UploadBlob {
                blob_id,
                selector,
                filename,
                preserve_name,
            } => {
                let bridge = blobs.ok_or_else(|| {
                    BrowserError::Transport("Blob storage is unavailable.".to_owned())
                })?;
                let fetched = bridge
                    .fetch_blob(blob_id, self.config.limits.max_upload_bytes, cancel)
                    .await?;
                let staged = prepare_upload_source(
                    &self.layout.uploads_dir(),
                    &fetched,
                    filename.as_deref(),
                    *preserve_name,
                )?;
                // Fetching and staging may outlast a redirect. Recheck before giving the page a file.
                self.verify_current_page(tab, step, cancel).await?;
                self.backend
                    .upload(tab_id, selector, staged.source.clone(), cancel)
                    .await?;
                Ok(ActionEffect::Completed)
            }
            _ => {
                self.verify_current_page(tab, step, cancel).await?;
                self.backend.action(tab_id, step, cancel).await
            }
        }
    }

    async fn verify_current_page(
        &self,
        tab: &OwnedTab,
        step: &ActStep,
        cancel: &CancelToken,
    ) -> Result<()> {
        // Redirects can settle during a preceding wait, even after a successful dispatch.
        let same_page = if matches!(step, ActStep::Dialog { .. }) {
            // A modal can block in-page reads. Check the fresh browser tab list
            // instead, including after a click or wait in this same batch.
            let tabs = self
                .backend
                .list_tabs(&tab.instance_id, cancel)
                .await
                .map_err(|error| BrowserError::Conflict {
                    code: error.code().to_owned(),
                    message: "Could not verify the page. The dialog response was not sent. Inspect the tab before continuing."
                        .to_owned(),
                })?;
            let mut matching = tabs.iter().filter(|page| page.tab_id == tab.tab_id);
            matching
                .next()
                .is_some_and(|page| !page.url.is_empty() && page.url == tab.url)
                && matching.next().is_none()
        } else {
            self.backend.tab_url(&tab.tab_id, cancel).await? == tab.url
        };
        if !same_page {
            return Err(page_changed(step));
        }
        Ok(())
    }
}

fn stopped_step(index: usize, step: &ActStep, error: BrowserError) -> BrowserError {
    let error = match error {
        BrowserError::Conflict { code, .. }
            if code == "navigation_changed" && matches!(step, ActStep::FillSecret { .. }) =>
        {
            BrowserError::Forbidden(
                "The page changed during credential entry. Verify the destination before entering credentials again."
                    .to_owned(),
            )
        }
        other => other,
    };
    let code = error.code().to_owned();
    let message = match error {
        BrowserError::Conflict { message, .. }
        | BrowserError::Forbidden(message)
        | BrowserError::InvalidArgument(message)
        | BrowserError::NotFound(message) => message,
        BrowserError::Cancelled if matches!(step, ActStep::Wait { .. }) => {
            "The wait was cancelled. Inspect the page before continuing.".to_owned()
        }
        BrowserError::Cancelled => {
            "Cancelled. This step may have taken effect. Inspect the page before continuing."
                .to_owned()
        }
        BrowserError::Backend(_) | BrowserError::Transport(_) | BrowserError::Io(_) => {
            "Could not confirm the result. Inspect the page before continuing.".to_owned()
        }
        BrowserError::Vault(_) => {
            "The saved credential could not be read. Check it before continuing.".to_owned()
        }
        other => other.to_string(),
    };
    BrowserError::ActionStopped {
        index,
        op: step.operation(),
        code,
        message,
    }
}

fn page_changed(step: &ActStep) -> BrowserError {
    let message =
        "The page changed. This step was not sent. Take a new snapshot of the destination."
            .to_owned();
    if matches!(step, ActStep::FillSecret { .. }) {
        BrowserError::Forbidden(message)
    } else {
        BrowserError::Conflict {
            code: "navigation_changed".to_owned(),
            message,
        }
    }
}
