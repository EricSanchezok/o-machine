// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::{RuntimeError, RuntimeResult, ServiceView, Target};
use crate::RoamieError;
use om_ext_scheduler::contract::{
    CONTROL_JOB_GET, CONTROL_JOB_LIST, CONTROL_JOB_UPDATE, JobGetRequest, JobGetResponse,
    JobListRequest, JobListResponse, JobStatus, JobStatusFilter, JobUpdateRequest,
    JobUpdateResponse,
};
use serde::Serialize;

const INTERFACE: &str = "scheduler@1.0";

#[derive(Serialize)]
pub struct Page {
    jobs: Vec<Job>,
    next_cursor: Option<String>,
}
#[derive(Serialize)]
struct Job {
    id: String,
    title: String,
    status: JobStatus,
    managed: bool,
    updated_at_ms: i64,
    last_fired_at_ms: Option<i64>,
    next_fire_at_ms: Option<i64>,
}

pub(super) async fn list(target: Target<'_>, cursor: Option<String>) -> RuntimeResult<ServiceView> {
    let request = JobListRequest {
        cursor,
        limit: Some(40),
        include_managed: true,
        status: JobStatusFilter::ActiveOrPaused,
        ..Default::default()
    };
    let response: JobListResponse = target.call(INTERFACE, CONTROL_JOB_LIST, request).await?;
    let jobs = response
        .jobs
        .into_iter()
        .map(|job| Job {
            id: job.id,
            title: job.title,
            status: job.status,
            updated_at_ms: job.updated_at_ms,
            managed: job.managed_by.is_some(),
            last_fired_at_ms: job.last_fired_at_ms,
            next_fire_at_ms: job.next_fire_at_ms,
        })
        .collect();
    Ok(ServiceView::Jobs(Page {
        jobs,
        next_cursor: response.next_cursor,
    }))
}

pub(super) async fn set_paused(
    target: Target<'_>,
    job_id: String,
    updated_at_ms: i64,
    paused: bool,
) -> RuntimeResult<ServiceView> {
    let check = JobGetRequest {
        job_id: Some(job_id.clone()),
        ..Default::default()
    };
    let before: JobGetResponse = target.call(INTERFACE, CONTROL_JOB_GET, check).await?;
    let (expected, requested) = if paused {
        (JobStatus::Active, JobStatus::Paused)
    } else {
        (JobStatus::Paused, JobStatus::Active)
    };
    if before.job.id != job_id
        || before.job.status != expected
        || before.job.updated_at_ms != updated_at_ms
    {
        return Err(RoamieError::StaleOperation.into());
    }
    if before.job.managed_by.is_some() {
        return Err(RuntimeError::PermissionDenied);
    }
    let patch = JobUpdateRequest {
        job_id: Some(job_id.clone()),
        paused: Some(paused),
        ..Default::default()
    };
    let after: JobUpdateResponse = target.call(INTERFACE, CONTROL_JOB_UPDATE, patch).await?;
    if after.job.id != job_id || after.job.status != requested {
        return Err(RuntimeError::Protocol);
    }
    Ok(ServiceView::Saved(()))
}
