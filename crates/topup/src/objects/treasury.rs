//! Treasuries as the API returns them (`GET /v1/treasuries/{id}`).

use serde::Serialize;
use utoipa::ToSchema;

use crate::treasuries;

/// An account's treasury of one chain and mode (design D10): the only address the forwarders
/// issued over it can pay.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct Treasury {
    /// Treasury id, `trs_…`.
    pub id: String,
    /// Always `treasury`.
    pub object: String,
    /// The mode.
    pub livemode: bool,
    /// EVM chain identifier.
    pub chain_id: u64,
    /// The treasury address.
    pub address: String,
    /// `eoa` (an EIP-191 signature recovered to the address) or `contract` (a deployed
    /// contract's EIP-1271 approval).
    pub kind: String,
    /// `pending` (a live change waiting for `effective_at`; cancel it with
    /// `POST /v1/treasuries/{id}/cancel`), `active` (the chain's current treasury: new quotes and
    /// deposit address networks pay it), `replaced` (a former treasury; addresses issued over it
    /// still pay it), or `canceled`.
    pub status: String,
    /// When the treasury applies or applied, Unix seconds: at once for a chain's first treasury
    /// and in test mode, 48 hours after the proof for a later live change.
    pub effective_at: i64,
    /// When it was proven, Unix seconds.
    pub created: i64,
    /// When a later treasury replaced it, Unix seconds.
    pub replaced_at: Option<i64>,
    /// When it was canceled, Unix seconds.
    pub canceled_at: Option<i64>,
    /// Why it was canceled: `requested` (you canceled it) or `sanctioned` (a sanctions list named
    /// the address when the change was due to apply, so it never applied).
    pub cancellation_reason: Option<String>,
    /// Whether crediting of deposits to forwarders over this address is paused: they stay
    /// `pending` and no `deposit.credited` is sent until it resumes.
    pub crediting_paused: bool,
    /// Who paused crediting: `merchant` (`POST /v1/treasuries/{id}/pause`) and, or, `operator`.
    /// Each lifts only its own pause.
    pub crediting_paused_by: Vec<String>,
}

/// The API representation of a treasury.
pub(crate) fn treasury_object(treasury: &treasuries::Treasury) -> Treasury {
    Treasury {
        id: treasuries::public_id(treasury.id),
        object: "treasury".to_owned(),
        livemode: treasury.livemode,
        chain_id: treasury.chain_id,
        address: format!("{:#x}", treasury.address),
        kind: treasury.kind.code().to_owned(),
        status: treasury.status.code().to_owned(),
        effective_at: treasury.effective_at.timestamp(),
        created: treasury.created_at.timestamp(),
        replaced_at: treasury.replaced_at.map(|at| at.timestamp()),
        canceled_at: treasury.canceled_at.map(|at| at.timestamp()),
        cancellation_reason: treasury
            .cancellation_reason
            .map(|reason| reason.code().to_owned()),
        crediting_paused: !treasury.crediting_paused_by.is_empty(),
        crediting_paused_by: treasury.crediting_paused_by.clone(),
    }
}
