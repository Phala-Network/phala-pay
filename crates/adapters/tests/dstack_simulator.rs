//! Opt-in coverage for the pinned dstack simulator.

use alloy_signer_local::PrivateKeySigner;
use ed25519_dalek::{Signature, Verifier as _, VerifyingKey};
use sha2::{Digest, Sha256};
use topup_adapters::attestation::{AttestedWebhookKey, DstackAttestor, report_data};
use topup_adapters::signer::dstack::DstackSigner;
use topup_core::{
    BACKUP_KEY_DOMAIN, CLIENT_SECRET_KEY_DOMAIN, DB_APP_KEY_DOMAIN, DB_OWNER_KEY_DOMAIN,
    Signer as _, WebhookKeyId,
};

const ACCOUNT: &str = "acct_0123456789abcdef0123456789abcdef";

#[tokio::test]
async fn dstack_signing_and_attestation() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(endpoint) = std::env::var("DSTACK_SIMULATOR_ENDPOINT") else {
        eprintln!("skipped: set DSTACK_SIMULATOR_ENDPOINT to run the dstack simulator test");
        return Ok(());
    };

    let signer = DstackSigner::with_endpoint(endpoint.clone());
    let payload = b"simulator webhook payload";
    let key = WebhookKeyId::new(ACCOUNT, false, 1).ok_or("valid key id")?;
    let public_key = signer.webhook_public_key(&key).await?;
    let signature = signer.sign_webhook(&key, payload).await?;
    let verifying_key = VerifyingKey::from_bytes(&public_key.0)?;
    verifying_key.verify(payload, &Signature::from_bytes(&signature.0))?;
    // Every account, mode, and version has its own key.
    for other in [
        WebhookKeyId::new(ACCOUNT, true, 1),
        WebhookKeyId::new(ACCOUNT, false, 2),
        WebhookKeyId::new("acct_fedcba9876543210fedcba9876543210", false, 1),
    ] {
        let other = other.ok_or("valid key id")?;
        assert_ne!(signer.webhook_public_key(&other).await?, public_key);
    }

    // Database passwords: stable per app id, one per login, and distinct from other domains.
    let owner = signer.derive_secret(DB_OWNER_KEY_DOMAIN).await?;
    let owner_again = DstackSigner::with_endpoint(endpoint.clone())
        .derive_secret(DB_OWNER_KEY_DOMAIN)
        .await?;
    let app = signer.derive_secret(DB_APP_KEY_DOMAIN).await?;
    let backup = signer.derive_backup_key().await?;
    assert_eq!(owner.expose_secret(), owner_again.expose_secret());
    assert_ne!(owner.expose_secret(), app.expose_secret());
    assert_ne!(app.expose_secret(), backup.expose_secret());

    let evidence = DstackAttestor::with_endpoint(endpoint)
        .attest(b"integration-test", ACCOUNT, false, &[1])
        .await?;
    let attested = [AttestedWebhookKey {
        version: 1,
        public_key,
    }];
    assert_eq!(evidence.webhook_keys, attested);
    // The pinned simulator emits versioned binary attestation bytes. TDX report_data is a raw
    // 64-byte field, not a MsgPack integer array. This checks the SDK plumbing only: patching
    // report_data invalidates the simulator fixture's original signature.
    let mut padded = evidence.report_data.to_vec();
    padded.resize(64, 0);
    assert!(
        evidence
            .quote
            .windows(padded.len())
            .any(|window| window == padded)
    );
    assert_eq!(
        evidence.report_data,
        report_data(b"integration-test", ACCOUNT, false, &attested).ok_or("report data")?
    );
    assert!(!evidence.info.app_id.is_empty());
    assert_eq!(evidence.info.compose_hash.len(), 32);
    Ok(())
}

// Baseline from dstack-sdk 0.1.3 and the pinned 0.6.7 simulator fixture. Hash the ordered
// 32-byte secrets and their 20-byte EVM addresses separately so failures never print keys.
#[tokio::test]
async fn v0_key_and_address_compatibility() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(endpoint) = std::env::var("DSTACK_SIMULATOR_ENDPOINT") else {
        return Ok(());
    };
    let signer = DstackSigner::with_endpoint(endpoint);
    let live = WebhookKeyId::new(ACCOUNT, true, 1)
        .ok_or("valid key id")?
        .domain();
    let test = WebhookKeyId::new(ACCOUNT, false, 1)
        .ok_or("valid key id")?
        .domain();
    let mut keys = Sha256::new();
    let mut addresses = Sha256::new();
    for domain in [
        DB_OWNER_KEY_DOMAIN,
        DB_APP_KEY_DOMAIN,
        BACKUP_KEY_DOMAIN,
        CLIENT_SECRET_KEY_DOMAIN,
        "migration/import/v1",
        "migration/export/v1",
        &live,
        &test,
    ] {
        let key = signer.derive_secret(domain).await?;
        keys.update(key.expose_secret());
        let wallet = PrivateKeySigner::from_slice(key.expose_secret())?;
        addresses.update(wallet.address().as_slice());
    }
    assert_eq!(
        hex::encode(keys.finalize()),
        "5a9b967778f0e04b6f67e6e132ff4ec829d9108dd66e39b54753c9b3174b4641"
    );
    assert_eq!(
        hex::encode(addresses.finalize()),
        "7a26ccf1df8ff231e51708470d8f6f4c94f49f526c91d54acaec67a705666f5e"
    );
    Ok(())
}
