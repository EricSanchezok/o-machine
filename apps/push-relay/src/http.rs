// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Requests are small capability-bearing JSON documents. Never log a body,
//! query, authorization header, address or provider response.

use crate::{Alert, Sender, Store, now_ms, storage::Decision};
use axum::{
    Json, Router,
    extract::{ConnectInfo, DefaultBodyLimit, Request, State, rejection::JsonRejection},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response as HttpResponse},
    routing::{get, post},
};
use om_ext_push::{
    crypto::{Hint, Secret},
    relay::{
        self, ChallengeRequest, ConfirmRequest, Grant, Outcome, Response, RevokeRequest,
        SendRequest,
    },
};
use std::{net::SocketAddr, sync::Arc};
use tokio::sync::Semaphore;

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
        .route_layer(DefaultBodyLimit::max(8 * 1024))
        .route_layer(middleware::from_fn_with_state(service.clone(), admit))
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
        return StatusCode::BAD_REQUEST.into_response();
    }
    let Ok(_permit) = service.available.try_acquire() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    match service.store.admit(peer.ip(), now_ms()).await {
        Ok(true) => {}
        Ok(false) => return StatusCode::TOO_MANY_REQUESTS.into_response(),
        Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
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
