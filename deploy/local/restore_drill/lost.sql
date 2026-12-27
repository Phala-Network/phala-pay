-- After the last archived WAL, in controlled mode: what the restore must lose (merchant.py).
UPDATE api_keys SET revoked_at = now() WHERE id = '77777777-7777-7777-7777-777777777772';
UPDATE deposit_addresses SET status = 'retired', retired_at = now()
WHERE id = '99999999-9999-9999-9999-999999999991';
INSERT INTO deposit_addresses (id, account_id, livemode, customer_id, version)
VALUES ('99999999-9999-9999-9999-999999999992', :'account', false,
        '88888888-8888-8888-8888-888888888888', 2);
INSERT INTO addresses (
    id, account_id, livemode, chain_id, deposit_address_id, salt, treasury, address
)
VALUES ('99999999-9999-9999-9999-9999999999a2', :'account', false, 11155111,
        '99999999-9999-9999-9999-999999999992', :'salt', :'treasury', :'address');
INSERT INTO events (id, account_id, livemode, type, object_type, object_id, actor, data, created)
VALUES (:'event', :'account', false, 'deposit.credited', 'deposit',
        'e2facb38-9b5c-57c6-9f75-01e57d34b8d5', 'system', :'data'::jsonb,
        to_timestamp(1790000000));
UPDATE treasuries SET replaced_at = to_timestamp(:applied)
WHERE id = '77777777-7777-7777-7777-777777777773';
UPDATE treasuries SET applied_at = to_timestamp(:applied)
WHERE id = '77777777-7777-7777-7777-777777777775';
UPDATE deposit_addresses SET status = 'retired', retired_at = now()
WHERE id = '99999999-9999-9999-9999-999999999992';
INSERT INTO deposit_addresses (id, account_id, livemode, customer_id, version)
VALUES ('99999999-9999-9999-9999-999999999993', :'account', false,
        '88888888-8888-8888-8888-888888888888', 3);
INSERT INTO addresses (
    id, account_id, livemode, chain_id, deposit_address_id, salt, treasury, address
)
VALUES ('99999999-9999-9999-9999-9999999999a3', :'account', false, 11155111,
        '99999999-9999-9999-9999-999999999993', :'salt_v3', :'treasury_v2', :'address_v3');
