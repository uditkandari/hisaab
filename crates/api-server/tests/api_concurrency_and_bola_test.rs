//! Integration tests for `crates/api-server`:
//! (a) 50 concurrent Tokio tasks creating overlapping group expenses -> 0 `40P01` deadlocks
//! (b) Dual-layer BOLA/RLS enforcement -> `403 NOT_GROUP_MEMBER` for non-members + `401` on invalid JWT
//! (c) Idempotency-Key -> cached `201` replay on identical body, `409 IDEMPOTENCY_HASH_MISMATCH` on altered body
//! (d) Optimistic Concurrency Control -> stale `If-Match` returns RFC-9457 `409 VERSION_CONFLICT`
//! (e) Health probes, settlements, balance simplification, MinIO SigV4 presign, sync delta, and leave guard

#![forbid(unsafe_code)]
#![deny(clippy::float_arithmetic, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use api_server::auth::JwtVerifier;
use api_server::build_router;
use api_server::config::{AppState, S3Config};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use ed25519_dalek::SigningKey;
use ed25519_dalek::pkcs8::EncodePrivateKey;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use time::OffsetDateTime;
use tower::ServiceExt;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const TEST_ISSUER: &str = "https://auth.hisaab.test/realms/hisaab";
const TEST_AUDIENCE: &str = "hisaab-api";

#[derive(Debug, Serialize)]
struct TestClaims {
    sub: String,
    iss: String,
    aud: String,
    exp: u64,
}

struct TestHarness {
    pool: PgPool,
    router: Router,
    encoding_key: EncodingKey,
}

impl TestHarness {
    async fn new(max_connections: u32) -> TestResult<Self> {
        let _ = dotenvy::dotenv();
        let database_url = std::env::var("DATABASE_URL")?;
        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .connect(&database_url)
            .await?;

        // Ephemeral Ed25519 keypair generated in-memory per test harness (no Keycloak needed).
        let seed_bytes = Uuid::now_v7().into_bytes();
        let mut key_bytes = [0u8; 32];
        key_bytes[..16].copy_from_slice(&seed_bytes);
        key_bytes[16..].copy_from_slice(&Uuid::now_v7().into_bytes());
        let signing_key = SigningKey::from_bytes(&key_bytes);
        let pkcs8_der = signing_key.to_pkcs8_der()?;
        let pub_bytes = signing_key.verifying_key().to_bytes();

        let encoding_key = EncodingKey::from_ed_der(pkcs8_der.as_bytes());
        let verifier = JwtVerifier::from_ed_der(&pub_bytes, TEST_ISSUER, TEST_AUDIENCE)
            .map_err(|e| e.title)?;
        let s3 = S3Config {
            endpoint: "http://localhost:9000".to_owned(),
            bucket: "receipts".to_owned(),
            region: "us-east-1".to_owned(),
            access_key: "minioadmin".to_owned(),
            secret_key: "minioadmin_dev_password".to_owned(),
            presign_ttl_secs: 300,
        };
        let state = AppState::new(pool.clone(), verifier, s3);
        let router = build_router(state);
        Ok(Self {
            pool,
            router,
            encoding_key,
        })
    }

    fn sign_jwt(&self, user_id: Uuid, ttl_secs: i64) -> TestResult<String> {
        let exp_i64 = OffsetDateTime::now_utc().unix_timestamp() + ttl_secs;
        let exp = u64::try_from(exp_i64.max(0))?;
        let claims = TestClaims {
            sub: user_id.to_string(),
            iss: TEST_ISSUER.to_owned(),
            aud: TEST_AUDIENCE.to_owned(),
            exp,
        };
        let token = encode(&Header::new(Algorithm::EdDSA), &claims, &self.encoding_key)?;
        Ok(token)
    }

