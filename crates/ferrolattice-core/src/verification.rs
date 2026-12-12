//! Interactive emoji (SAS) verification, of the user's own new session and of
//! other people.
//!
//! Every verification request, outgoing or incoming, gets a task that follows
//! its state and reports it as [`CryptoEvent::Verification`]. The side that
//! sent the request starts the emoji comparison once the other side has
//! accepted; the other side accepts it automatically, since the user already
//! agreed to the request.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::StreamExt as _;
use matrix_sdk::{
    Client,
    encryption::verification::{
        CancelInfo, SasState, SasVerification, Verification, VerificationRequest,
        VerificationRequestState,
    },
    ruma::{
        UserId,
        events::{
            key::verification::{
                VerificationMethod, cancel::CancelCode,
                request::ToDeviceKeyVerificationRequestEvent,
            },
            room::message::{MessageType, OriginalSyncRoomMessageEvent},
        },
    },
};

use crate::{
    CryptoCommand, CryptoEvent, CryptoFailure, Event, SasEmoji, UserRef, VerificationCancel,
    VerificationPhase, VerificationUpdate,
    backend::{EventSink, Task},
};

/// Running verification requests by flow ID.
#[derive(Clone, Default)]
pub(crate) struct Flows(Arc<Mutex<HashMap<String, VerificationRequest>>>);

impl Flows {
    fn insert(&self, request: &VerificationRequest) -> bool {
        self.0.lock().is_ok_and(|mut flows| {
            flows
                .insert(request.flow_id().to_owned(), request.clone())
                .is_none()
        })
    }

    fn get(&self, flow_id: &str) -> Option<VerificationRequest> {
        self.0.lock().ok()?.get(flow_id).cloned()
    }

    fn remove(&self, flow_id: &str) {
        if let Ok(mut flows) = self.0.lock() {
            flows.remove(flow_id);
        }
    }

    fn contains(&self, flow_id: &str) -> bool {
        self.0.lock().is_ok_and(|flows| flows.contains_key(flow_id))
    }
}

/// An own-device request nobody answered within this time is sent again:
/// the other devices ignore requests from devices they do not know yet.
const RESEND_AFTER: Duration = Duration::from_secs(8);
/// Requests sent at most for one "verify this session".
const SEND_ATTEMPTS: u32 = 4;

/// Listens for incoming verification requests (to-device ones from the
/// user's other devices, in-room ones from other people). Dropping the task
/// removes the handlers.
pub(crate) fn listen(client: &Client, flows: &Flows, events: &EventSink) -> Task {
    let to_device = {
        let flows = flows.clone();
        let events = events.clone();
        client.add_event_handler(
            move |event: ToDeviceKeyVerificationRequestEvent, client: Client| {
                let flows = flows.clone();
                let events = events.clone();
                async move {
                    incoming(
                        &client,
                        &event.sender,
                        event.content.transaction_id.as_str(),
                        &flows,
                        &events,
                    )
                    .await;
                }
            },
        )
    };
    let in_room = {
        let flows = flows.clone();
        let events = events.clone();
        client.add_event_handler(move |event: OriginalSyncRoomMessageEvent, client: Client| {
            let flows = flows.clone();
            let events = events.clone();
            async move {
                if matches!(event.content.msgtype, MessageType::VerificationRequest(_))
                    && client.user_id() != Some(&*event.sender)
                {
                    incoming(
                        &client,
                        &event.sender,
                        event.event_id.as_str(),
                        &flows,
                        &events,
                    )
                    .await;
                }
            }
        })
    };
    let guards = [
        client.event_handler_drop_guard(to_device),
        client.event_handler_drop_guard(in_room),
    ];
    Task::spawn(async move {
        let _guards = guards;
        std::future::pending::<()>().await;
    })
}

