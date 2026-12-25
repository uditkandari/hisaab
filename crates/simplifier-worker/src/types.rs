//! Shared event contracts, cache DTOs, topic constants, and typed errors.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const LEDGER_EVENTS_TOPIC: &str = "ledger.events.v1";
pub const LEDGER_DLQ_TOPIC: &str = "ledger.events.dlq.v1";

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error("database error: {0}")]
    Db(#[from] sqlx::Error),
    #[error("valkey/redis error: {0}")]
    Cache(#[from] redis::RedisError),
    #[error("kafka error: {0}")]
    Kafka(String),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("ledger domain error: {0}")]
    Ledger(#[from] ledger_core::LedgerError),
    #[error("malformed event payload: {0}")]
    MalformedEvent(String),
    #[error("integer overflow during balance aggregation")]
    Overflow,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LedgerOutboxEvent {
    pub event_id: Uuid,
    pub group_id: Uuid,
    #[serde(default)]
    pub expense_id: Option<Uuid>,
    #[serde(default)]
    pub ledger_tx_id: Option<Uuid>,
    pub ledger_version: i64,
    #[serde(default)]
    pub currency_code: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserBalanceCache {
    pub user_id: Uuid,
    pub net_minor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimplifiedTransferCache {
    pub from_user_id: Uuid,
    pub to_user_id: Uuid,
    pub amount_minor: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrencyBalancesCache {
    pub currency_code: String,
    pub net_balances: Vec<UserBalanceCache>,
    pub simplified_transfers: Vec<SimplifiedTransferCache>,
    pub algorithm_used: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupBalancesCache {
    pub group_id: Uuid,
    pub ledger_version: i64,
    pub currencies: Vec<CurrencyBalancesCache>,
}