    async fn seed_user(&self, label: &str) -> TestResult<Uuid> {
        let id = Uuid::now_v7();
        let email = format!("{label}-{id}@example.test");
        sqlx::query(
            "INSERT INTO users (id, email, display_name, default_ccy) VALUES ($1, $2, $3, 'USD')",
        )
        .bind(id)
        .bind(email)
        .bind(label)
        .execute(&self.pool)
        .await?;
        Ok(id)
    }

    async fn send_json(
        &self,
        method: Method,
        uri: &str,
        token: Option<&str>,
        idem_key: Option<Uuid>,
        if_match: Option<&str>,
        body: Option<Value>,
    ) -> TestResult<(StatusCode, axum::http::HeaderMap, Value)> {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(t) = token {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        if let Some(k) = idem_key {
            builder = builder.header("idempotency-key", k.to_string());
        }
        if let Some(im) = if_match {
            builder = builder.header(header::IF_MATCH, im);
        }
        let req_body = match body {
            Some(v) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(serde_json::to_vec(&v)?)
            }
            None => Body::empty(),
        };
        let req = builder.body(req_body)?;
        let resp = self.router.clone().oneshot(req).await?;
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await?;
        let json_val: Value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, headers, json_val))
    }

    async fn cleanup(&self, group_ids: &[Uuid], user_ids: &[Uuid]) {
        for gid in group_ids {
            let _ = sqlx::query("DELETE FROM outbox_events WHERE aggregate_id = $1")
                .bind(gid)
                .execute(&self.pool)
                .await;
            let _ = sqlx::query(
                "DELETE FROM receipts WHERE expense_id IN (SELECT id FROM expenses WHERE group_id = $1)",
            )
            .bind(gid)
            .execute(&self.pool)
            .await;
            let _ = sqlx::query(
                "DELETE FROM ledger_entries WHERE tx_id IN (SELECT id FROM ledger_transactions WHERE group_id = $1)",
            )
            .bind(gid)
            .execute(&self.pool)
            .await;
            let _ = sqlx::query("DELETE FROM ledger_transactions WHERE group_id = $1")
                .bind(gid)
                .execute(&self.pool)
                .await;
            let _ = sqlx::query("DELETE FROM pairwise_balances WHERE group_id = $1")
                .bind(gid)
                .execute(&self.pool)
                .await;
            let _ = sqlx::query("DELETE FROM simplified_debts WHERE group_id = $1")
                .bind(gid)
                .execute(&self.pool)
                .await;
            let _ = sqlx::query("DELETE FROM expenses WHERE group_id = $1")
                .bind(gid)
                .execute(&self.pool)
                .await;
            let _ = sqlx::query("DELETE FROM group_members WHERE group_id = $1")
                .bind(gid)
                .execute(&self.pool)
                .await;
            let _ = sqlx::query("DELETE FROM groups WHERE id = $1")
                .bind(gid)
                .execute(&self.pool)
                .await;
        }
        for uid in user_ids {
            let _ = sqlx::query("DELETE FROM idempotency_keys WHERE user_id = $1")
                .bind(uid)
                .execute(&self.pool)
                .await;
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(uid)
                .execute(&self.pool)
                .await;
        }
    }
}

async fn create_group_with_members(
    h: &TestHarness,
    admin: Uuid,
    admin_jwt: &str,
    members: &[Uuid],
) -> TestResult<Uuid> {
    let (status, _, body) = h
        .send_json(
            Method::POST,
            "/v1/groups",
            Some(admin_jwt),
            Some(Uuid::now_v7()),
            None,
            Some(json!({ "name": "Stress Group", "default_ccy": "USD" })),
        )
        .await?;
    assert_eq!(status, StatusCode::CREATED);
    let gid_str = body
        .get("group_id")
        .and_then(Value::as_str)
        .ok_or("missing group_id")?;
    let gid = Uuid::parse_str(gid_str)?;
    let _ = admin;

    for &m in members {
        let (st, _, _) = h
            .send_json(
                Method::POST,
                &format!("/v1/groups/{gid}/members"),
                Some(admin_jwt),
                Some(Uuid::now_v7()),
                None,
                Some(json!({ "user_id": m })),
            )
            .await?;
        assert_eq!(st, StatusCode::CREATED);
    }
    Ok(gid)
}

