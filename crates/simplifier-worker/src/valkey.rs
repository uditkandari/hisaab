//! Valkey 8 Lua compare-and-swap (CAS) cache operations.
//!
//! Uses a dedicated companion version key (`group:bal:{gid}:ver`) so the CAS
//! guard executes in O(1) without Lua JSON parsing and guarantees stale
//! `ledger_version` events never overwrite newer cache entries.

use redis::Script;
use redis::aio::ConnectionManager;
use uuid::Uuid;

use crate::types::WorkerError;

pub const DEFAULT_CACHE_TTL_SECS: u64 = 3600;

/// Atomic Valkey Lua CAS script:
/// - `KEYS[1]`: JSON payload key (`group:bal:{gid}`)
/// - `KEYS[2]`: monotonic version key (`group:bal:{gid}:ver`)
/// - `ARGV[1]`: new `ledger_version` (integer)
/// - `ARGV[2]`: serialized JSON payload
/// - `ARGV[3]`: TTL in seconds
///
/// Returns `1` if updated, `0` if rejected due to equal or newer cached version.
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

/// Atomically updates Valkey only when `ledger_version` strictly exceeds the
/// currently cached version.
pub async fn cas_update_group_balances(
    conn: &mut ConnectionManager,
    group_id: Uuid,
    ledger_version: i64,
    payload_json: &str,
    ttl_secs: u64,
) -> Result<bool, WorkerError> {
    let script = Script::new(VALKEY_CAS_LUA);
    let updated: i32 = script
        .key(balance_payload_key(group_id))
        .key(balance_version_key(group_id))
        .arg(ledger_version)
        .arg(payload_json)
        .arg(ttl_secs)
        .invoke_async(conn)
        .await?;
    Ok(updated == 1)
}

pub async fn get_group_balances_json(
    conn: &mut ConnectionManager,
    group_id: Uuid,
) -> Result<Option<String>, WorkerError> {
    let val: Option<String> = redis::cmd("GET")
        .arg(balance_payload_key(group_id))
        .query_async(conn)
        .await?;
    Ok(val)
}
