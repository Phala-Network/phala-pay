-- Recreates the empty table with its constraints and grants; its rows are not restored.
CREATE TABLE reconciliation_deposit_cursors (
    chain_id bigint PRIMARY KEY CHECK (chain_id >= 0),
    next_block bigint NOT NULL CHECK (next_block >= 0),
    updated_at timestamptz NOT NULL DEFAULT now()
);
-- The schema's default privileges grant topup_app every write: narrow them as they were.
REVOKE DELETE ON reconciliation_deposit_cursors FROM topup_app;
