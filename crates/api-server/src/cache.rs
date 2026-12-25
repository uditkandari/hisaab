//! In-process Singleflight coalescing (`tokio::sync::watch`) and Valkey 8
//! cache-aside helpers guarded by the same atomic Lua CAS script.

use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;

use redis::Script;
use redis::aio::ConnectionManager;
use tokio::sync::{Mutex, watch};
use uuid::Uuid;

pub const DEFAULT_CACHE_TTL_SECS: u64 = 3600;

pub const VALKEY_CAS_LUA: &str = r#"
local payload_key = KEYS[1]
local ver_key = KEYS[2]
local new_ver = tonumber(ARGV[1])
local new_payload = ARGV[2]
local ttl_secs = tonumber(ARGV[3])
local cur_ver = tonumber(redis.call('GET', ver_key))
if cur_ver and cur_ver >= new_ver then
    return 0
end
redis.call('SET', payload_key, new_payload, 'EX', ttl_secs)
redis.call('SET', ver_key, tostring(new_ver), 'EX', ttl_secs)
return 1
"#;

pub fn balance_payload_key(group_id: Uuid) -> String {
    format!("group:bal:{group_id}")
}

pub fn balance_version_key(group_id: Uuid) -> String {
    format!("group:bal:{group_id}:ver")
}

pub async fn get_cached_balances(
    conn: &mut ConnectionManager,
    group_id: Uuid,
) -> Result<Option<String>, redis::RedisError> {
    redis::cmd("GET")
        .arg(balance_payload_key(group_id))
        .query_async(conn)
        .await
}

pub async fn cas_set_cached_balances(
    conn: &mut ConnectionManager,
    group_id: Uuid,
    ledger_version: i64,
    payload_json: &str,
    ttl_secs: u64,
) -> Result<bool, redis::RedisError> {
    let updated: i32 = Script::new(VALKEY_CAS_LUA)
        .key(balance_payload_key(group_id))
        .key(balance_version_key(group_id))
        .arg(ledger_version)
        .arg(payload_json)
        .arg(ttl_secs)
        .invoke_async(conn)
        .await?;
    Ok(updated == 1)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlightRole {
    Leader,
    Follower,
}

type FlightSlot<V> = watch::Sender<Option<Result<V, String>>>;

/// In-process Singleflight coalescer using `tokio::sync::watch`.
///
/// Guarantees that at most ONE concurrent DB miss executes per key per pod
/// while all concurrent callers await and share the leader's result.
pub struct Singleflight<K, V> {
    inflight: Mutex<HashMap<K, FlightSlot<V>>>,
}

impl<K, V> Default for Singleflight<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> Singleflight<K, V> {
    pub fn new() -> Self {
        Self {
            inflight: Mutex::new(HashMap::new()),
        }
    }
}

impl<K, V> Singleflight<K, V>
where
    K: Eq + Hash + Clone,
    V: Clone,
{
    pub async fn execute<F, Fut>(&self, key: K, loader: F) -> Result<(V, FlightRole), String>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<V, String>>,
    {
        let existing_rx = {
            let mut map = self.inflight.lock().await;
            if let Some(tx) = map.get(&key) {
                Some(tx.subscribe())
            } else {
                let (tx, _rx) = watch::channel(None);
                map.insert(key.clone(), tx);
                None
            }
        };

        if let Some(mut rx) = existing_rx {
            loop {
                if let Some(result) = rx.borrow().clone() {
                    return result.map(|v| (v, FlightRole::Follower));
                }
                if rx.changed().await.is_err() {
                    return Err("singleflight leader dropped without sending result".to_owned());
                }
            }
        }

        let result = loader().await;
        let sender = {
            let mut map = self.inflight.lock().await;
            map.remove(&key)
        };
        if let Some(tx) = sender {
            let _ = tx.send(Some(result.clone()));
        }
        result.map(|v| (v, FlightRole::Leader))
    }
}
