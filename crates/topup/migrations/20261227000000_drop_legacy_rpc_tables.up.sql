-- State of the RPC group framework and address sweeps that v0.10.0 replaced with chain reads. No
-- release since reads or writes these tables, so N-1 runs unchanged without them. The
-- owner-written audit in rpc_recoveries is kept.
DROP TABLE rpc_member_validations, rpc_config_acceptances, rpc_watermarks, rpc_role_bindings,
    scan_address_sweeps;