#[tokio::test]
async fn fifty_concurrent_group_expenses_have_zero_deadlocks_and_conserve_balances() -> TestResult {
    let h = TestHarness::new(30).await?;
    let mut users = Vec::with_capacity(4);
    let mut tokens = Vec::with_capacity(4);
    for i in 0..4 {
        let u = h.seed_user(&format!("conc-u{i}")).await?;
        let t = h.sign_jwt(u, 900)?;
        users.push(u);
        tokens.push(t);
    }

    let gid = create_group_with_members(&h, users[0], &tokens[0], &users[1..]).await?;

    let outcome: TestResult = async {
        let mut handles = Vec::with_capacity(50);
        for task_idx in 0..50usize {
            let router = h.router.clone();
            let payer = users[task_idx % 4];
            let token = tokens[task_idx % 4].clone();
            // Vary participant ordering across concurrent tasks to maximize lock-order pressure.
            let mut participants = users.clone();
            participants.rotate_left(task_idx % 4);
            let total_minor = 10_000i64 + i64::try_from(task_idx * 100)?;
            let payload = json!({
                "group_id": gid,
                "description": format!("Concurrent expense #{task_idx}"),
                "total_minor": total_minor,
                "currency_code": "USD",
                "minor_exponent": 2,
                "split_type": "EQUAL",
                "payers": [{ "user_id": payer, "paid_minor": total_minor }],
                "participants": participants.iter().map(|u| json!({ "user_id": u, "weight": 1 })).collect::<Vec<_>>(),
            });
            let body_bytes = serde_json::to_vec(&payload)?;
            let idem = Uuid::now_v7();

            handles.push(tokio::spawn(async move {
                let req = Request::builder()
                    .method(Method::POST)
                    .uri("/v1/expenses")
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header("idempotency-key", idem.to_string())
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body_bytes))?;
                let resp = router.oneshot(req).await?;
                Ok::<StatusCode, Box<dyn std::error::Error + Send + Sync>>(resp.status())
            }));
        }

        let mut created_count = 0usize;
        for handle in handles {
            let status = handle.await??;
            assert_eq!(status, StatusCode::CREATED, "unexpected status under concurrency");
            created_count += 1;
        }
        assert_eq!(created_count, 50);

        let expense_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM expenses WHERE group_id = $1")
                .bind(gid)
                .fetch_one(&h.pool)
                .await?;
        let outbox_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM outbox_events WHERE aggregate_id = $1")
                .bind(gid)
                .fetch_one(&h.pool)
                .await?;
        let ledger_sum: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(le.amount_minor), 0)::BIGINT
             FROM ledger_entries le
             JOIN ledger_transactions lt ON lt.id = le.tx_id
             WHERE lt.group_id = $1",
        )
        .bind(gid)
        .fetch_one(&h.pool)
        .await?;
        let ledger_version: i64 =
            sqlx::query_scalar("SELECT ledger_version FROM groups WHERE id = $1")
                .bind(gid)
                .fetch_one(&h.pool)
                .await?;

        assert_eq!(expense_count, 50);
        assert_eq!(outbox_count, 50);
        assert_eq!(ledger_sum, 0);
        assert_eq!(ledger_version, 50);

        // Cross-check pairwise_balances sum matches exact ledger_entries sum per user.
        let ledger_rows: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT le.user_id, SUM(le.amount_minor)::BIGINT
             FROM ledger_entries le
             JOIN ledger_transactions lt ON lt.id = le.tx_id
             WHERE lt.group_id = $1
             GROUP BY le.user_id",
        )
        .bind(gid)
        .fetch_all(&h.pool)
        .await?;
        let pairwise_rows: Vec<(Uuid, Uuid, i64)> = sqlx::query_as(
            "SELECT user_a, user_b, net_minor FROM pairwise_balances WHERE group_id = $1",
        )
        .bind(gid)
        .fetch_all(&h.pool)
        .await?;
        let mut from_pairwise: BTreeMap<Uuid, i64> = BTreeMap::new();
        for (ua, ub, net) in pairwise_rows {
            *from_pairwise.entry(ua).or_insert(0) += net;
            *from_pairwise.entry(ub).or_insert(0) -= net;
        }
        for (u, expected) in ledger_rows {
            assert_eq!(from_pairwise.get(&u).copied().unwrap_or(0), expected);
        }

        println!(
            "PASS: 50 concurrent overlapping expenses -> 0 deadlocks (40P01), \
             50 outbox events, ledger_version=50, exact zero-sum & pairwise parity"
        );
        Ok(())
    }
    .await;

    h.cleanup(&[gid], &users).await;
    outcome
}