async fn incoming(
    client: &Client,
    sender: &UserId,
    flow_id: &str,
    flows: &Flows,
    events: &EventSink,
) {
    if let Some(request) = client
        .encryption()
        .get_verification_request(sender, flow_id)
        .await
    {
        follow(client, request, flows, events);
    } else if client.user_id() == Some(sender) {
        // The request came from an own device this one does not know yet, so
        // the crypto layer ignored it. Fetch the device list: the requesting
        // device sends the request again.
        if let Err(error) = client.encryption().request_user_identity(sender).await {
            tracing::warn!(%error, "could not refresh own devices");
        }
    }
}

/// Handles the verification commands.
pub(crate) fn handle(client: &Client, flows: &Flows, events: &EventSink, command: CryptoCommand) {
    let client = client.clone();
    let flows = flows.clone();
    let events = events.clone();
    tokio::spawn(async move {
        if let Err(failure) = run_command(&client, &flows, &events, command).await {
            events.emit(Event::Crypto(CryptoEvent::Failed(failure)));
        }
    });
}

async fn run_command(
    client: &Client,
    flows: &Flows,
    events: &EventSink,
    command: CryptoCommand,
) -> Result<(), CryptoFailure> {
    let failed = |error: &dyn std::fmt::Display| {
        tracing::warn!(%error, "verification step failed");
        CryptoFailure::VerificationFailed
    };
    let methods = || vec![VerificationMethod::SasV1];
    match command {
        CryptoCommand::VerifyThisSession => {
            let encryption = client.encryption();
            let user_id = client.user_id().ok_or(CryptoFailure::VerificationFailed)?;
            let identity = encryption
                .get_user_identity(user_id)
                .await
                .map_err(|e| failed(&e))?
                .ok_or(CryptoFailure::VerificationFailed)?;
            for attempt in 1..=SEND_ATTEMPTS {
                let request = identity
                    .request_verification_with_methods(methods())
                    .await
                    .map_err(|e| failed(&e))?;
                follow(client, request.clone(), flows, events);
                if attempt == SEND_ATTEMPTS || answered_within(&request, RESEND_AFTER).await {
                    break;
                }
                // Replace it quietly; the UI follows the newest request.
                flows.remove(request.flow_id());
                let _ = request.cancel().await;
            }
        }
        CryptoCommand::VerifyUser { user_id } => {
            let user_id =
                UserId::parse(&user_id).map_err(|_| CryptoFailure::UserCannotBeVerified)?;
            let identity = client
                .encryption()
                .request_user_identity(&user_id)
                .await
                .map_err(|e| failed(&e))?
                .ok_or(CryptoFailure::UserCannotBeVerified)?;
            let request = identity
                .request_verification_with_methods(methods())
                .await
                .map_err(|e| failed(&e))?;
            follow(client, request, flows, events);
        }
        CryptoCommand::AcceptVerification { flow_id } => {
            let request = flows
                .get(&flow_id)
                .ok_or(CryptoFailure::VerificationFailed)?;
            request
                .accept_with_methods(methods())
                .await
                .map_err(|e| failed(&e))?;
        }
        CryptoCommand::ConfirmEmojis { flow_id } => {
            sas(client, flows, &flow_id)
                .await?
                .confirm()
                .await
                .map_err(|e| failed(&e))?;
        }
        CryptoCommand::EmojisDontMatch { flow_id } => {
            sas(client, flows, &flow_id)
                .await?
                .mismatch()
                .await
                .map_err(|e| failed(&e))?;
        }
        CryptoCommand::CancelVerification { flow_id } => {
            if let Ok(sas) = sas(client, flows, &flow_id).await {
                sas.cancel().await.map_err(|e| failed(&e))?;
            } else if let Some(request) = flows.get(&flow_id) {
                request.cancel().await.map_err(|e| failed(&e))?;
            }
        }
        _ => {}
    }
    Ok(())
}

async fn sas(
    client: &Client,
    flows: &Flows,
    flow_id: &str,
) -> Result<SasVerification, CryptoFailure> {
    let request = flows
        .get(flow_id)
        .ok_or(CryptoFailure::VerificationFailed)?;
    client
        .encryption()
        .get_verification(request.other_user_id(), flow_id)
        .await
        .and_then(Verification::sas)
        .ok_or(CryptoFailure::VerificationFailed)
}

