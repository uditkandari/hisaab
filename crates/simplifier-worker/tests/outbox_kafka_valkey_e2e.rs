//! End-to-end integration test against local PostgreSQL 17, Apache Kafka (KRaft),
//! and Valkey 8 containers.
//!
//! Proves:
//! (a) Expense outbox -> Relay -> Kafka `ledger.events.v1` -> worker -> PG `simplified_debts`
//!     + Valkey Lua CAS update completes with p99 <= 500ms.
//! (b) Out-of-order stale `ledger_version` is rejected by Valkey Lua CAS.
//! (c) Malformed poison-pill payload routes to `ledger.events.dlq.v1` while healthy events flow.
//! (d) Concurrent cold-cache reads coalesce to 1 DB load via `api_server::cache::Singleflight`.

#![forbid(unsafe_code)]
#![deny(clippy::float_arithmetic, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use api_server::cache::{FlightRole, Singleflight};
use rskafka::client::partition::{OffsetAt, UnknownTopicHandling};
use serde_json::json;
use simplifier_worker::kafka::{KafkaTopicProducer, connect_kafka, ensure_topic};
use simplifier_worker::outbox::relay_outbox_batch;
use simplifier_worker::processor::{
    IncomingRecord, MAX_RETRIES, ProcessOutcome, process_event_record,
};
use simplifier_worker::types::{GroupBalancesCache, LEDGER_DLQ_TOPIC, LEDGER_EVENTS_TOPIC};
use simplifier_worker::valkey::{
    DEFAULT_CACHE_TTL_SECS, balance_payload_key, balance_version_key, cas_update_group_balances,
    get_group_balances_json,
};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

async fn connect_env() -> TestResult<(PgPool, redis::aio::ConnectionManager, Vec<String>)> {
    let _ = dotenvy::dotenv();
    let database_url = std::env::var("DATABASE_URL")?;
    let valkey_url =
        std::env::var("VALKEY_URL").unwrap_or_else(|_| "redis://localhost:6379".to_owned());
    let brokers: Vec<String> = std::env::var("KAFKA_BROKERS")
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
    let valkey = redis::aio::ConnectionManager::new(redis_client).await?;
    Ok((pool, valkey, brokers))
}

async fn seed_user(pool: &PgPool, label: &str) -> TestResult<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users (id, email, display_name, default_ccy) VALUES ($1, $2, $3, 'USD')",
    )
    .bind(id)
    .bind(format!("{label}-{id}@example.test"))
    .bind(label)
    .execute(pool)
    .await?;
    Ok(id)
}

async fn cleanup(
    pool: &PgPool,
    valkey: &mut redis::aio::ConnectionManager,
    gid: Uuid,
    users: &[Uuid],
) {
    let _ = sqlx::query("DELETE FROM outbox_events WHERE aggregate_id = $1")
        .bind(gid)
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM simplified_debts WHERE group_id = $1")
        .bind(gid)
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM pairwise_balances WHERE group_id = $1")
        .bind(gid)
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM group_members WHERE group_id = $1")
        .bind(gid)
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM groups WHERE id = $1")
        .bind(gid)
        .execute(pool)
        .await;
    for u in users {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(u)
            .execute(pool)
            .await;
    }
    let _: Result<(), _> = redis::cmd("DEL")
        .arg(balance_payload_key(gid))
        .arg(balance_version_key(gid))
        .query_async(valkey)
        .await;
}

