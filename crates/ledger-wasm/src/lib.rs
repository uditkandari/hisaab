//! Thin WebAssembly (`wasm-bindgen`) bindings over `ledger-core`.
//!
//! Keeps `crates/ledger-core` 100% pure with zero JavaScript dependencies while
//! exposing identical Hamilton remainder splitting and debt simplification math
//! to browser clients.

#![forbid(unsafe_code)]
#![deny(clippy::float_arithmetic, clippy::unwrap_used, clippy::expect_used)]

use ledger_core::{SolverAlgorithm, UserId, allocate_hamilton_weighted, simplify_debts};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wasm_bindgen::prelude::*;

#[derive(Debug, Deserialize)]
struct WeightInput {
    user_id: String,
    weight: u64,
}

#[derive(Debug, Serialize)]
struct ShareOutput {
    user_id: String,
    share_minor: i64,
}

#[derive(Debug, Deserialize)]
struct BalanceInput {
    user_id: String,
    net_minor: i64,
}

#[derive(Debug, Serialize)]
struct TransferOutput {
    from_user_id: String,
    to_user_id: String,
    amount_minor: i64,
}

#[derive(Debug, Serialize)]
struct SimplifyOutput {
    algorithm_used: &'static str,
    transfers: Vec<TransferOutput>,
}

fn parse_user_id(raw: &str) -> Result<UserId, JsValue> {
    Uuid::parse_str(raw)
        .map(UserId)
        .map_err(|e| JsValue::from_str(&format!("invalid user_id UUID: {e}")))
}

/// Computes deterministic Hamilton weighted split shares in exact minor units.
///
/// `weights_json` format: `[{ "user_id": "<uuid>", "weight": 1 }, ...]`
/// Returns JSON: `[{ "user_id": "<uuid>", "share_minor": 3334 }, ...]`
#[wasm_bindgen]
pub fn preview_hamilton_split(total_minor: i64, weights_json: &str) -> Result<String, JsValue> {
    let inputs: Vec<WeightInput> = serde_json::from_str(weights_json)
        .map_err(|e| JsValue::from_str(&format!("invalid weights_json: {e}")))?;
    let mut weights = Vec::with_capacity(inputs.len());
    for item in inputs {
        weights.push((parse_user_id(&item.user_id)?, item.weight));
    }
    let shares = allocate_hamilton_weighted(total_minor, &weights)
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
    let output: Vec<ShareOutput> = shares
        .into_iter()
        .map(|(u, share_minor)| ShareOutput {
            user_id: u.0.to_string(),
            share_minor,
        })
        .collect();
    serde_json::to_string(&output)
        .map_err(|e| JsValue::from_str(&format!("serialization failed: {e}")))
}

/// Computes simplified transfers using `ledger_core::simplify_debts` (Exact DP
/// for `N <= 20`, Two-Heap Greedy for `N > 20`).
#[wasm_bindgen]
pub fn preview_simplify_debts(balances_json: &str) -> Result<String, JsValue> {
    let inputs: Vec<BalanceInput> = serde_json::from_str(balances_json)
        .map_err(|e| JsValue::from_str(&format!("invalid balances_json: {e}")))?;
    let mut balances = Vec::with_capacity(inputs.len());
    for item in inputs {
        balances.push((parse_user_id(&item.user_id)?, item.net_minor));
    }
    let result = simplify_debts(&balances).map_err(|e| JsValue::from_str(&e.to_string()))?;
    let algorithm_used = match result.algorithm {
        SolverAlgorithm::ExactBitmaskDp => "EXACT_BITMASK_DP",
        SolverAlgorithm::TwoHeapGreedy => "TWO_HEAP_GREEDY",
    };
    let output = SimplifyOutput {
        algorithm_used,
        transfers: result
            .transfers
            .into_iter()
            .map(|t| TransferOutput {
                from_user_id: t.from.0.to_string(),
                to_user_id: t.to.0.to_string(),
                amount_minor: t.amount_minor,
            })
            .collect(),
    };
    serde_json::to_string(&output)
        .map_err(|e| JsValue::from_str(&format!("serialization failed: {e}")))
}
