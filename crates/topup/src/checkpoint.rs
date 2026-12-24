//! Dual-source finalized checkpoints; a disagreement can never lower or replace durable evidence.
use crate::db::chain_reads::{self, Boundary};
use crate::scanner::ScannerError;
use alloy_primitives::B256;
use sqlx::PgPool;
use std::time::Duration;
use topup_adapters::chain::evm::{ChainError, ChainReader, FinalizedHead};

/// Pause before the one re-read of a finalized head that an endpoint answered below its highest.
const REGRESSED_RETRY_DELAY: Duration = Duration::from_secs(2);

fn read_failed(error: ChainError) -> ScannerError {
    ScannerError::Endpoint {
        endpoint: "read",
        error,
    }
}

fn verify_failed(error: ChainError) -> ScannerError {
    ScannerError::Endpoint {
        endpoint: "verify",
        error,
    }
}

/// A gateway's stale node usually gives way to a current one on the next request, so a regressed
/// head is read once more; the reader's guard refuses it again if it is still stale. No other
/// failure is retried here.
async fn finalized_header<R: ChainReader>(reader: &R) -> Result<(FinalizedHead, B256), ChainError> {
    match reader.finalized_header().await {
        Err(ChainError::FinalizedHeadRegressed { .. }) => {
            tokio::time::sleep(REGRESSED_RETRY_DELAY).await;
            reader.finalized_header().await
        }
        result => result,
    }
}

/// Advance only after both endpoints still attest the previous checkpoint and the new boundary.
pub async fn advance<R: ChainReader, V: ChainReader>(
    pool: &PgPool,
    chain: u64,
    read: &R,
    verify: &V,
) -> Result<Boundary, ScannerError> {
    if let Some(previous) = chain_reads::checkpoint(pool, chain).await? {
        let (a, b) = tokio::join!(read.header(previous.number), verify.header(previous.number));
        if [a.as_ref().ok(), b.as_ref().ok()]
            .iter()
            .flatten()
            .any(|header| header.0 != previous.hash)
        {
            chain_reads::freeze(pool, chain, "finalized_checkpoint_conflict").await?;
            tracing::error!(
                tags.alert = "TopupFinalizedCheckpointConflict",
                chain_id = chain,
                "stored finalized checkpoint hash changed; chain frozen"
            );
            return Err(ScannerError::Disagreement);
        }
        a.map_err(read_failed)?;
        b.map_err(verify_failed)?;
    }
    let (a, b) = tokio::join!(finalized_header(read), finalized_header(verify));
    let ((a, ah), (b, bh)) = (a.map_err(read_failed)?, b.map_err(verify_failed)?);
    // A height difference is normal endpoint lag. Only the ahead endpoint needs a pin read.
    let number = a.number.min(b.number);
    let (a, b) = if a.number > number {
        (
            read.header(number).await.map_err(read_failed)?,
            (bh, b.time),
        )
    } else if b.number > number {
        (
            (ah, a.time),
            verify.header(number).await.map_err(verify_failed)?,
        )
    } else {
        ((ah, a.time), (bh, b.time))
    };
    if a != b {
        chain_reads::freeze(pool, chain, "finalized_checkpoint_conflict").await?;
        tracing::error!(
            tags.alert = "TopupFinalizedCheckpointConflict",
            chain_id = chain,
            "stored finalized checkpoint hash changed; chain frozen"
        );
        return Err(ScannerError::Disagreement);
    }
    let boundary = Boundary {
        number,
        hash: a.0,
        time: a.1,
    };
    chain_reads::advance_checkpoint(pool, chain, boundary).await?;
    chain_reads::checkpoint(pool, chain)
        .await?
        .ok_or(ScannerError::Disagreement)
}
