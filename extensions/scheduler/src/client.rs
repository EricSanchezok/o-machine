// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strongly typed `scheduler.*` Control Plane extension trait for [`sdk::OMachineClient`], sharing
//! exact [`crate::contract`] DTOs with [`crate::SchedulerManager`].

use proto::Value;
use sdk::{GatewayError, OMachineClient};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::contract::{
    CONTROL_CALENDAR, CONTROL_EXPORT, CONTROL_JOB_CANCEL, CONTROL_JOB_CANCEL_BATCH,
    CONTROL_JOB_CREATE, CONTROL_JOB_GET, CONTROL_JOB_LIST, CONTROL_JOB_PREVIEW,
    CONTROL_JOB_TRIGGER, CONTROL_JOB_UPDATE, CONTROL_RUN_GET, CONTROL_RUN_LIST, CONTROL_STATS,
    CONTROL_STATUS, CONTROL_TEST_CONFIG, CalendarRequest, CalendarResponse, JobCancelBatchRequest,
    JobCancelBatchResponse, JobCancelRequest, JobCancelResponse, JobCreateRequest,
    JobCreateResponse, JobGetRequest, JobGetResponse, JobListRequest, JobListResponse,
    JobPreviewRequest, JobPreviewResponse, JobTriggerRequest, JobTriggerResponse, JobUpdateRequest,
    JobUpdateResponse, RunGetRequest, RunGetResponse, RunListRequest, RunListResponse,
    SCHEDULER_CONTROL_NAMESPACE, SchedulerConfigTestReport, SchedulerExportRequest,
    SchedulerExportResponse, SchedulerStatsReport, SchedulerStatsRequest, SchedulerStatusReport,
};

/// Typed `scheduler.*` Control Plane operations mounted on [`OMachineClient`].
#[allow(async_fn_in_trait)]
pub trait SchedulerControlClient {
    /// Fetches live timezone, quiet-hours status, managed Heartbeat status, job counts, and SQLite health (`"scheduler.status"`).
    async fn scheduler_status(&self) -> sdk::Result<SchedulerStatusReport>;

    /// Fetches windowed aggregate run outcome metrics (`"scheduler.stats"`).
    async fn scheduler_stats(
        &self,
        req: &SchedulerStatsRequest,
    ) -> sdk::Result<SchedulerStatsReport>;

    /// Invokes the configuration and SQLite health probe directly (`"scheduler.test_config"`).
    async fn scheduler_test_config(&self) -> sdk::Result<SchedulerConfigTestReport>;

    /// Expands active jobs over a date range (`<= 90d`) into sorted occurrences (`"scheduler.calendar"`).
    async fn scheduler_calendar(&self, req: &CalendarRequest) -> sdk::Result<CalendarResponse>;

    /// Lists scheduled jobs matching filters with cursor pagination (`"scheduler.job.list"`).
    async fn scheduler_job_list(&self, req: &JobListRequest) -> sdk::Result<JobListResponse>;

    /// Inspects one scheduled job with predicted upcoming fires and recent runs (`"scheduler.job.get"`).
    async fn scheduler_job_get(&self, req: &JobGetRequest) -> sdk::Result<JobGetResponse>;

    /// Creates or idempotently upserts (by `key`) a scheduled job (`"scheduler.job.create"`).
    async fn scheduler_job_create(&self, req: &JobCreateRequest) -> sdk::Result<JobCreateResponse>;

    /// Partially updates or pauses/resumes a scheduled job (`"scheduler.job.update"`).
    async fn scheduler_job_update(&self, req: &JobUpdateRequest) -> sdk::Result<JobUpdateResponse>;

    /// Permanently cancels one scheduled job (`"scheduler.job.cancel"`).
    async fn scheduler_job_cancel(&self, req: &JobCancelRequest) -> sdk::Result<JobCancelResponse>;

    /// Atomically cancels all live non-managed jobs matching a filter (`"scheduler.job.cancel_batch"`).
    async fn scheduler_job_cancel_batch(
        &self,
        req: &JobCancelBatchRequest,
    ) -> sdk::Result<JobCancelBatchResponse>;

    /// Validates a trigger dry-run and previews upcoming local fire instants (`"scheduler.job.preview"`).
    async fn scheduler_job_preview(
        &self,
        req: &JobPreviewRequest,
    ) -> sdk::Result<JobPreviewResponse>;

    /// Immediately dispatches (or dry-run renders) a job including `system:heartbeat` (`"scheduler.job.trigger"`).
    async fn scheduler_job_trigger(
        &self,
        req: &JobTriggerRequest,
    ) -> sdk::Result<JobTriggerResponse>;

