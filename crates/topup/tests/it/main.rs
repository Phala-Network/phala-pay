//! The integration tests, one program: a module per area, on the fixtures of [`support`].

#[path = "../support/mod.rs"]
mod support;

mod account_settings;
mod api;
mod api_conformance;
mod api_keys;
mod balance_and_forwarders;
mod cli;
mod confirmation_bounds;
mod contract_readiness;
mod daily_budgets;
mod database;
mod deposit_addresses;
mod fast_credit;
mod finality;
mod metadata;
mod outbox;
mod pending;
mod pump;
mod rate_locks;
mod reconciler;
mod refunds;
mod reorged_transfer;
mod restore_mode;
mod rollback_drill;
mod rpc_probe_diagnostics;
mod rpc_usage;
mod scanner;
mod screen;
mod startup;
mod sweeps;
mod transactions;
mod treasuries;
mod uniswap_twap;
mod webhook_endpoints;
