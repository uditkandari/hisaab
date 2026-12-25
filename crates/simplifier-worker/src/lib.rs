//! Asynchronous debt simplification worker and Transactional Outbox Relay.

#![forbid(unsafe_code)]
#![deny(clippy::float_arithmetic, clippy::unwrap_used, clippy::expect_used)]

pub mod kafka;
pub mod outbox;
pub mod processor;
pub mod types;
pub mod valkey;

pub use outbox::relay_outbox_batch;
pub use processor::{IncomingRecord, MAX_RETRIES, ProcessOutcome, process_event_record};
pub use types::{
    CurrencyBalancesCache, GroupBalancesCache, LEDGER_DLQ_TOPIC, LEDGER_EVENTS_TOPIC,
    LedgerOutboxEvent, SimplifiedTransferCache, UserBalanceCache, WorkerError,
};
pub use valkey::{
    DEFAULT_CACHE_TTL_SECS, VALKEY_CAS_LUA, balance_payload_key, balance_version_key,
    cas_update_group_balances, get_group_balances_json,
};