    /// Lists immutable job run audit logs newest-first (`"scheduler.run.list"`).
    async fn scheduler_run_list(&self, req: &RunListRequest) -> sdk::Result<RunListResponse>;

    /// Inspects one job execution audit record in full (`"scheduler.run.get"`).
    async fn scheduler_run_get(&self, req: &RunGetRequest) -> sdk::Result<RunGetResponse>;

    /// Exports scheduled jobs as structured JSON or Markdown (`"scheduler.export"`).
    async fn scheduler_export(
        &self,
        req: &SchedulerExportRequest,
    ) -> sdk::Result<SchedulerExportResponse>;
}

impl SchedulerControlClient for OMachineClient {
    async fn scheduler_status(&self) -> sdk::Result<SchedulerStatusReport> {
        call_empty(self, CONTROL_STATUS).await
    }

    async fn scheduler_stats(
        &self,
        req: &SchedulerStatsRequest,
    ) -> sdk::Result<SchedulerStatsReport> {
        call_typed(self, CONTROL_STATS, req).await
    }

    async fn scheduler_test_config(&self) -> sdk::Result<SchedulerConfigTestReport> {
        call_empty(self, CONTROL_TEST_CONFIG).await
    }

    async fn scheduler_calendar(&self, req: &CalendarRequest) -> sdk::Result<CalendarResponse> {
        call_typed(self, CONTROL_CALENDAR, req).await
    }

    async fn scheduler_job_list(&self, req: &JobListRequest) -> sdk::Result<JobListResponse> {
        call_typed(self, CONTROL_JOB_LIST, req).await
    }

    async fn scheduler_job_get(&self, req: &JobGetRequest) -> sdk::Result<JobGetResponse> {
        call_typed(self, CONTROL_JOB_GET, req).await
    }

    async fn scheduler_job_create(&self, req: &JobCreateRequest) -> sdk::Result<JobCreateResponse> {
        call_typed(self, CONTROL_JOB_CREATE, req).await
    }

    async fn scheduler_job_update(&self, req: &JobUpdateRequest) -> sdk::Result<JobUpdateResponse> {
        call_typed(self, CONTROL_JOB_UPDATE, req).await
    }

    async fn scheduler_job_cancel(&self, req: &JobCancelRequest) -> sdk::Result<JobCancelResponse> {
        call_typed(self, CONTROL_JOB_CANCEL, req).await
    }

    async fn scheduler_job_cancel_batch(
        &self,
        req: &JobCancelBatchRequest,
    ) -> sdk::Result<JobCancelBatchResponse> {
        call_typed(self, CONTROL_JOB_CANCEL_BATCH, req).await
    }

    async fn scheduler_job_preview(
        &self,
        req: &JobPreviewRequest,
    ) -> sdk::Result<JobPreviewResponse> {
        call_typed(self, CONTROL_JOB_PREVIEW, req).await
    }

    async fn scheduler_job_trigger(
        &self,
        req: &JobTriggerRequest,
    ) -> sdk::Result<JobTriggerResponse> {
        call_typed(self, CONTROL_JOB_TRIGGER, req).await
    }

    async fn scheduler_run_list(&self, req: &RunListRequest) -> sdk::Result<RunListResponse> {
        call_typed(self, CONTROL_RUN_LIST, req).await
    }

    async fn scheduler_run_get(&self, req: &RunGetRequest) -> sdk::Result<RunGetResponse> {
        call_typed(self, CONTROL_RUN_GET, req).await
    }

    async fn scheduler_export(
        &self,
        req: &SchedulerExportRequest,
    ) -> sdk::Result<SchedulerExportResponse> {
        call_typed(self, CONTROL_EXPORT, req).await
    }
}

async fn call_empty<Resp: DeserializeOwned>(
    client: &OMachineClient,
    action: &str,
) -> sdk::Result<Resp> {
    let op = format!("{SCHEDULER_CONTROL_NAMESPACE}.{action}");
    let payload = client.control_ok(&op, json!({})).await?;
    decode_value(&op, payload)
}

async fn call_typed<Req: Serialize, Resp: DeserializeOwned>(
    client: &OMachineClient,
    action: &str,
    req: &Req,
) -> sdk::Result<Resp> {
    let op = format!("{SCHEDULER_CONTROL_NAMESPACE}.{action}");
    let body = serde_json::to_value(req)
        .map_err(|err| GatewayError::Codec(format!("serialize '{op}' request failed: {err}")))?;
    let payload = client.control_ok(&op, body).await?;
    decode_value(&op, payload)
}

fn decode_value<T: DeserializeOwned>(op: &str, value: Value) -> sdk::Result<T> {
    serde_json::from_value(value)
        .map_err(|err| GatewayError::Codec(format!("decode '{op}' response failed: {err}")))
}
