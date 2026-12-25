// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Only enumerated screen operations can pass the mobile presentation boundary.
//! A caller never chooses a Control operation, file path or server URL.

use super::{ChannelPage, encode};
use crate::{BridgeError, SessionHandle, executor::execute};
use o_machine_roamie_core::{
    RoamieError,
    contract::{
        attachments::AttachmentQuery,
        chat::MessageReference,
        identifiers::{ChannelEventId, LocalAttachmentId, LocalMessageId, TurnId},
    },
    runtime::{
        AnswerRequest, CompletionReview, CompletionTarget, ModelSlot, RuntimeResult,
        ServiceOperation, SessionHandle as Session, UploadId,
    },
};
use proto::{
    SourceId,
    store::{BotCursor, BotQuery, BotStatus},
};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum ScreenAction {
    ReviewTodo {
        target: CompletionTarget,
    },
    ConfirmTodo {
        review: CompletionReview,
    },
    InteractiveAnswer {
        request: AnswerRequest,
    },
    Attachments {
        query: AttachmentQuery,
    },
    EarlierMessages {
        before: Option<ChannelEventId>,
    },
    Quote {
        event_id: ChannelEventId,
    },
    DiscardMessage {
        message: LocalMessageId,
    },
    RetryUpload {
        message: LocalMessageId,
        attachment: LocalAttachmentId,
    },
    CancelTurn {
        turn_id: TurnId,
    },
    Bots {
        closed: bool,
        cursor: Option<BotCursor>,
        search: Option<String>,
    },
    CreateBot {
        name: String,
        role: String,
    },
    Channels {},
    ChannelHistory {
        source_id: SourceId,
        before: Option<ChannelEventId>,
    },
    Extensions {},
    Service {
        namespace: String,
        operation: ServiceOperation,
    },
    ModelSettings {},
    ChangeModel {
        slot: ModelSlot,
        expected: Option<String>,
        target: Option<String>,
    },
    SpeechDirectory {
        preferred: Option<String>,
    },
    ChangeSharedVoice {
        namespace: String,
        revision: String,
        voice: String,
        synthesis_speed: Option<f64>,
    },
    Context {},
}

#[uniffi::export]
impl SessionHandle {
    pub async fn screen_action(&self, request: String) -> Result<String, BridgeError> {
        if request.len() > 512 * 1024 {
            return Err(RoamieError::InvalidTransition.into());
        }
        let action = serde_json::from_str::<ScreenAction>(&request)
            .map_err(|_| RoamieError::InvalidTransition)?;
        let session = self.session.clone();
        execute(async move { action.perform(&session).await }).await
    }
}

impl ScreenAction {
    async fn perform(self, session: &Session) -> RuntimeResult<String> {
        match self {
            Self::SpeechDirectory { preferred } => {
                encode(&session.speech_directory(preferred).await?)
            }
            Self::ChangeSharedVoice {
                namespace,
                revision,
                voice,
                synthesis_speed,
            } => {
                let revision = revision
                    .parse()
                    .map_err(|_| RoamieError::InvalidTransition)?;
                encode(
                    &session
                        .change_shared_voice(namespace, revision, voice, synthesis_speed)
                        .await?,
                )
            }
            Self::ReviewTodo { target } => encode(&session.review_todo(target).await?),
            Self::ConfirmTodo { review } => {
                session.confirm_todo(review).await?;
                encode(&())
            }
            Self::InteractiveAnswer { request } => {
                encode(&session.interactive_answer(request).await?)
            }
            Self::Attachments { query } => encode(&session.attachments(query, 36).await?),
            Self::EarlierMessages { before } => encode(&session.load_earlier(before, 50).await?),
            Self::Quote { event_id } => encode(
                &session
                    .quoted_message(MessageReference {
                        channel: session.id().channel.clone(),
                        event_id,
                    })
                    .await?,
            ),
            Self::DiscardMessage { message } => encode(&session.discard_unsent(message).await?),
            Self::RetryUpload {
                message,
                attachment,
            } => encode(
                &session
                    .retry_upload(UploadId {
                        message,
                        attachment,
                    })
                    .await?,
            ),
            Self::CancelTurn { turn_id } => encode(&session.cancel_turn(turn_id).await?),
            Self::Bots {
                closed,
                cursor,
                search,
            } => {
                let page = session
                    .query_bots(BotQuery {
                        status: closed.then_some(BotStatus::Closed),
                        keyword: search.filter(|text| !text.trim().is_empty()),
                        cursor,
                        limit: 60,
                        ..BotQuery::default()
                    })
                    .await?;
                let items: Vec<_> = page
                    .items
                    .into_iter()
                    .filter(|bot| bot.status.is_closed() == closed)
                    .collect();
                encode(&json!({ "items": items, "cursor": page.next_cursor }))
            }
            Self::CreateBot { name, role } => encode(&session.spawn_bot(name, role).await?),
            Self::Channels {} => channel_directory(session).await,
            Self::ChannelHistory { source_id, before } => {
                channel_history(session, source_id, before).await
            }
            Self::Service {
                namespace,
                operation,
            } => encode(&session.service(namespace, operation).await?),
            Self::Extensions {} => extension_directory(session).await,
            Self::ModelSettings {} => encode(&session.model_settings().await?),
            Self::ChangeModel {
                slot,
                expected,
                target,
            } => encode(&session.change_model(slot, expected, target).await?),
            Self::Context {} => encode(&session.context_occupancy().await?),
        }
    }
}

async fn channel_directory(session: &Session) -> RuntimeResult<String> {
    let channels = session.other_channels().await?;
    let summaries: Vec<_> = channels
        .iter()
        .map(|channel| {
            json!({
                "source_id": channel.identity().source_id,
                "online": channel.online,
                "last_event_at_ms": channel.last_event_at_ms,
            })
        })
        .collect();
    encode(&summaries)
}

async fn channel_history(
    session: &Session,
    source_id: SourceId,
    before: Option<ChannelEventId>,
) -> RuntimeResult<String> {
    let channel = session
        .other_channels()
        .await?
        .into_iter()
        .find(|channel| channel.identity().source_id == source_id)
        .ok_or(RoamieError::StaleOperation)?;
    let page = session.read_only_page(&channel, before, 50).await?;
    encode(&ChannelPage {
        messages: page.messages,
        next_before: page.next_before,
    })
}

async fn extension_directory(session: &Session) -> RuntimeResult<String> {
    let catalog = session.discover_services().await?;
    let services: Vec<_> = catalog
        .services
        .iter()
        .filter(|service| service.owner.is_some())
        .map(|service| {
            json!({
                "namespace": service.namespace,
                "interface": service.interface.to_string(),
                "actions": service.actions,
            })
        })
        .collect();
    encode(&services)
}
