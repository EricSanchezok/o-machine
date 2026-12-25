// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Block one real foreign callback until the caller has observed cancellation.

use super::{MediaCancellation, MediaIoFailure, MediaReader, MediaWriter, Reader};
use crate::{
    harness::{TestResult, with_gateway},
    host::{Device, assert_failure, connected, enroll},
};
use o_machine_roamie_ffi::{FailureCode, types::NetworkState};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};
use tokio::sync::oneshot;

struct PausedCallback {
    entered: Mutex<Option<oneshot::Sender<()>>>,
    resume: Mutex<mpsc::Receiver<()>>,
    calls: AtomicUsize,
    finished: Option<oneshot::Sender<usize>>,
}

struct CallbackControl {
    entered: oneshot::Receiver<()>,
    resume: mpsc::Sender<()>,
    calls: oneshot::Receiver<usize>,
}

fn pause_first_call() -> (Box<PausedCallback>, CallbackControl) {
    let (signal, entered) = oneshot::channel();
    let (resume, wait) = mpsc::channel();
    let (finished, calls) = oneshot::channel();
    let callback = PausedCallback {
        entered: Mutex::new(Some(signal)),
        resume: Mutex::new(wait),
        calls: AtomicUsize::new(0),
        finished: Some(finished),
    };
    (
        Box::new(callback),
        CallbackControl {
            entered,
            resume,
            calls,
        },
    )
}

impl PausedCallback {
    fn pause_once(&self) -> Result<(), MediaIoFailure> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let signal = self
            .entered
            .lock()
            .map_err(|_| MediaIoFailure::Unavailable)?
            .take();
        if let Some(signal) = signal {
            signal.send(()).map_err(|()| MediaIoFailure::Unavailable)?;
            self.resume
                .lock()
                .map_err(|_| MediaIoFailure::Unavailable)?
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| MediaIoFailure::Unavailable)?;
        }
        Ok(())
    }
}

impl MediaReader for PausedCallback {
    fn read(&self, _: u32) -> Result<Vec<u8>, MediaIoFailure> {
        self.pause_once()?;
        Ok(vec![1])
    }
}

impl MediaWriter for PausedCallback {
    fn write(&self, _: u64, _: u64, _: Vec<u8>) -> Result<(), MediaIoFailure> {
        self.pause_once()
    }
}

impl Drop for PausedCallback {
    fn drop(&mut self) {
        if let Some(finished) = self.finished.take() {
            let _ = finished.send(*self.calls.get_mut());
        }
    }
}

#[tokio::test]
async fn leaving_or_replacing_focus_during_a_read_stops_further_callbacks() -> TestResult {
    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let session = connected(&runtime, pairing).await?;
        let bot = session.spawn_bot("files".into(), "review".into()).await?;
        let mut thread = session.open_bot(bot.bot_id.clone()).await?;
        for reopen in [true, false] {
            let (reader, control) = pause_first_call();
            let owner = thread.clone();
            let uploading = tokio::spawn(async move {
                owner
                    .upload_attachment(
                        "text/plain".into(),
                        None,
                        4,
                        reader,
                        MediaCancellation::new(),
                    )
                    .await
            });
            control.entered.await?;
            if reopen {
                thread = session.open_bot(bot.bot_id.clone()).await?;
            } else {
                thread.leave();
            }
            let result = uploading.await?;
            control.resume.send(())?;
            assert_failure(result, FailureCode::StaleOperation);
            assert_eq!(control.calls.await?, 1);
        }
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}

#[tokio::test]
async fn a_blocked_writer_cannot_delay_cancellation_or_receive_another_range() -> TestResult {
    with_gateway(|client, id| async move {
        let device = Device::new()?;
        let (runtime, _) = device.open(NetworkState::Online).await?;
        let pairing = enroll(&runtime, &client, &id).await?;
        let session = connected(&runtime, pairing).await?;
        let bot = session.spawn_bot("export".into(), "write".into()).await?;
        let thread = session.open_bot(bot.bot_id).await?;
        let data = vec![42; 655_371];
        let blob = thread
            .upload_attachment(
                "audio/test".into(),
                None,
                data.len() as u64,
                Box::new(Reader(Mutex::new(data))),
                MediaCancellation::new(),
            )
            .await?;
        for drop_future in [false, true] {
            let (writer, control) = pause_first_call();
            let cancellation = MediaCancellation::new();
            let token = cancellation.clone();
            let owner = session.clone();
            let id = blob.blob_id.clone();
            let download = tokio::spawn(async move { owner.stream_media(id, writer, token).await });
            control.entered.await?;
            if drop_future {
                download.abort();
                assert!(download.await.is_err_and(|error| error.is_cancelled()));
            } else {
                cancellation.cancel();
                let result = tokio::time::timeout(Duration::from_secs(5), download).await??;
                assert_failure(result, FailureCode::OperationCancelled);
            }
            session.snapshot().await?;
            control.resume.send(())?;
            assert_eq!(control.calls.await?, 1);
        }
        // Refusing a chunk must surface as a storage failure and stop the transfer.
        let (writer, control) = pause_first_call();
        drop(control.resume);
        let failed = session
            .stream_media(blob.blob_id, writer, MediaCancellation::new())
            .await;
        assert_failure(failed, FailureCode::StorageUnavailable);
        assert_eq!(control.calls.await?, 1);
        runtime.shutdown().await?;
        Ok(())
    })
    .await
}