#[tokio::test]
async fn outbox_kafka_valkey_cas_dlq_and_singleflight_e2e() -> TestResult {
    let (pool, mut valkey, brokers) = connect_env().await?;
    let kafka = connect_kafka(brokers).await?;
    ensure_topic(&kafka, LEDGER_EVENTS_TOPIC, 1, 1).await?;
    ensure_topic(&kafka, LEDGER_DLQ_TOPIC, 1, 1).await?;

    let events_producer = KafkaTopicProducer::new(&kafka, LEDGER_EVENTS_TOPIC, 0).await?;
    let dlq_producer = KafkaTopicProducer::new(&kafka, LEDGER_DLQ_TOPIC, 0).await?;
    let events_consumer = kafka
        .partition_client(
            LEDGER_EVENTS_TOPIC.to_owned(),
            0,
            UnknownTopicHandling::Retry,
        )
        .await?;
    let dlq_consumer = kafka
        .partition_client(LEDGER_DLQ_TOPIC.to_owned(), 0, UnknownTopicHandling::Retry)
        .await?;

    let alice = seed_user(&pool, "e2e-alice").await?;
    let bob = seed_user(&pool, "e2e-bob").await?;
    let gid = Uuid::now_v7();
    sqlx::query("INSERT INTO groups (id, name, default_ccy, ledger_version, created_by) VALUES ($1, 'E2E Group', 'USD', 0, $2)")
        .bind(gid)
        .bind(alice)
        .execute(&pool)
        .await?;
    for u in [alice, bob] {
        sqlx::query(
            "INSERT INTO group_members (group_id, user_id, role) VALUES ($1, $2, 'MEMBER')",
        )
        .bind(gid)
        .bind(u)
        .execute(&pool)
        .await?;
    }

    let outcome: TestResult = async {
        // Ensure pre-existing unrelated outbox rows (if any) won't pollute our measurement.
        let (user_a, user_b, sign) = if alice < bob {
            (alice, bob, 1i64)
        } else {
            (bob, alice, -1i64)
        };

        // ── (a) Outbox -> Relay -> Kafka -> Worker -> simplified_debts + Valkey CAS (p99 <= 500ms)
        let mut latencies_ms = Vec::with_capacity(5);
        for step in 1..=5i64 {
            let start = Instant::now();
            let mut next_events_offset = events_consumer
                .get_offset(OffsetAt::Latest)
                .await
                .map_err(|e| format!("get_offset failed: {e}"))?;

            let mut tx = pool.begin().await?;
            sqlx::query("UPDATE groups SET ledger_version = $2 WHERE id = $1")
                .bind(gid)
                .bind(step)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO pairwise_balances (group_id, user_a, user_b, currency_code, net_minor)
                 VALUES ($1, $2, $3, 'USD', $4)
                 ON CONFLICT (group_id, user_a, user_b, currency_code)
                 DO UPDATE SET net_minor = EXCLUDED.net_minor, updated_at = NOW()",
            )
            .bind(gid)
            .bind(user_a)
            .bind(user_b)
            .bind(sign * step * 1_000)
            .execute(&mut *tx)
            .await?;

            let payload = json!({
                "event_id": Uuid::now_v7(),
                "group_id": gid,
                "ledger_version": step,
                "currency_code": "USD"
            });
            sqlx::query(
                "INSERT INTO outbox_events (aggregate_id, event_type, payload) VALUES ($1, 'expense.created.v1', $2)",
            )
            .bind(gid)
            .bind(payload)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;

            let relayed = relay_outbox_batch(&pool, &events_producer, 50).await?;
            assert!(relayed >= 1, "expected outbox relay to publish at least 1 event");

            let (records, _) = events_consumer
                .fetch_records(next_events_offset, 1..1_048_576, 1_000)
                .await
                .map_err(|e| format!("fetch_records failed: {e}"))?;
            assert!(!records.is_empty(), "expected record on ledger.events.v1");

            let mut processed_group = false;
            for rec in records {
                let key_bytes = rec.record.key.as_deref();
                let val_bytes = rec.record.value.as_deref().unwrap_or(&[]);
                let res = process_event_record(
                    &pool,
                    &mut valkey,
                    &dlq_producer,
                    IncomingRecord {
                        key: key_bytes,
                        payload: val_bytes,
                        source_topic: LEDGER_EVENTS_TOPIC,
                        source_offset: rec.offset,
                    },
                    Duration::from_millis(5),
                )
                .await?;
                if matches!(res, ProcessOutcome::Updated { group_id, .. } if group_id == gid) {
                    processed_group = true;
                }
                next_events_offset = rec.offset + 1;
            }
            let _ = next_events_offset;
            assert!(processed_group, "expected worker to process group {gid} step {step}");

            let elapsed_ms = start.elapsed().as_millis();
            latencies_ms.push(elapsed_ms);
        }

        let mut sorted = latencies_ms.clone();
        sorted.sort_unstable();
        let p99_ms = sorted.last().copied().unwrap_or(u128::MAX);
        assert!(p99_ms <= 500, "e2e recompute p99 exceeded 500ms: {p99_ms}ms");

        let simplified_rows: Vec<(Uuid, Uuid, i64, i64)> = sqlx::query_as(
            "SELECT from_user_id, to_user_id, amount_minor, ledger_version
             FROM simplified_debts WHERE group_id = $1",
        )
        .bind(gid)
        .fetch_all(&pool)
        .await?;
        assert_eq!(simplified_rows.len(), 1);
        assert_eq!(simplified_rows[0].0, bob);
        assert_eq!(simplified_rows[0].1, alice);
        assert_eq!(simplified_rows[0].2, 5_000);
        assert_eq!(simplified_rows[0].3, 5);

        let cached_raw = get_group_balances_json(&mut valkey, gid)
            .await?
            .ok_or("expected Valkey cache populated")?;
        let cached: GroupBalancesCache = serde_json::from_str(&cached_raw)?;
        assert_eq!(cached.ledger_version, 5);
        println!(
            "PASS (a): outbox -> Kafka -> worker -> PG + Valkey CAS; latencies_ms={latencies_ms:?}, p99={p99_ms}ms <= 500ms"
        );

        // ── (b) Out-of-order stale ledger_version rejected by Valkey Lua CAS
        let stale_payload = serde_json::to_string(&GroupBalancesCache {
            group_id: gid,
            ledger_version: 2,
            currencies: vec![],
        })?;
        let stale_applied = cas_update_group_balances(
            &mut valkey,
            gid,
            2,
            &stale_payload,
            DEFAULT_CACHE_TTL_SECS,
        )
        .await?;
        assert!(!stale_applied, "Valkey Lua CAS must reject stale ledger_version 2 < 5");

        let after_raw = get_group_balances_json(&mut valkey, gid)
            .await?
            .ok_or("Valkey cache entry disappeared")?;
        let after: GroupBalancesCache = serde_json::from_str(&after_raw)?;
        assert_eq!(after.ledger_version, 5, "stale write must never overwrite v5");
        println!("PASS (b): Valkey Lua CAS rejected stale ledger_version=2; v5 preserved");

        // ── (c) Poison-pill malformed payload routes to DLQ while healthy event flows
        let dlq_start_offset = dlq_consumer
            .get_offset(OffsetAt::Latest)
            .await
            .map_err(|e| format!("dlq get_offset failed: {e}"))?;
        let events_before_poison = events_consumer
            .get_offset(OffsetAt::Latest)
            .await
            .map_err(|e| format!("events get_offset failed: {e}"))?;

        let poison_bytes = b"{not-valid-json".to_vec();
        events_producer
            .publish_ledger_event(gid, "expense.created.v1", poison_bytes.clone())
            .await?;

        let (poison_records, _) = events_consumer
            .fetch_records(events_before_poison, 1..1_048_576, 1_000)
            .await
            .map_err(|e| format!("fetch poison failed: {e}"))?;
        assert_eq!(poison_records.len(), 1);
        let poison_rec = &poison_records[0];
        let dlq_res = process_event_record(
            &pool,
            &mut valkey,
            &dlq_producer,
            IncomingRecord {
                key: poison_rec.record.key.as_deref(),
                payload: poison_rec.record.value.as_deref().unwrap_or(&[]),
                source_topic: LEDGER_EVENTS_TOPIC,
                source_offset: poison_rec.offset,
            },
            Duration::from_millis(5),
        )
        .await?;
        assert!(matches!(
            dlq_res,
            ProcessOutcome::RoutedToDlq { attempts: MAX_RETRIES, .. }
        ));

        let (dlq_records, _) = dlq_consumer
            .fetch_records(dlq_start_offset, 1..1_048_576, 1_000)
            .await
            .map_err(|e| format!("fetch dlq failed: {e}"))?;
        assert!(!dlq_records.is_empty(), "expected poison pill in ledger.events.dlq.v1");
        let dlq_rec = &dlq_records[0].record;
        assert_eq!(dlq_rec.value.as_deref(), Some(poison_bytes.as_slice()));
        assert_eq!(
            dlq_rec.headers.get("attempts").map(Vec::as_slice),
            Some(b"3".as_slice())
        );

        // Subsequent healthy event on same partition flows cleanly.
        let healthy_payload = serde_json::to_vec(&json!({
            "event_id": Uuid::now_v7(),
            "group_id": gid,
            "ledger_version": 5,
            "currency_code": "USD"
        }))?;
        let healthy_offset = events_consumer
            .get_offset(OffsetAt::Latest)
            .await
            .map_err(|e| format!("healthy get_offset failed: {e}"))?;
        events_producer
            .publish_ledger_event(gid, "expense.created.v1", healthy_payload)
            .await?;
        let (healthy_recs, _) = events_consumer
            .fetch_records(healthy_offset, 1..1_048_576, 1_000)
            .await
            .map_err(|e| format!("fetch healthy failed: {e}"))?;
        let healthy_res = process_event_record(
            &pool,
            &mut valkey,
            &dlq_producer,
            IncomingRecord {
                key: healthy_recs[0].record.key.as_deref(),
                payload: healthy_recs[0].record.value.as_deref().unwrap_or(&[]),
                source_topic: LEDGER_EVENTS_TOPIC,
                source_offset: healthy_recs[0].offset,
            },
            Duration::from_millis(5),
        )
        .await?;
        assert!(matches!(healthy_res, ProcessOutcome::Updated { group_id, .. } if group_id == gid));
        println!("PASS (c): poison pill routed to DLQ (attempts=3); healthy event processed normally");

        // ── (d) Concurrent cold-cache reads coalesce to 1 DB load via Singleflight
        let sf: Arc<Singleflight<Uuid, String>> = Arc::new(Singleflight::new());
        let db_calls = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::with_capacity(20);
        for _ in 0..20 {
            let sf_clone = Arc::clone(&sf);
            let calls_clone = Arc::clone(&db_calls);
            handles.push(tokio::spawn(async move {
                sf_clone
                    .execute(gid, move || async move {
                        calls_clone.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        Ok("{\"ledger_version\":5}".to_owned())
                    })
                    .await
            }));
        }

        let mut leaders = 0usize;
        let mut followers = 0usize;
        for h in handles {
            let (val, role) = h.await??;
            assert_eq!(val, "{\"ledger_version\":5}");
            match role {
                FlightRole::Leader => leaders += 1,
                FlightRole::Follower => followers += 1,
            }
        }
        assert_eq!(db_calls.load(Ordering::SeqCst), 1);
        assert_eq!(leaders, 1);
        assert_eq!(followers, 19);
        println!("PASS (d): 20 concurrent cold-cache reads coalesced via Singleflight (1 leader, 19 followers, db_calls=1)");

        Ok(())
    }
    .await;

    cleanup(&pool, &mut valkey, gid, &[alice, bob]).await;
    outcome
}