#[tokio::test]
async fn bola_rls_auth_idempotency_and_occ_invariants() -> TestResult {
    let h = TestHarness::new(10).await?;
    let alice = h.seed_user("alice-api").await?;
    let bob = h.seed_user("bob-api").await?;
    let eve_outsider = h.seed_user("eve-outsider").await?;
    let alice_jwt = h.sign_jwt(alice, 900)?;
    let bob_jwt = h.sign_jwt(bob, 900)?;
    let eve_jwt = h.sign_jwt(eve_outsider, 900)?;
    let expired_jwt = h.sign_jwt(alice, -60)?;

    let gid = create_group_with_members(&h, alice, &alice_jwt, &[bob]).await?;

    let outcome: TestResult = async {
        // 0. Health probes, Prometheus /metrics RED histograms, and fail-closed /v1/dev/session
        let (st, _, _) = h
            .send_json(Method::GET, "/healthz", None, None, None, None)
            .await?;
        assert_eq!(st, StatusCode::OK);
        let (st, _, _) = h
            .send_json(Method::GET, "/readyz", None, None, None, None)
            .await?;
        assert_eq!(st, StatusCode::OK);
        let metrics_resp = h
            .router
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/metrics")
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(metrics_resp.status(), StatusCode::OK);
        let metrics_body = String::from_utf8(
            to_bytes(metrics_resp.into_body(), 1024 * 1024)
                .await?
                .to_vec(),
        )?;
        assert!(metrics_body.contains("http_requests_total"));
        assert!(metrics_body.contains("http_request_duration_seconds_bucket"));
        assert!(metrics_body.contains("http_request_duration_seconds_sum"));
        let (st_dev, _, _) = h
            .send_json(
                Method::POST,
                "/v1/dev/session",
                None,
                None,
                None,
                Some(json!({ "email": "attacker@evil.test", "display_name": "Evil" })),
            )
            .await?;
        assert_eq!(st_dev, StatusCode::NOT_FOUND, "dev auth must be fail-closed");

        // 1. Invalid / missing / expired JWT -> 401
        let (st, _, _) = h
            .send_json(
                Method::GET,
                &format!("/v1/groups/{gid}/balances"),
                None,
                None,
                None,
                None,
            )
            .await?;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        let (st, _, _) = h
            .send_json(
                Method::GET,
                &format!("/v1/groups/{gid}/balances"),
                Some(&expired_jwt),
                None,
                None,
                None,
            )
            .await?;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        // 2. Idempotency: create $100 expense, replay same key -> cached 201, alter payload -> 409
        let idem_key = Uuid::now_v7();
        let create_body = json!({
            "group_id": gid,
            "description": "Tokyo Ramen Dinner",
            "total_minor": 10000,
            "currency_code": "USD",
            "minor_exponent": 2,
            "split_type": "EQUAL",
            "payers": [{ "user_id": alice, "paid_minor": 10000 }],
            "participants": [
                { "user_id": alice, "weight": 1 },
                { "user_id": bob, "weight": 1 }
            ]
        });
        let (st1, hdr1, resp1) = h
            .send_json(
                Method::POST,
                "/v1/expenses",
                Some(&alice_jwt),
                Some(idem_key),
                None,
                Some(create_body.clone()),
            )
            .await?;
        assert_eq!(st1, StatusCode::CREATED);
        assert_eq!(
            hdr1.get(header::ETAG).and_then(|v| v.to_str().ok()),
            Some("\"1\"")
        );
        let eid = Uuid::parse_str(
            resp1
                .get("expense_id")
                .and_then(Value::as_str)
                .ok_or("missing expense_id")?,
        )?;

        // Duplicate Idempotency-Key with exact same payload -> cached 201 with same expense_id
        let (st_dup, hdr_dup, resp_dup) = h
            .send_json(
                Method::POST,
                "/v1/expenses",
                Some(&alice_jwt),
                Some(idem_key),
                None,
                Some(create_body.clone()),
            )
            .await?;
        assert_eq!(st_dup, StatusCode::CREATED);
        assert_eq!(
            hdr_dup.get(header::ETAG).and_then(|v| v.to_str().ok()),
            Some("\"1\"")
        );
        assert_eq!(resp_dup.get("expense_id"), resp1.get("expense_id"));

        // Reusing Idempotency-Key with a different valid payload -> 409 IDEMPOTENCY_HASH_MISMATCH
        let mut tampered_body = create_body.clone();
        if let Some(obj) = tampered_body.as_object_mut() {
            obj.insert("total_minor".to_owned(), json!(9999));
            obj.insert(
                "payers".to_owned(),
                json!([{ "user_id": alice, "paid_minor": 9999 }]),
            );
        }
        let (st_mismatch, _, resp_mismatch) = h
            .send_json(
                Method::POST,
                "/v1/expenses",
                Some(&alice_jwt),
                Some(idem_key),
                None,
                Some(tampered_body),
            )
            .await?;
        assert_eq!(st_mismatch, StatusCode::CONFLICT);
        assert_eq!(
            resp_mismatch.get("code").and_then(Value::as_str),
            Some("IDEMPOTENCY_HASH_MISMATCH")
        );

        let exp_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM expenses WHERE group_id = $1")
                .bind(gid)
                .fetch_one(&h.pool)
                .await?;
        assert_eq!(exp_count, 1, "idempotent replay must not duplicate expense");
        println!("PASS: idempotent replay returned cached 201; altered payload returned 409 IDEMPOTENCY_HASH_MISMATCH");

        // 3. BOLA/RLS: non-member Eve gets 403 on every group/expense endpoint
        let (st, _, body) = h
            .send_json(
                Method::GET,
                &format!("/v1/groups/{gid}/balances"),
                Some(&eve_jwt),
                None,
                None,
                None,
            )
            .await?;
        assert_eq!(st, StatusCode::FORBIDDEN);
        assert_eq!(body.get("code").and_then(Value::as_str), Some("NOT_GROUP_MEMBER"));

        let (st, _, _) = h
            .send_json(
                Method::POST,
                "/v1/expenses",
                Some(&eve_jwt),
                Some(Uuid::now_v7()),
                None,
                Some(create_body.clone()),
            )
            .await?;
        assert_eq!(st, StatusCode::FORBIDDEN);

        let (st, _, _) = h
            .send_json(
                Method::PUT,
                &format!("/v1/expenses/{eid}"),
                Some(&eve_jwt),
                Some(Uuid::now_v7()),
                Some("\"1\""),
                Some(create_body.clone()),
            )
            .await?;
        assert_eq!(st, StatusCode::FORBIDDEN);

        let (st, _, _) = h
            .send_json(
                Method::DELETE,
                &format!("/v1/expenses/{eid}"),
                Some(&eve_jwt),
                Some(Uuid::now_v7()),
                Some("\"1\""),
                None,
            )
            .await?;
        assert_eq!(st, StatusCode::FORBIDDEN);

        let (st, _, _) = h
            .send_json(
                Method::POST,
                &format!("/v1/expenses/{eid}/receipts/presign"),
                Some(&eve_jwt),
                None,
                None,
                Some(json!({ "mime_type": "image/jpeg", "size_bytes": 1024 })),
            )
            .await?;
        assert_eq!(st, StatusCode::FORBIDDEN);
        println!("PASS: BOLA/RLS blocked non-member Eve with 403 on balances/POST/PUT/DELETE/presign");

        // 4. OCC: valid PUT bumps version 1 -> 2; stale If-Match: "1" returns RFC-9457 409 VERSION_CONFLICT
        let update_body = json!({
            "group_id": gid,
            "description": "Tokyo Ramen Dinner + Drinks",
            "total_minor": 12000,
            "currency_code": "USD",
            "minor_exponent": 2,
            "split_type": "EQUAL",
            "payers": [{ "user_id": alice, "paid_minor": 12000 }],
            "participants": [
                { "user_id": alice, "weight": 1 },
                { "user_id": bob, "weight": 1 }
            ]
        });
        let (st_upd, hdr_upd, _) = h
            .send_json(
                Method::PUT,
                &format!("/v1/expenses/{eid}"),
                Some(&bob_jwt),
                Some(Uuid::now_v7()),
                Some("\"1\""),
                Some(update_body.clone()),
            )
            .await?;
        assert_eq!(st_upd, StatusCode::OK);
        assert_eq!(
            hdr_upd.get(header::ETAG).and_then(|v| v.to_str().ok()),
            Some("\"2\"")
        );

        let ledger_tx_count_before: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ledger_transactions WHERE expense_id = $1")
                .bind(eid)
                .fetch_one(&h.pool)
                .await?;
        assert_eq!(ledger_tx_count_before, 3); // CREATE + REVERSAL + REVISION

        let (st_occ, hdr_occ, resp_occ) = h
            .send_json(
                Method::PUT,
                &format!("/v1/expenses/{eid}"),
                Some(&alice_jwt),
                Some(Uuid::now_v7()),
                Some("\"1\""),
                Some(update_body),
            )
            .await?;
        assert_eq!(st_occ, StatusCode::CONFLICT);
        assert_eq!(
            hdr_occ.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()),
            Some("application/problem+json")
        );
        assert_eq!(
            resp_occ.get("code").and_then(Value::as_str),
            Some("VERSION_CONFLICT")
        );
        assert_eq!(resp_occ.get("expected_version").and_then(Value::as_i64), Some(1));
        assert_eq!(resp_occ.get("current_version").and_then(Value::as_i64), Some(2));

        let ledger_tx_count_after: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM ledger_transactions WHERE expense_id = $1")
                .bind(eid)
                .fetch_one(&h.pool)
                .await?;
        assert_eq!(ledger_tx_count_after, ledger_tx_count_before);
        println!("PASS: stale If-Match returned RFC-9457 409 VERSION_CONFLICT without mutating ledger");

        // 5. Receipt presign validations + 300s SigV4 PUT URL
        let (st_mime, _, _) = h
            .send_json(
                Method::POST,
                &format!("/v1/expenses/{eid}/receipts/presign"),
                Some(&alice_jwt),
                None,
                None,
                Some(json!({ "mime_type": "application/pdf", "size_bytes": 1024 })),
            )
            .await?;
        assert_eq!(st_mime, StatusCode::UNSUPPORTED_MEDIA_TYPE);

        let (st_size, _, _) = h
            .send_json(
                Method::POST,
                &format!("/v1/expenses/{eid}/receipts/presign"),
                Some(&alice_jwt),
                None,
                None,
                Some(json!({ "mime_type": "image/png", "size_bytes": 10_485_761 })),
            )
            .await?;
        assert_eq!(st_size, StatusCode::PAYLOAD_TOO_LARGE);

        let (st_pre, _, resp_pre) = h
            .send_json(
                Method::POST,
                &format!("/v1/expenses/{eid}/receipts/presign"),
                Some(&alice_jwt),
                None,
                None,
                Some(json!({ "mime_type": "image/webp", "size_bytes": 2048 })),
            )
            .await?;
        assert_eq!(st_pre, StatusCode::OK);
        let url = resp_pre
            .get("upload_url")
            .and_then(Value::as_str)
            .ok_or("missing upload_url")?;
        assert!(url.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
        assert!(url.contains("X-Amz-Expires=300"));
        assert!(url.contains("X-Amz-Signature="));

        // 6. Member cannot leave with non-zero balance (Bob owes $60.00)
        let (st_leave, _, resp_leave) = h
            .send_json(
                Method::DELETE,
                &format!("/v1/groups/{gid}/members/{bob}"),
                Some(&bob_jwt),
                None,
                None,
                None,
            )
            .await?;
        assert_eq!(st_leave, StatusCode::CONFLICT);
        assert_eq!(
            resp_leave.get("code").and_then(Value::as_str),
            Some("NON_ZERO_BALANCE_CANNOT_LEAVE")
        );

        // 7. Settlement brings Bob's balance to 0, then leave succeeds (204)
        let (st_settle, _, _) = h
            .send_json(
                Method::POST,
                "/v1/settlements",
                Some(&bob_jwt),
                Some(Uuid::now_v7()),
                None,
                Some(json!({
                    "group_id": gid,
                    "from_user_id": bob,
                    "to_user_id": alice,
                    "amount_minor": 6000,
                    "currency_code": "USD",
                    "minor_exponent": 2
                })),
            )
            .await?;
        assert_eq!(st_settle, StatusCode::CREATED);

        let (st_bal, hdr_bal, resp_bal) = h
            .send_json(
                Method::GET,
                &format!("/v1/groups/{gid}/balances"),
                Some(&alice_jwt),
                None,
                None,
                None,
            )
            .await?;
        assert_eq!(st_bal, StatusCode::OK);
        assert_eq!(resp_bal.get("currencies").and_then(Value::as_array).map(Vec::len), Some(0));

        // ETag / If-None-Match -> 304 Not Modified
        let bal_etag = hdr_bal
            .get(header::ETAG)
            .and_then(|v| v.to_str().ok())
            .ok_or("missing balance ETag")?;
        let req_304 = Request::builder()
            .method(Method::GET)
            .uri(format!("/v1/groups/{gid}/balances"))
            .header(header::AUTHORIZATION, format!("Bearer {alice_jwt}"))
            .header(header::IF_NONE_MATCH, bal_etag)
            .body(Body::empty())?;
        let resp_304 = h.router.clone().oneshot(req_304).await?;
        assert_eq!(resp_304.status(), StatusCode::NOT_MODIFIED);

        // Sync delta returns our group and expense for Alice
        let (st_sync, _, resp_sync) = h
            .send_json(
                Method::GET,
                "/v1/sync/delta?cursor=0",
                Some(&alice_jwt),
                None,
                None,
                None,
            )
            .await?;
        assert_eq!(st_sync, StatusCode::OK);
        assert!(
            resp_sync
                .get("groups")
                .and_then(Value::as_array)
                .map(|a| !a.is_empty())
                .unwrap_or(false)
        );

        let (st_leave_ok, _, _) = h
            .send_json(
                Method::DELETE,
                &format!("/v1/groups/{gid}/members/{bob}"),
                Some(&bob_jwt),
                None,
                None,
                None,
            )
            .await?;
        assert_eq!(st_leave_ok, StatusCode::NO_CONTENT);

        println!("PASS: receipt presign, settlement zeroing, ETag 304, sync delta, and leave guard all passed");
        Ok(())
    }
    .await;

    h.cleanup(&[gid], &[alice, bob, eve_outsider]).await;
    outcome
}
