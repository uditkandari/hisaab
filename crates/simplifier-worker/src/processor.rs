//! Debt simplification event processor with bounded exponential backoff,
//! PostgreSQL `simplified_debts` upsert, Valkey Lua CAS, and DLQ poison-pill routing.

use std::collections::BTreeMap;
use std::time::Duration;

use ledger_core::{SolverAlgorithm, UserId, simplify_debts};
use redis::aio::ConnectionManager;
use sqlx::PgPool;
use uuid::Uuid;

use crate::kafka::KafkaTopicProducer;
use crate::types::{
    CurrencyBalancesCache, GroupBalancesCache, LedgerOutboxEvent, SimplifiedTransferCache,
    UserBalanceCache, WorkerError,
};
use crate::valkey::{DEFAULT_CACHE_TTL_SECS, cas_update_group_balances};

pub const MAX_RETRIES: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessOutcome {
    Updated {
        group_id: Uuid,
        ledger_version: i64,
        cache_applied: bool,
    },
    RoutedToDlq {
        attempts: u32,
        reason: String,
    },
}

pub struct IncomingRecord<'a> {
    pub key: Option<&'a [u8]>,
    pub payload: &'a [u8],
    pub source_topic: &'a str,
    pub source_offset: i64,
}

/// Processes one Kafka record with up to `MAX_RETRIES` attempts using bounded
/// exponential backoff. Malformed payloads or exhausted failures are routed to
/// `ledger.events.dlq.v1` so healthy events on the same partition keep flowing.
pub async fn process_event_record(
    pool: &PgPool,
    valkey: &mut ConnectionManager,
    dlq: &KafkaTopicProducer,
    record: IncomingRecord<'_>,
    base_backoff: Duration,
) -> Result<ProcessOutcome, WorkerError> {
    let mut attempts: u32 = 0;
    let mut last_err;

    loop {
        attempts = attempts.saturating_add(1);
        match try_recompute_and_cache(pool, valkey, record.payload).await {
            Ok(outcome) => return Ok(outcome),
            Err(err) => {
                let is_malformed =
                    matches!(err, WorkerError::Serde(_) | WorkerError::MalformedEvent(_));
                last_err = err.to_string();
                if attempts >= MAX_RETRIES {
                    break;
                }
                let shift = attempts.saturating_sub(1).min(4);
                let factor = 1u32 << shift;
                let sleep_dur = base_backoff.saturating_mul(factor);
                tracing::warn!(
                    attempts,
                    is_malformed,
                    source_offset = record.source_offset,
                    error = %last_err,
                    "retrying kafka ledger event"
                );
                tokio::time::sleep(sleep_dur).await;
            }
        }
    }

    dlq.publish_dlq(
        record.key.map(|k| k.to_vec()),
        record.payload.to_vec(),
        record.source_topic,
        record.source_offset,
        attempts,
        &last_err,
    )
    .await?;
    tracing::error!(
        attempts,
        source_topic = record.source_topic,
        source_offset = record.source_offset,
        error = %last_err,
        "routed poison-pill event to DLQ"
    );
    Ok(ProcessOutcome::RoutedToDlq {
        attempts,
        reason: last_err,
    })
}