/// Waits until the other side reacts to `request` (or it ends).
async fn answered_within(request: &VerificationRequest, time: Duration) -> bool {
    let waiting = |state: &VerificationRequestState| {
        matches!(state, VerificationRequestState::Created { .. })
    };
    let mut changes = request.changes();
    if !waiting(&request.state()) {
        return true;
    }
    tokio::time::timeout(time, async {
        while let Some(state) = changes.next().await {
            if !waiting(&state) {
                return;
            }
        }
    })
    .await
    .is_ok()
}

/// Starts following `request` (once per flow).
fn follow(client: &Client, request: VerificationRequest, flows: &Flows, events: &EventSink) {
    if !flows.insert(&request) {
        return;
    }
    let client = client.clone();
    let flows = flows.clone();
    let events = events.clone();
    tokio::spawn(async move {
        let flow_id = request.flow_id().to_owned();
        let mut flow = Flow::new(&client, &request, events, flows.clone()).await;
        follow_request(&mut flow, &request).await;
        flows.remove(&flow_id);
    });
}

/// What the UI is told about one verification.
struct Flow {
    update: VerificationUpdate,
    events: EventSink,
    /// A flow removed from here was replaced and stays quiet.
    flows: Flows,
}

impl Flow {
    async fn new(
        client: &Client,
        request: &VerificationRequest,
        events: EventSink,
        flows: Flows,
    ) -> Self {
        let other = request.other_user_id();
        let display_name = match client.get_dm_room(other) {
            Some(room) => room
                .get_member_no_sync(other)
                .await
                .ok()
                .flatten()
                .and_then(|member| member.display_name().map(ToOwned::to_owned)),
            None => None,
        };
        Self {
            update: VerificationUpdate {
                flow_id: request.flow_id().to_owned(),
                other_user: UserRef {
                    user_id: other.to_string(),
                    display_name,
                    avatar_url: None,
                },
                other_device: None,
                is_self_verification: request.is_self_verification(),
                incoming: !request.we_started(),
                phase: VerificationPhase::Waiting,
            },
            events,
            flows,
        }
    }

    fn send(&self) {
        if self.flows.contains(&self.update.flow_id) {
            self.events.emit(Event::Crypto(CryptoEvent::Verification(
                self.update.clone(),
            )));
        }
    }

    fn emit(&mut self, phase: VerificationPhase) {
        if self.update.phase != phase {
            self.update.phase = phase;
            self.send();
        }
    }

    fn emit_first(&mut self, phase: VerificationPhase) {
        self.update.phase = phase;
        self.send();
    }
}

async fn follow_request(flow: &mut Flow, request: &VerificationRequest) {
    let mut changes = request.changes();
    let mut state = Some(request.state());
    let mut first = true;
    while let Some(current) = match state.take() {
        Some(state) => Some(state),
        None => changes.next().await,
    } {
        let phase = match current {
            VerificationRequestState::Created { .. } => VerificationPhase::Waiting,
            VerificationRequestState::Requested {
                other_device_data, ..
            } => {
                flow.update.other_device = Some(device_name(&other_device_data));
                VerificationPhase::Requested
            }
            VerificationRequestState::Ready {
                other_device_data, ..
            } => {
                flow.update.other_device = Some(device_name(&other_device_data));
                if request.we_started()
                    && let Err(error) = request.start_sas().await
                {
                    tracing::warn!(%error, "could not start the emoji comparison");
                }
                VerificationPhase::Waiting
            }
            VerificationRequestState::Transitioned { verification } => {
                if let Some(sas) = verification.sas() {
                    follow_sas(flow, &sas).await;
                } else {
                    // Only emoji comparison is offered, so this does not happen.
                    let _ = request.cancel().await;
                    flow.emit(VerificationPhase::Cancelled(VerificationCancel::Other));
                }
                return;
            }
            VerificationRequestState::Done => VerificationPhase::Done,
            VerificationRequestState::Cancelled(info) => {
                VerificationPhase::Cancelled(cancel_reason(&info))
            }
        };
        let finished = matches!(
            phase,
            VerificationPhase::Done | VerificationPhase::Cancelled(_)
        );
        if first {
            first = false;
            flow.emit_first(phase);
        } else {
            flow.emit(phase);
        }
        if finished {
            return;
        }
    }
}

