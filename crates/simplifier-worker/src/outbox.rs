//! Transactional Outbox Relay (`SELECT ... FOR UPDATE SKIP LOCKED` -> Kafka).

use std::time::Duration;

use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::kafka::KafkaTopicProducer;
use crate::types::WorkerError;

/// Relays up to `batch_size` unpublished outbox rows to Kafka `ledger.events.v1`
/// keyed by `aggregate_id` (`group_id`), then marks `published_at = NOW()`.
pub async fn relay_outbox_batch(
    pool: &PgPool,
    producer: &KafkaTopicProducer,
    batch_size: i64,
) -> Result<usize, WorkerError> {
    let mut tx = pool.begin().await?;
    let rows: Vec<(i64, Uuid, String, Value)> = sqlx::query_as(
        "SELECT id, aggregate_id, event_type, payload
         FROM outbox_events
         WHERE published_at IS NULL
         ORDER BY id ASC
         LIMIT $1
         FOR UPDATE SKIP LOCKED",
    )
    .bind(batch_size)
    .fetch_all(&mut *tx)
    .await?;

    if rows.is_empty() {
        tx.rollback().await?;
        return Ok(0);
    }

    let mut published_ids = Vec::with_capacity(rows.len());
    for (id, aggregate_id, event_type, payload) in rows {
        let payload_bytes = serde_json::to_vec(&payload)?;
        producer
            .publish_ledger_event(aggregate_id, &event_type, payload_bytes)
            .await?;
        published_ids.push(id);
    }

    sqlx::query("UPDATE outbox_events SET published_at = NOW() WHERE id = ANY($1)")
        .bind(&published_ids)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    Ok(published_ids.len())
}

pub async fn run_outbox_relay_loop(
    pool: PgPool,
    producer: KafkaTopicProducer,
    poll_interval: Duration,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    loop {
        if *shutdown.borrow() {
            break;
        }
        match relay_outbox_batch(&pool, &producer, 100).await {
            Ok(0) => {
                tokio::select! {
                    _ = tokio::time::sleep(poll_interval) => {}
                    _ = shutdown.changed() => break,
                }
            }
            Ok(count) => {
                tracing::debug!(count, "relayed outbox batch to kafka");
            }
            Err(err) => {
                tracing::error!(error = %err, "outbox relay batch failed");
                tokio::select! {
                    _ = tokio::time::sleep(poll_interval) => {}
                    _ = shutdown.changed() => break,
                }
            }
        }
    }
}