async fn try_recompute_and_cache(
    pool: &PgPool,
    valkey: &mut ConnectionManager,
    raw_payload: &[u8],
) -> Result<ProcessOutcome, WorkerError> {
    let event: LedgerOutboxEvent = serde_json::from_slice(raw_payload)?;
    if event.ledger_version < 0 {
        return Err(WorkerError::MalformedEvent(
            "negative ledger_version".to_owned(),
        ));
    }

    let mut tx = pool.begin().await?;
    let authoritative_version: Option<i64> =
        sqlx::query_scalar("SELECT ledger_version FROM groups WHERE id = $1")
            .bind(event.group_id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(authoritative_version) = authoritative_version else {
        return Err(WorkerError::MalformedEvent(format!(
            "group_id {} does not exist",
            event.group_id
        )));
    };

    let pairwise_rows: Vec<(Uuid, Uuid, String, i64)> = sqlx::query_as(
        "SELECT user_a, user_b, currency_code, net_minor
         FROM pairwise_balances
         WHERE group_id = $1 AND net_minor <> 0",
    )
    .bind(event.group_id)
    .fetch_all(&mut *tx)
    .await?;

    let mut per_currency: BTreeMap<String, BTreeMap<UserId, i64>> = BTreeMap::new();
    for (user_a, user_b, ccy, net_minor) in pairwise_rows {
        let bucket = per_currency.entry(ccy).or_default();
        let a_entry = bucket.entry(UserId(user_a)).or_insert(0);
        *a_entry = a_entry
            .checked_add(net_minor)
            .ok_or(WorkerError::Overflow)?;
        let neg = net_minor.checked_neg().ok_or(WorkerError::Overflow)?;
        let b_entry = bucket.entry(UserId(user_b)).or_insert(0);
        *b_entry = b_entry.checked_add(neg).ok_or(WorkerError::Overflow)?;
    }

    let mut currencies = Vec::with_capacity(per_currency.len());
    for (ccy, users_map) in per_currency {
        let net_list: Vec<(UserId, i64)> =
            users_map.into_iter().filter(|(_, net)| *net != 0).collect();
        let simplified = simplify_debts(&net_list)?;
        let algorithm_used = match simplified.algorithm {
            SolverAlgorithm::ExactBitmaskDp => "EXACT_BITMASK_DP",
            SolverAlgorithm::TwoHeapGreedy => "TWO_HEAP_GREEDY",
        };
        let net_balances = net_list
            .into_iter()
            .map(|(u, net_minor)| UserBalanceCache {
                user_id: u.0,
                net_minor,
            })
            .collect();
        let simplified_transfers = simplified
            .transfers
            .into_iter()
            .map(|t| SimplifiedTransferCache {
                from_user_id: t.from.0,
                to_user_id: t.to.0,
                amount_minor: t.amount_minor,
            })
            .collect();
        currencies.push(CurrencyBalancesCache {
            currency_code: ccy,
            net_balances,
            simplified_transfers,
            algorithm_used: algorithm_used.to_owned(),
        });
    }

    // Only overwrite PostgreSQL `simplified_debts` if this snapshot is not stale.
    let existing_ver: Option<i64> =
        sqlx::query_scalar("SELECT MAX(ledger_version) FROM simplified_debts WHERE group_id = $1")
            .bind(event.group_id)
            .fetch_one(&mut *tx)
            .await?;

    if existing_ver.is_none_or(|v| v <= authoritative_version) {
        sqlx::query("DELETE FROM simplified_debts WHERE group_id = $1")
            .bind(event.group_id)
            .execute(&mut *tx)
            .await?;
        for ccy_bucket in &currencies {
            for t in &ccy_bucket.simplified_transfers {
                sqlx::query(
                    "INSERT INTO simplified_debts (
                        group_id, currency_code, from_user_id, to_user_id,
                        amount_minor, algorithm_used, ledger_version, computed_at
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, NOW())",
                )
                .bind(event.group_id)
                .bind(&ccy_bucket.currency_code)
                .bind(t.from_user_id)
                .bind(t.to_user_id)
                .bind(t.amount_minor)
                .bind(&ccy_bucket.algorithm_used)
                .bind(authoritative_version)
                .execute(&mut *tx)
                .await?;
            }
        }
    }
    tx.commit().await?;

    let snapshot = GroupBalancesCache {
        group_id: event.group_id,
        ledger_version: authoritative_version,
        currencies,
    };
    let payload_json = serde_json::to_string(&snapshot)?;
    let cache_applied = cas_update_group_balances(
        valkey,
        event.group_id,
        authoritative_version,
        &payload_json,
        DEFAULT_CACHE_TTL_SECS,
    )
    .await?;

    Ok(ProcessOutcome::Updated {
        group_id: event.group_id,
        ledger_version: authoritative_version,
        cache_applied,
    })
}