async fn follow_sas(flow: &mut Flow, sas: &SasVerification) {
    if !sas.we_started()
        && let Err(error) = sas.accept().await
    {
        tracing::warn!(%error, "could not accept the emoji comparison");
    }
    let mut changes = sas.changes();
    let mut state = Some(sas.state());
    while let Some(current) = match state.take() {
        Some(state) => Some(state),
        None => changes.next().await,
    } {
        let phase = match current {
            SasState::Created { .. } | SasState::Started { .. } | SasState::Accepted { .. } => {
                VerificationPhase::Waiting
            }
            SasState::KeysExchanged {
                emojis: Some(emojis),
                ..
            } => VerificationPhase::Emojis(
                emojis
                    .indices
                    .iter()
                    .zip(emojis.emojis.iter())
                    .map(|(index, emoji)| SasEmoji {
                        index: *index,
                        symbol: emoji.symbol.to_owned(),
                        description: emoji.description.to_owned(),
                    })
                    .collect(),
            ),
            SasState::KeysExchanged { emojis: None, .. } => {
                // The other side offers only numbers, which the UI does not show.
                let _ = sas.cancel().await;
                VerificationPhase::Cancelled(VerificationCancel::Other)
            }
            SasState::Confirmed => VerificationPhase::Confirmed,
            SasState::Done { .. } => VerificationPhase::Done,
            SasState::Cancelled(info) => VerificationPhase::Cancelled(cancel_reason(&info)),
        };
        let finished = matches!(
            phase,
            VerificationPhase::Done | VerificationPhase::Cancelled(_)
        );
        flow.emit(phase);
        if finished {
            return;
        }
    }
}

fn device_name(device: &matrix_sdk_base::crypto::DeviceData) -> String {
    device
        .display_name()
        .map_or_else(|| device.device_id().to_string(), ToOwned::to_owned)
}

fn cancel_reason(info: &CancelInfo) -> VerificationCancel {
    cancel_code_reason(info.cancel_code(), info.cancelled_by_us())
}

fn cancel_code_reason(code: &CancelCode, by_us: bool) -> VerificationCancel {
    match code {
        CancelCode::MismatchedSas | CancelCode::KeyMismatch => VerificationCancel::Mismatch,
        CancelCode::Timeout => VerificationCancel::Timeout,
        CancelCode::Accepted => VerificationCancel::AcceptedElsewhere,
        CancelCode::User if by_us => VerificationCancel::ByUs,
        CancelCode::User => VerificationCancel::ByThem,
        _ => VerificationCancel::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_codes_map_to_plain_reasons() {
        assert_eq!(
            cancel_code_reason(&CancelCode::MismatchedSas, true),
            VerificationCancel::Mismatch
        );
        assert_eq!(
            cancel_code_reason(&CancelCode::User, true),
            VerificationCancel::ByUs
        );
        assert_eq!(
            cancel_code_reason(&CancelCode::User, false),
            VerificationCancel::ByThem
        );
        assert_eq!(
            cancel_code_reason(&CancelCode::Timeout, false),
            VerificationCancel::Timeout
        );
        assert_eq!(
            cancel_code_reason(&CancelCode::Accepted, false),
            VerificationCancel::AcceptedElsewhere
        );
        assert_eq!(
            cancel_code_reason(&CancelCode::UnknownMethod, false),
            VerificationCancel::Other
        );
    }

    #[test]
    fn flows_are_tracked_once() {
        let flows = Flows::default();
        assert!(flows.get("x").is_none());
        flows.remove("x");
    }
}
