//! Pure-Rust Kafka producer / partition helper / DLQ router via `rskafka`.

use std::collections::BTreeMap;
use std::sync::Arc;

use rskafka::client::Client;
use rskafka::client::ClientBuilder;
use rskafka::client::error::{Error as KafkaError, ProtocolError};
use rskafka::client::partition::{Compression, PartitionClient, UnknownTopicHandling};
use rskafka::record::Record;
use uuid::Uuid;

use crate::types::{LEDGER_DLQ_TOPIC, LEDGER_EVENTS_TOPIC, WorkerError};

pub async fn connect_kafka(brokers: Vec<String>) -> Result<Arc<Client>, WorkerError> {
    let client = ClientBuilder::new(brokers)
        .build()
        .await
        .map_err(|e| WorkerError::Kafka(e.to_string()))?;
    Ok(Arc::new(client))
}

/// Creates a Kafka topic idempotently (ignores `TopicAlreadyExists`).
pub async fn ensure_topic(
    client: &Client,
    topic: &str,
    partitions: i32,
    replication_factor: i16,
) -> Result<(), WorkerError> {
    let controller = client
        .controller_client()
        .map_err(|e| WorkerError::Kafka(e.to_string()))?;
    match controller
        .create_topic(topic, partitions, replication_factor, 5_000)
        .await
    {
        Ok(()) => Ok(()),
        Err(KafkaError::ServerError {
            protocol_error: ProtocolError::TopicAlreadyExists,
            ..
        }) => Ok(()),
        Err(err) => Err(WorkerError::Kafka(err.to_string())),
    }
}

/// Deterministic FNV-1a partition hash on `group_id` for strict per-group causal ordering.
pub fn group_partition(group_id: Uuid, partition_count: i32) -> i32 {
    if partition_count <= 1 {
        return 0;
    }
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in group_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    let count_u64 = u64::try_from(partition_count).unwrap_or(1);
    let idx = hash % count_u64;
    i32::try_from(idx).unwrap_or(0)
}

pub fn now_kafka_timestamp() -> rskafka::chrono::DateTime<rskafka::chrono::Utc> {
    let dur = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = i64::try_from(dur.as_secs()).unwrap_or(0);
    rskafka::chrono::DateTime::from_timestamp(secs, dur.subsec_nanos()).unwrap_or_default()
}

pub struct KafkaTopicProducer {
    partition_client: Arc<PartitionClient>,
    pub topic: String,
}

impl KafkaTopicProducer {
    pub async fn new(client: &Client, topic: &str, partition: i32) -> Result<Self, WorkerError> {
        let partition_client = client
            .partition_client(topic.to_owned(), partition, UnknownTopicHandling::Retry)
            .await
            .map_err(|e| WorkerError::Kafka(e.to_string()))?;
        Ok(Self {
            partition_client: Arc::new(partition_client),
            topic: topic.to_owned(),
        })
    }

    pub async fn publish_ledger_event(
        &self,
        group_id: Uuid,
        event_type: &str,
        payload_bytes: Vec<u8>,
    ) -> Result<i64, WorkerError> {
        let mut headers = BTreeMap::new();
        headers.insert("event_type".to_owned(), event_type.as_bytes().to_vec());
        let record = Record {
            key: Some(group_id.to_string().into_bytes()),
            value: Some(payload_bytes),
            headers,
            timestamp: now_kafka_timestamp(),
        };
        let offsets = self
            .partition_client
            .produce(vec![record], Compression::NoCompression)
            .await
            .map_err(|e| WorkerError::Kafka(e.to_string()))?;
        offsets
            .first()
            .copied()
            .ok_or_else(|| WorkerError::Kafka("broker returned empty offset list".to_owned()))
    }

    pub async fn publish_dlq(
        &self,
        key: Option<Vec<u8>>,
        raw_payload: Vec<u8>,
        source_topic: &str,
        source_offset: i64,
        attempts: u32,
        error_reason: &str,
    ) -> Result<i64, WorkerError> {
        let mut headers = BTreeMap::new();
        headers.insert("source_topic".to_owned(), source_topic.as_bytes().to_vec());
        headers.insert(
            "source_offset".to_owned(),
            source_offset.to_string().into_bytes(),
        );
        headers.insert("attempts".to_owned(), attempts.to_string().into_bytes());
        headers.insert("error_reason".to_owned(), error_reason.as_bytes().to_vec());
        let record = Record {
            key,
            value: Some(raw_payload),
            headers,
            timestamp: now_kafka_timestamp(),
        };
        let offsets = self
            .partition_client
            .produce(vec![record], Compression::NoCompression)
            .await
            .map_err(|e| WorkerError::Kafka(e.to_string()))?;
        offsets
            .first()
            .copied()
            .ok_or_else(|| WorkerError::Kafka("DLQ broker returned empty offset list".to_owned()))
    }
}

pub async fn open_default_producers(
    client: &Client,
) -> Result<(KafkaTopicProducer, KafkaTopicProducer), WorkerError> {
    ensure_topic(client, LEDGER_EVENTS_TOPIC, 1, 1).await?;
    ensure_topic(client, LEDGER_DLQ_TOPIC, 1, 1).await?;
    let events = KafkaTopicProducer::new(client, LEDGER_EVENTS_TOPIC, 0).await?;
    let dlq = KafkaTopicProducer::new(client, LEDGER_DLQ_TOPIC, 0).await?;
    Ok((events, dlq))
}
