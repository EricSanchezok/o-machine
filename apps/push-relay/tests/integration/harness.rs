// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use async_trait::async_trait;
use om_ext_push::{
    crypto::{Hint, OpaqueId, Receipt, Secret},
    relay::{
        self, Address, ChallengeRequest, ConfirmRequest, Grant, Language, Outcome, Provider,
        Response, SendRequest,
    },
};
use roamie_push_relay::{Alert, Sender, Store, now_ms, router};
use serde::Serialize;
use std::{net::SocketAddr, path::Path, sync::Arc};
use tokio::{net::TcpListener, sync::Mutex, task::JoinHandle};

pub(super) type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
pub(super) const ADDRESS: &str = "phone-token-private-for-test-only";
#[derive(Default)]
pub(super) struct RecordingSender {
    pub received: Mutex<Vec<String>>,
    pub result: Mutex<Option<Outcome>>,
    pub submitting: tokio::sync::Notify,
}

#[async_trait]
impl Sender for RecordingSender {
    fn validate(&self, address: &Address) -> Result<(), Outcome> {
        if address.application == "dev.omachine.roamie" && address.provider == Provider::Fcm {
            Ok(())
        } else {
            Err(Outcome::Unavailable)
        }
    }
    async fn send(&self, address: &Address, alert: &Alert) -> Outcome {
        assert_eq!(address.token, ADDRESS);
        self.received.lock().await.push(alert.hint.clone());
        if alert.hint.starts_with("n1.") {
            self.submitting.notify_one();
        }
        self.result.lock().await.take().unwrap_or(Outcome::Accepted)
    }
}

pub(super) struct Relay {
    pub origin: String,
    pub loopback: reqwest::Client,
    pub sender: Arc<RecordingSender>,
    pub store: Store,
    task: JoinHandle<()>,
}
impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Relay {
    pub(super) async fn open(path: &Path, key: &Secret) -> TestResult<Self> {
        let store = Store::open(path, key).await?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("http://{}", listener.local_addr()?);
        // Only the private listener above participates in this test. A system
        // proxy may accept loopback requests and forward them elsewhere.
        let loopback = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let sender = Arc::new(RecordingSender::default());
        let app = router(store.clone(), sender.clone())
            .into_make_service_with_connect_info::<SocketAddr>();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Ok(Self {
            origin,
            loopback,
            sender,
            store,
            task,
        })
    }

    pub(super) async fn post(&self, path: &str, body: &impl Serialize) -> TestResult<Response> {
        let response = self
            .loopback
            .post(format!("{}{path}", self.origin))
            .json(body)
            .send()
            .await?
            .error_for_status()?;
        Ok(response.json().await?)
    }
}

pub(super) struct Phone {
    pub grant: Grant,
    pub administrator: Secret,
    pub key: Secret,
}

impl Phone {
    pub(super) fn new() -> Self {
        Self {
            grant: Grant {
                registration: OpaqueId::random(),
                sender: Secret::generate(),
            },
            administrator: Secret::generate(),
            key: Secret::generate(),
        }
    }

    pub(super) fn request(&self) -> ChallengeRequest {
        ChallengeRequest {
            registration: self.grant.registration,
            administrator: self.administrator.fingerprint(),
            sender: self.grant.sender.fingerprint(),
            address: Address {
                provider: Provider::Fcm,
                application: "dev.omachine.roamie".into(),
                token: ADDRESS.into(),
                fcm_target: None,
                web_push: None,
            },
            language: Language::ZhHans,
        }
    }

    pub(super) async fn start(&self, server: &Relay) -> TestResult<ConfirmRequest> {
        let response = server.post(relay::CHALLENGE_PATH, &self.request()).await?;
        assert_eq!(response.outcome, Outcome::Accepted);
        let wire = server
            .sender
            .received
            .lock()
            .await
            .pop()
            .ok_or("missing challenge")?;
        let Hint::Challenge {
            registration,
            challenge,
        } = Hint::parse(&wire)?
        else {
            return Err("invalid challenge".into());
        };
        assert_eq!(registration, self.grant.registration);
        Ok(ConfirmRequest {
            registration,
            administrator: self.administrator.clone(),
            challenge,
        })
    }

    pub(super) async fn enroll(&self, server: &Relay) -> TestResult {
        let confirm = self.start(server).await?;
        let response = server.post(relay::CONFIRM_PATH, &confirm).await?;
        assert_eq!(response.outcome, Outcome::Accepted);
        Ok(())
    }

    pub(super) fn notification(&self) -> TestResult<SendRequest> {
        let receipt = Receipt {
            id: OpaqueId::random(),
            expires_at_ms: now_ms() + 600_000,
        };
        Ok(SendRequest {
            grant: self.grant.clone(),
            delivery: OpaqueId::random(),
            hint: receipt.seal(self.grant.registration, &self.key)?.encoded(),
            expires_at_ms: now_ms() + 120_000,
        })
    }
}
