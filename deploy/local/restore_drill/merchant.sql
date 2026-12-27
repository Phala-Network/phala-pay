-- Before the backup, in controlled mode: the merchant whose later changes the restore loses
-- (merchant.py), with treasury A in force and its change to B pending with its time-lock over.
INSERT INTO accounts (id, name) VALUES (:'account', 'restore-drill-consistency');
-- The merchant accepts the drill's Sepolia PHA route in test mode, as POST /v1/payment_settings
-- writes it.
WITH revision AS (
    INSERT INTO payment_settings_revisions (id, account_id, livemode, kind, document, created_by)
    VALUES (gen_random_uuid(), :'account', false, 'configured',
            '{"chains": [{"chain_id": 11155111, "assets": [{"asset": "pha"}]}]}', 'restore drill')
    RETURNING id
)
UPDATE payment_settings_state SET status = 'configured', current_revision_id = revision.id
FROM revision WHERE account_id = :'account' AND NOT livemode;
INSERT INTO api_keys (id, account_id, livemode, kind, prefix, last4, key_hash, created_by)
VALUES ('77777777-7777-7777-7777-777777777771', :'account', false, 'secret', 'ppay_sk_test_',
        right(:'kept', 4), sha256(convert_to(:'kept', 'UTF8')), 'admin'),
       ('77777777-7777-7777-7777-777777777772', :'account', false, 'secret', 'ppay_sk_test_',
        right(:'lost', 4), sha256(convert_to(:'lost', 'UTF8')), 'admin');
INSERT INTO treasuries (
    id, account_id, livemode, chain_id, address, kind, proof_message, proof_signature,
    verified_at, effective_at, screened_at, applied_at, created_by
)
VALUES ('77777777-7777-7777-7777-777777777773', :'account', false, 11155111, :'treasury', 'eoa',
        'restore drill', '0x', to_timestamp(1789000000), to_timestamp(1789000000), now(),
        to_timestamp(1789000000), 'key_77777777777777777777777777777771');
-- T1 is in force before the backup; T2's time-lock ended but applies after the backup.
INSERT INTO treasuries (
    id, account_id, livemode, chain_id, address, kind, proof_message, proof_signature,
    verified_at, effective_at, screened_at, created_by
)
VALUES ('77777777-7777-7777-7777-777777777775', :'account', false, 11155111, :'treasury_v2',
        'eoa', 'restore drill', '0x', to_timestamp(1789500000), to_timestamp(1789500000), now(),
        'key_77777777777777777777777777777771');
INSERT INTO webhook_endpoints (id, account_id, livemode, url)
VALUES ('77777777-7777-7777-7777-777777777774', :'account', false,
        'http://product:8089/webhooks');
INSERT INTO customers (id, account_id, livemode, client_reference_id)
VALUES ('88888888-8888-8888-8888-888888888888', :'account', false, 'restore-drill-da');
INSERT INTO deposit_addresses (id, account_id, livemode, customer_id, version)
VALUES ('99999999-9999-9999-9999-999999999991', :'account', false,
        '88888888-8888-8888-8888-888888888888', 1);
INSERT INTO addresses (
    id, account_id, livemode, chain_id, deposit_address_id, salt, treasury, address
)
VALUES ('99999999-9999-9999-9999-9999999999a1', :'account', false, 11155111,
        '99999999-9999-9999-9999-999999999991', :'salt', :'treasury', :'address');
