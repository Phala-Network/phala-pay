-- Before the backup, in both modes: the drill's markers, and an account whose merchant credential,
-- credited deposit, and quotes must survive the restore.
BEGIN;
CREATE TABLE restore_drill_marker (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    mode text NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp()
);

INSERT INTO accounts (id, name)
VALUES ('11111111-1111-1111-1111-111111111111', 'restore-drill');
INSERT INTO api_keys (id, account_id, livemode, kind, prefix, last4, key_hash, created_by)
VALUES (gen_random_uuid(), '11111111-1111-1111-1111-111111111111', false, 'secret',
        'ppay_sk_test_', right(:'merchant_key', 4), sha256(convert_to(:'merchant_key', 'UTF8')), 'admin');
INSERT INTO customers (id, account_id, livemode, client_reference_id)
VALUES (
    '22222222-2222-2222-2222-222222222222',
    '11111111-1111-1111-1111-111111111111',
    true,
    'restore-drill-customer'
);
-- A quote keeps the terms it was issued with, and a deposit is bound to the account's payment
-- settings revision (docs/design/payment-settings.md §7); the account's `unconfigured` revision is
-- the one its creation made.
INSERT INTO quotes (
    id, account_id, livemode, customer_id, route, amount_atomic, price_scaled, credit_minor,
    expires_at, status, closed_at, route_version, settings_revision_id, terms, address_id, window_start
)
SELECT
    '55555555-5555-5555-5555-555555555555',
    '11111111-1111-1111-1111-111111111111',
    true,
    '22222222-2222-2222-2222-222222222222',
    'restore-drill',
    1000,
    25000000,
    250,
    '2026-09-22T00:15:00Z',
    'expired',
    '2026-09-22T00:15:00Z',
    1,
    current_revision_id,
    '{"quote_ttl_seconds": 900, "quote_spread_bps": 50, "quote_tolerance_bps": 100,
      "quote_amount_decimals": 4, "min_amount": 100, "min_deposit_atomic": "0",
      "max_deposit_atomic": "1000000", "min_refund_atomic": "1", "confirmations": "finalized"}',
    '33333333-3333-3333-3333-333333333333', '2026-09-21T23:59:00Z'
FROM payment_settings_state
WHERE account_id = '11111111-1111-1111-1111-111111111111' AND livemode;
-- An open v0.13 quote survives the backup, but its price window must end at the restore point.
INSERT INTO quotes (
    id, account_id, livemode, customer_id, route, amount_atomic, price_scaled, credit_minor,
    expires_at, status, route_version, settings_revision_id, terms, address_id, window_start
)
SELECT '55555555-5555-5555-5555-555555555556', account_id, livemode, customer_id, route,
       amount_atomic, price_scaled, credit_minor, now() + interval '1 hour', 'open',
       route_version, settings_revision_id, terms, address_id, now() - interval '1 minute'
FROM quotes WHERE id = '55555555-5555-5555-5555-555555555555';
INSERT INTO addresses (
    id, account_id, livemode, chain_id, quote_id, salt, treasury, address
)
VALUES (
    '33333333-3333-3333-3333-333333333333',
    '11111111-1111-1111-1111-111111111111',
    true,
    1,
    '55555555-5555-5555-5555-555555555555',
    '0xeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee',
    '0x0000000000000000000000000000000000007ea5',
    '0xdddddddddddddddddddddddddddddddddddddddd'
);
INSERT INTO deposits (
    id, account_id, livemode, customer_id, chain_id, tx_hash, log_index, receipt_log_index,
    block_number, block_hash, block_time, address_id, route, route_version, asset_contract,
    from_address, tx_from, tx_nonce, amount_atomic, state, next_attempt_at, valuation_at,
    price_scaled, price_source, credit_minor, final_at, settings_revision_id
)
VALUES (
    '44444444-4444-4444-4444-444444444444',
    '11111111-1111-1111-1111-111111111111',
    true,
    '22222222-2222-2222-2222-222222222222',
    1,
    '0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    0,
    0,
    100,
    '0xffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff',
    '2026-09-22T00:00:00Z',
    '33333333-3333-3333-3333-333333333333',
    'restore-drill',
    1,
    '0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
    '0xcccccccccccccccccccccccccccccccccccccccc',
    '0xcccccccccccccccccccccccccccccccccccccccc',
    0,
    1000,
    'credited',
    now(),
    '2026-09-22T00:00:00Z',
    25000000,
    'spot',
    250,
    '2026-09-22T00:00:00Z',
    (SELECT current_revision_id FROM payment_settings_state
     WHERE account_id = '11111111-1111-1111-1111-111111111111' AND livemode)
);
INSERT INTO heartbeat DEFAULT VALUES;
INSERT INTO restore_drill_marker(mode) VALUES ('base');
COMMIT;
