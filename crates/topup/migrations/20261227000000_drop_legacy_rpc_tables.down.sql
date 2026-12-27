-- Recreates the empty tables with their constraints and grants; their rows are not restored.
CREATE TABLE rpc_config_acceptances (
    config_digest text PRIMARY KEY,
    accepted_at timestamptz NOT NULL DEFAULT now()
);
CREATE TABLE rpc_member_validations (
    config_digest text NOT NULL REFERENCES rpc_config_acceptances,
    group_id text NOT NULL,
    member_id text NOT NULL,
    chain_id bigint NOT NULL CHECK (chain_id > 0),
    genesis_hash text NOT NULL,
    validated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (config_digest, group_id, member_id)
);
CREATE TABLE rpc_watermarks (
    chain_id bigint NOT NULL,
    group_id text NOT NULL,
    tag text NOT NULL CHECK (tag IN ('latest', 'safe', 'finalized', 'cursor')),
    epoch bigint NOT NULL DEFAULT 0,
    number bigint NOT NULL CHECK (number >= 0),
    hash text NOT NULL,
    parent_hash text NOT NULL,
    member_id text NOT NULL,
    config_digest text NOT NULL,
    accepted_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (chain_id, group_id, tag, epoch)
);
CREATE TABLE rpc_role_bindings (
    chain_id bigint NOT NULL,
    role text NOT NULL CHECK (role IN ('a', 'b')),
    group_id text NOT NULL,
    PRIMARY KEY (chain_id, role),
    UNIQUE (chain_id, group_id)
);
CREATE TABLE scan_address_sweeps (
    chain_id bigint NOT NULL CHECK (chain_id >= 0),
    lane text NOT NULL CHECK (lane IN ('finalized', 'head', 'missing')),
    epoch bigint NOT NULL,
    anchor bigint NOT NULL CHECK (anchor >= 0),
    from_block bigint NOT NULL CHECK (from_block >= 0),
    through_block bigint NOT NULL CHECK (through_block >= 0),
    block_time timestamptz,
    horizon bigint,
    last_id uuid NOT NULL,
    PRIMARY KEY (chain_id, lane)
);
-- The schema's default privileges grant topup_app every write: narrow them as they were.
REVOKE UPDATE, DELETE ON rpc_config_acceptances, rpc_member_validations, rpc_role_bindings FROM topup_app;
REVOKE DELETE ON rpc_watermarks FROM topup_app;
GRANT UPDATE (validated_at) ON rpc_member_validations TO topup_app;
