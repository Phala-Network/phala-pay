//! Concrete deposit state-machine steps.

pub mod confirm;
pub mod screen;

use chrono::Utc;
use topup_core::identity::event_id;

use crate::db::{Deposit, EventObject, OutboxEvent};

/// The `deposit.rejected` event of a deposit a step rejects.
fn rejected_event(deposit: &Deposit) -> OutboxEvent {
    OutboxEvent {
        id: event_id("deposit.rejected", deposit.id),
        event_type: "deposit.rejected".to_owned(),
        account_id: deposit.account_id,
        livemode: deposit.livemode,
        object: EventObject::Deposit(deposit.id),
        next_attempt_at: Utc::now(),
        actor: crate::db::SYSTEM_ACTOR.to_owned(),
        request: None,
        signing_key_version: None,
    }
}
