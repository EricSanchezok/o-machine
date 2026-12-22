// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Requests are small capability-bearing JSON documents. Never log a body,
//! query, authorization header, address or provider response.

use crate::{Alert, Sender, Store, now_ms, storage::Decision};
use axum::{
    Json, Router,
    body::{Body as HttpBodyBuf, Bytes, HttpBody as _},
    extract::{ConnectInfo, DefaultBodyLimit, Request, State, rejection::JsonRejection},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response as HttpResponse},
    routing::{get, post},
};
use futures_util::StreamExt as _;
use om_ext_push::{
    crypto::{Hint, Secret},
    relay::{
        self, ChallengeRequest, ConfirmRequest, Grant, Outcome, Response, RevokeRequest,
        SendRequest,
    },
};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use tokio::sync::Semaphore;

const MAX_BODY_BYTES: usize = 8 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone)]
struct Service {
    store: Store,
    sender: Arc<dyn Sender>,
    available: Arc<Semaphore>,
}

pub fn router(store: Store, sender: Arc<dyn Sender>) -> Router {
    let service = Service {
        store,
        sender,
        available: Arc::new(Semaphore::new(96)),
    };
    Router::new()
        .route(relay::CHALLENGE_PATH, post(challenge))
        .route(relay::CONFIRM_PATH, post(confirm))
        .route(relay::VERIFY_PATH, post(verify))
        .route(relay::SEND_PATH, post(send))
        .route(relay::REVOKE_PATH, post(revoke))
        .route_layer(middleware::from_fn_with_state(service.clone(), admit))
        .route_layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .route(
            "/health",
            get(|| async { ([("roamie-relay", "1"), ("cache-control", "no-store")], "ok") }),
        )
        .with_state(service)
}

async fn admit(
    State(service): State<Service>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> HttpResponse {
    if request.uri().query().is_some() {
        return no_store(StatusCode::BAD_REQUEST.into_response());
    }
    if let Err(status) = check_declared_body_limit(&request) {
        return no_store(status.into_response());
    }
    let Ok(_permit) = service.available.try_acquire() else {
        return no_store(StatusCode::TOO_MANY_REQUESTS.into_response());
    };
    let response = match tokio::time::timeout(REQUEST_TIMEOUT, async {
        let (parts, body) = request.into_parts();
        let bytes = match read_bounded_body(body, MAX_BODY_BYTES).await {
            Ok(bytes) => bytes,
            Err(status) => return status.into_response(),
        };
        match service.store.admit(peer.ip(), now_ms()).await {
            Ok(true) => {}
            Ok(false) => return StatusCode::TOO_MANY_REQUESTS.into_response(),
            Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        }
        let request = Request::from_parts(parts, HttpBodyBuf::from(bytes));
        next.run(request).await
    })
    .await
    {
        Ok(response) => response,
        Err(_) => StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    no_store(response)
}

fn no_store(mut response: HttpResponse) -> HttpResponse {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

fn check_declared_body_limit(request: &Request) -> Result<(), StatusCode> {
    for value in request.headers().get_all(header::CONTENT_LENGTH) {
        let len = value
            .to_str()
            .ok()
            .and_then(|raw| raw.trim().parse::<usize>().ok())
            .ok_or(StatusCode::BAD_REQUEST)?;
        if len > MAX_BODY_BYTES {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
    }
    if request.body().size_hint().lower() > MAX_BODY_BYTES as u64 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(())
}

async fn read_bounded_body(body: HttpBodyBuf, limit: usize) -> Result<Bytes, StatusCode> {
    let mut stream = body.into_data_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| StatusCode::BAD_REQUEST)?;
        if bytes.len().saturating_add(chunk.len()) > limit {
            return Err(StatusCode::PAYLOAD_TOO_LARGE);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(bytes))
}

type Body<T> = Result<Json<T>, JsonRejection>;
type Reply = Result<Json<Response>, StatusCode>;

fn valid<T>(body: Body<T>) -> Result<T, StatusCode> {
    body.map(|Json(value)| value)
        .map_err(|rejection| rejection.status())
}

async fn challenge(
    State(service): State<Service>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    body: Body<ChallengeRequest>,
) -> Reply {
    let request = valid(body)?;
    if request.administrator == request.sender {
        return Ok(Json(Response::new(Outcome::Rejected)));
    }
    if let Err(outcome) = service.sender.validate(&request.address) {
        return Ok(Json(Response::new(outcome)));
    }
    let challenge = Secret::generate();
    let proof = challenge.fingerprint();
    let now = now_ms();
    let outcome = service
        .store
        .begin(&request, &challenge, peer.ip(), now)
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if outcome != Outcome::Accepted {
        return Ok(Json(Response::new(outcome)));
    }
    let registration = request.registration;
    let alert = Alert {
        hint: Hint::Challenge {
            registration,
            challenge,
        }
        .encoded(),
        delivery: registration,
        language: request.language,
        expires_at_ms: now.saturating_add(relay::CHALLENGE_LIFETIME_MS),
    };
    let outcome = service.sender.send(&request.address, &alert).await;
    if !matches!(outcome, Outcome::Accepted | Outcome::Unknown) {
        service
            .store
            .discard_pending(registration, proof)
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    }
    Ok(Json(Response::new(outcome)))
}

async fn confirm(State(service): State<Service>, body: Body<ConfirmRequest>) -> Reply {
    service
        .store
        .confirm(valid(body)?, now_ms())
        .await
        .map(Json)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

async fn verify(State(service): State<Service>, body: Body<Grant>) -> Reply {
    service
        .store
        .verify(valid(body)?, now_ms())
        .await
        .map(Json)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

async fn revoke(State(service): State<Service>, body: Body<RevokeRequest>) -> Reply {
    service
        .store
        .revoke(valid(body)?)
        .await
        .map(Json)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

async fn send(State(service): State<Service>, body: Body<SendRequest>) -> Reply {
    let request = valid(body)?;
    let decision = service
        .store
        .reserve(&request, now_ms())
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let (address, language, attempt) = match decision {
        Decision::Return(outcome) => return Ok(Json(Response::new(outcome))),
        Decision::Send {
            address,
            language,
            attempt,
        } => (address, language, attempt),
    };
    let alert = Alert {
        language,
        delivery: request.delivery,
        hint: request.hint,
        expires_at_ms: request.expires_at_ms,
    };
    let outcome = match service.sender.validate(&address) {
        Ok(()) => service.sender.send(&address, &alert).await,
        Err(outcome) => outcome,
    };
    service
        .store
        .finish(
            request.grant.registration,
            request.delivery,
            attempt,
            outcome,
        )
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(Response::new(outcome)))
}
