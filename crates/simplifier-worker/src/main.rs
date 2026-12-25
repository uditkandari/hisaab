//! Daemon binary running the Outbox Relay and Kafka Debt Simplifier consumer.

#![forbid(unsafe_code)]
#![deny(clippy::float_arithmetic, clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use rskafka::client::partition::UnknownTopicHandling;
use simplifier_worker::kafka::{KafkaTopicProducer, connect_kafka, ensure_topic};
use simplifier_worker::outbox::run_outbox_relay_loop;
use simplifier_worker::processor::{IncomingRecord, process_event_record};
use simplifier_worker::types::{LEDGER_DLQ_TOPIC, LEDGER_EVENTS_TOPIC};
use sqlx::postgres::PgPoolOptions;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,simplifier_worker=debug")),
        )
        .init();

    let database_url = std::env::var("DATABASE_URL")?;
    let valkey_url =
        std::env::var("VALKEY_URL").unwrap_or_else(|_| "redis://localhost:6379".to_owned());
    let kafka_brokers: Vec<String> = std::env::var("KAFKA_BROKERS")
        .unwrap_or_else(|_| "localhost:9092".to_owned())
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();

    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect(&database_url)
        .await?;
    let redis_client = redis::Client::open(valkey_url)?;
    let mut valkey = redis::aio::ConnectionManager::new(redis_client).await?;

    let kafka = connect_kafka(kafka_brokers).await?;
    ensure_topic(&kafka, LEDGER_EVENTS_TOPIC, 1, 1).await?;
    ensure_topic(&kafka, LEDGER_DLQ_TOPIC, 1, 1).await?;

    let relay_producer = KafkaTopicProducer::new(&kafka, LEDGER_EVENTS_TOPIC, 0).await?;
    let dlq_producer = KafkaTopicProducer::new(&kafka, LEDGER_DLQ_TOPIC, 0).await?;
    let consumer = kafka
        .partition_client(
            LEDGER_EVENTS_TOPIC.to_owned(),
            0,
            UnknownTopicHandling::Retry,
        )
        .await?;

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let relay_handle = tokio::spawn(run_outbox_relay_loop(
        pool.clone(),
        relay_producer,
        Duration::from_millis(25),
        shutdown_rx.clone(),
    ));

    let mut next_offset: i64 = 0;
    tracing::info!("simplifier-worker started");

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                let _ = shutdown_tx.send(true);
                break;
            }
            fetched = consumer.fetch_records(next_offset, 1..1_048_576, 100) => {
                match fetched {
                    Ok((records, _high_watermark)) => {
                        for record_and_offset in records {
                            let offset = record_and_offset.offset;
                            let key = record_and_offset.record.key.as_deref();
                            let value = record_and_offset.record.value.as_deref().unwrap_or(&[]);
                            if let Err(err) = process_event_record(
                                &pool,
                                &mut valkey,
                                &dlq_producer,
                                IncomingRecord {
                                    key,
                                    payload: value,
                                    source_topic: LEDGER_EVENTS_TOPIC,
                                    source_offset: offset,
                                },
                                Duration::from_millis(25),
                            )
                            .await
                            {
                                tracing::error!(offset, error = %err, "event processing error");
                            }
                            next_offset = offset + 1;
                        }
                    }
                    Err(err) => {
                        tracing::error!(error = %err, "kafka fetch_records failed");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        }
    }

    let _ = relay_handle.await;
    tracing::info!("simplifier-worker stopped cleanly");
    Ok(())
}
