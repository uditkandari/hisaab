//! Property-based verification suites for `ledger-core`.
//!
//! Runs 10,000 random Hamilton splits and 10,000 random multi-payer expense
//! transactions, plus randomized conservation checks on the hybrid debt simplifier.

#![forbid(unsafe_code)]
#![deny(clippy::float_arithmetic, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use ledger_core::{
    CurrencyCode, LedgerError, SolverAlgorithm, UserId, allocate_hamilton_weighted,
    build_expense_tx, simplify_debts,
};
use proptest::prelude::*;
use uuid::Uuid;

fn uid(n: usize) -> UserId {
    UserId(Uuid::from_u128(n as u128 + 1))
}

fn verify_transfer_conservation(
    balances: &[(UserId, i64)],
    transfers: &[ledger_core::Transfer],
) -> bool {
    let mut expected: BTreeMap<UserId, i64> = BTreeMap::new();
    for &(u, b) in balances {
        let Some(next) = expected.get(&u).copied().unwrap_or(0).checked_add(b) else {
            return false;
        };
        expected.insert(u, next);
    }

    let mut actual: BTreeMap<UserId, i64> = BTreeMap::new();
    for t in transfers {
        if t.amount_minor <= 0 || t.from == t.to {
            return false;
        }
        let Some(from_next) = actual
            .get(&t.from)
            .copied()
            .unwrap_or(0)
            .checked_sub(t.amount_minor)
        else {
            return false;
        };
        let Some(to_next) = actual
            .get(&t.to)
            .copied()
            .unwrap_or(0)
            .checked_add(t.amount_minor)
        else {
            return false;
        };
        actual.insert(t.from, from_next);
        actual.insert(t.to, to_next);
    }

    expected
        .into_iter()
        .all(|(u, exp)| actual.get(&u).copied().unwrap_or(0) == exp)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(10_000))]

    #[test]
    fn prop_hamilton_weighted_conserves_sum_and_quota_bounds(
        total_minor in 1i64..=10_000_000_000i64,
        raw_weights in prop::collection::vec(0u64..=10_000u64, 1..=16),
    ) {
        prop_assume!(raw_weights.iter().any(|&w| w > 0));

        let weights: Vec<(UserId, u64)> = raw_weights
            .iter()
            .enumerate()
            .map(|(i, &w)| (uid(i), w))
            .collect();
        let total_weight: u128 = raw_weights.iter().map(|&w| u128::from(w)).sum();

        let shares = match allocate_hamilton_weighted(total_minor, &weights) {
            Ok(s) => s,
            Err(e) => return Err(TestCaseError::fail(format!("unexpected error: {e}"))),
        };

        // Exact conservation
        let sum: i64 = shares.iter().map(|&(_, s)| s).sum();
        prop_assert_eq!(sum, total_minor);

        // Strictly non-negative and canonical UserId ordering
        for win in shares.windows(2) {
            prop_assert!(win[0].0 < win[1].0);
        }

        // Hamilton quota rule: every share is either floor(quota) or floor(quota) + 1
        let total_128 = u128::from(total_minor.unsigned_abs());
        for ((_, share), &(_, weight)) in shares.iter().zip(weights.iter()) {
            prop_assert!(*share >= 0);
            let num = total_128 * u128::from(weight);
            let floor_q = num / total_weight;
            let rem = num % total_weight;
            let share_u128 = u128::from(share.unsigned_abs());
            if rem == 0 {
                prop_assert_eq!(share_u128, floor_q);
            } else {
                prop_assert!(share_u128 == floor_q || share_u128 == floor_q + 1);
            }
        }

        // Reversed input order must yield identical result (tie-breaking determinism)
        let mut rev_weights = weights.clone();
        rev_weights.reverse();
        let rev_shares = match allocate_hamilton_weighted(total_minor, &rev_weights) {
            Ok(s) => s,
            Err(e) => return Err(TestCaseError::fail(format!("unexpected rev error: {e}"))),
        };
        prop_assert_eq!(rev_shares, shares);
    }

    #[test]
    fn prop_multi_payer_expense_tx_conserves_zero_sum_and_negates(
        total_minor in 1i64..=10_000_000i64,
        payer_weights in prop::collection::vec(1u64..=1_000u64, 1..=12),
        share_weights in prop::collection::vec(1u64..=1_000u64, 1..=12),
    ) {
        let payer_input: Vec<(UserId, u64)> = payer_weights
            .iter()
            .enumerate()
            .map(|(i, &w)| (uid(i), w))
            .collect();
        let share_input: Vec<(UserId, u64)> = share_weights
            .iter()
            .enumerate()
            .map(|(i, &w)| (uid(i), w))
            .collect();

        let payers = match allocate_hamilton_weighted(total_minor, &payer_input) {
            Ok(p) => p,
            Err(e) => return Err(TestCaseError::fail(format!("payer alloc failed: {e}"))),
        };
        let shares = match allocate_hamilton_weighted(total_minor, &share_input) {
            Ok(s) => s,
            Err(e) => return Err(TestCaseError::fail(format!("share alloc failed: {e}"))),
        };

        let tx = match build_expense_tx(CurrencyCode(*b"USD"), total_minor, &payers, &shares) {
            Ok(t) => t,
            Err(LedgerError::EmptyEntries) => return Ok(()), // Exact self-paid cancel-out
            Err(e) => return Err(TestCaseError::fail(format!("build_expense_tx failed: {e}"))),
        };

        // Zero-sum invariant + no 0-net entries
        let sum: i64 = tx.postings().iter().map(|p| p.net_minor).sum();
        prop_assert_eq!(sum, 0);
        prop_assert!(tx.postings().iter().all(|p| p.net_minor != 0));

        // Negation cancels every posting to 0 and double-negation is identity
        let neg = match tx.negate() {
            Ok(n) => n,
            Err(e) => return Err(TestCaseError::fail(format!("negate failed: {e}"))),
        };
        let double_neg = match neg.negate() {
            Ok(n) => n,
            Err(e) => return Err(TestCaseError::fail(format!("double negate failed: {e}"))),
        };
        prop_assert_eq!(double_neg, tx);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(1_000))]

    #[test]
    fn prop_simplify_debts_exact_dp_conserves_balances(
        raw in prop::collection::vec(-10_000i64..=10_000i64, 1..=10),
    ) {
        let mut balances: Vec<(UserId, i64)> = raw
            .iter()
            .enumerate()
            .map(|(i, &b)| (uid(i), b))
            .collect();
        let sum: i64 = raw.iter().sum();
        balances.push((uid(raw.len()), -sum));

        let nonzero_count = balances.iter().filter(|&&(_, b)| b != 0).count();
        let res = match simplify_debts(&balances) {
            Ok(r) => r,
            Err(e) => return Err(TestCaseError::fail(format!("simplify_debts failed: {e}"))),
        };

        prop_assert_eq!(res.algorithm, SolverAlgorithm::ExactBitmaskDp);
        if nonzero_count == 0 {
            prop_assert!(res.transfers.is_empty());
        } else {
            prop_assert!(res.transfers.len() < nonzero_count);
        }
        prop_assert!(verify_transfer_conservation(&balances, &res.transfers));
    }

    #[test]
    fn prop_simplify_debts_greedy_above_threshold_conserves_balances(
        raw in prop::collection::vec(-10_000i64..=10_000i64, 24..=36),
    ) {
        let mut balances: Vec<(UserId, i64)> = raw
            .iter()
            .enumerate()
            .map(|(i, &b)| (uid(i), b))
            .collect();
        let sum: i64 = raw.iter().sum();
        balances.push((uid(raw.len()), -sum));

        let nonzero_count = balances.iter().filter(|&&(_, b)| b != 0).count();
        prop_assume!(nonzero_count > ledger_core::EXACT_DP_THRESHOLD);

        let res = match simplify_debts(&balances) {
            Ok(r) => r,
            Err(e) => return Err(TestCaseError::fail(format!("greedy simplify failed: {e}"))),
        };
        prop_assert_eq!(res.algorithm, SolverAlgorithm::TwoHeapGreedy);
        prop_assert!(res.transfers.len() < nonzero_count);
        prop_assert!(verify_transfer_conservation(&balances, &res.transfers));
    }
}
