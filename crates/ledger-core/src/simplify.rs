//! Hybrid debt simplification engine: Exact `O(N * 2^N)` Element-Removal
//! Bitmask DP for `N_nonzero <= 20` and `O(N log N)` Two-Heap Greedy for `N_nonzero > 20`.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap};

use crate::ledger::{LedgerError, UserId};

pub const EXACT_DP_THRESHOLD: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    pub from: UserId,      // Debtor paying money
    pub to: UserId,        // Creditor receiving money
    pub amount_minor: i64, // Strictly > 0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SolverAlgorithm {
    ExactBitmaskDp,
    TwoHeapGreedy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimplificationResult {
    pub algorithm: SolverAlgorithm,
    pub transfers: Vec<Transfer>,
}

/// Canonical entry point: dispatches to Exact `O(N * 2^N)` DP for `N <= 20`,
/// and `O(N log N)` Two-Heap Greedy for `N > 20` to prevent exponential CPU DoS.
pub fn simplify_debts(raw_balances: &[(UserId, i64)]) -> Result<SimplificationResult, LedgerError> {
    // Aggregate duplicate UserIds deterministically and drop settled (0-balance) users.
    let mut by_user: BTreeMap<UserId, i64> = BTreeMap::new();
    for &(user_id, bal) in raw_balances {
        let entry = by_user.entry(user_id).or_insert(0);
        *entry = entry.checked_add(bal).ok_or(LedgerError::IntegerOverflow)?;
    }

    let nz: Vec<(UserId, i64)> = by_user.into_iter().filter(|&(_, bal)| bal != 0).collect();

    if nz.is_empty() {
        return Ok(SimplificationResult {
            algorithm: SolverAlgorithm::ExactBitmaskDp,
            transfers: vec![],
        });
    }

    let total: i64 = nz
        .iter()
        .try_fold(0i64, |acc, &(_, b)| acc.checked_add(b))
        .ok_or(LedgerError::IntegerOverflow)?;
    if total != 0 {
        return Err(LedgerError::NonZeroSum {
            residual_minor: total,
        });
    }

    if nz.len() <= EXACT_DP_THRESHOLD {
        Ok(SimplificationResult {
            algorithm: SolverAlgorithm::ExactBitmaskDp,
            transfers: solve_exact_bitmask_dp(&nz)?,
        })
    } else {
        Ok(SimplificationResult {
            algorithm: SolverAlgorithm::TwoHeapGreedy,
            transfers: solve_two_heap_greedy(&nz)?,
        })
    }
}

/// Exact `O(N * 2^N)` Element-Removal Bitmask DP.
///
/// Finds maximum disjoint zero-sum subset count `k_max`, achieving the exact
/// minimum number of transfers `N - k_max`.
fn solve_exact_bitmask_dp(nz: &[(UserId, i64)]) -> Result<Vec<Transfer>, LedgerError> {
    let n = nz.len();
    let size = 1usize << n;
    let mut subset_sum = vec![0i64; size];
    let mut dp = vec![0u8; size];
    let mut parent_bit = vec![0u8; size];

    for mask in 1..size {
        let lsb = mask & mask.wrapping_neg();
        let i0 = lsb.trailing_zeros() as usize;
        subset_sum[mask] = subset_sum[mask ^ lsb]
            .checked_add(nz[i0].1)
            .ok_or(LedgerError::IntegerOverflow)?;

        let mut best: u8 = 0;
        let mut best_i: u8 = u8::try_from(i0).map_err(|_| LedgerError::IntegerOverflow)?;
        let mut m = mask;
        while m != 0 {
            let b = m & m.wrapping_neg();
            let idx = b.trailing_zeros() as usize;
            let cand = dp[mask ^ b];
            if cand >= best {
                best = cand;
                best_i = u8::try_from(idx).map_err(|_| LedgerError::IntegerOverflow)?;
            }
            m ^= b;
        }
        dp[mask] = best
            .checked_add(u8::from(subset_sum[mask] == 0))
            .ok_or(LedgerError::IntegerOverflow)?;
        parent_bit[mask] = best_i;
    }

    // Reconstruct canonical element order and slice into minimal zero-sum subsets.
    let mut order = Vec::with_capacity(n);
    let mut cur = size - 1;
    while cur != 0 {
        let idx = usize::from(parent_bit[cur]);
        order.push(idx);
        cur ^= 1usize << idx;
    }
    order.reverse();

    let mut transfers = Vec::with_capacity(n);
    let mut current_subset = Vec::new();
    let mut running: i64 = 0;
    for idx in order {
        current_subset.push(nz[idx]);
        running = running
            .checked_add(nz[idx].1)
            .ok_or(LedgerError::IntegerOverflow)?;
        if running == 0 {
            // Within an irreducible zero-sum subset of size m, greedy yields exact m - 1 edges.
            transfers.extend(solve_two_heap_greedy(&current_subset)?);
            current_subset.clear();
        }
    }
    transfers.sort_by(|a, b| a.from.cmp(&b.from).then_with(|| a.to.cmp(&b.to)));
    Ok(transfers)
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
struct HeapNode {
    magnitude: i64, // Strictly > 0
    user_id: UserId,
}

// Max-heap on magnitude; deterministic tie-breaker: smaller UserId popped first.
impl Ord for HeapNode {
    fn cmp(&self, other: &Self) -> Ordering {
        self.magnitude
            .cmp(&other.magnitude)
            .then_with(|| other.user_id.cmp(&self.user_id))
    }
}

impl PartialOrd for HeapNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// `O(N log N)` Two-Heap Greedy Solver — guaranteed `<= N - 1` transfers.
fn solve_two_heap_greedy(nz: &[(UserId, i64)]) -> Result<Vec<Transfer>, LedgerError> {
    let mut creditors = BinaryHeap::new();
    let mut debtors = BinaryHeap::new();
    for &(user_id, bal) in nz {
        if bal > 0 {
            creditors.push(HeapNode {
                magnitude: bal,
                user_id,
            });
        } else if bal < 0 {
            let magnitude = bal.checked_neg().ok_or(LedgerError::IntegerOverflow)?;
            debtors.push(HeapNode { magnitude, user_id });
        }
    }

    let mut transfers = Vec::with_capacity(nz.len());
    while let (Some(c), Some(d)) = (creditors.pop(), debtors.pop()) {
        let pay = c.magnitude.min(d.magnitude);
        transfers.push(Transfer {
            from: d.user_id,
            to: c.user_id,
            amount_minor: pay,
        });
        if c.magnitude > pay {
            let remaining = c
                .magnitude
                .checked_sub(pay)
                .ok_or(LedgerError::IntegerOverflow)?;
            creditors.push(HeapNode {
                magnitude: remaining,
                user_id: c.user_id,
            });
        }
        if d.magnitude > pay {
            let remaining = d
                .magnitude
                .checked_sub(pay)
                .ok_or(LedgerError::IntegerOverflow)?;
            debtors.push(HeapNode {
                magnitude: remaining,
                user_id: d.user_id,
            });
        }
    }
    Ok(transfers)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use uuid::Uuid;

    use super::*;

    fn uid(n: u128) -> UserId {
        UserId(Uuid::from_u128(n))
    }

    fn assert_conserves_net_balances(
        balances: &[(UserId, i64)],
        transfers: &[Transfer],
    ) -> Result<(), LedgerError> {
        let mut expected: BTreeMap<UserId, i64> = BTreeMap::new();
        for &(u, b) in balances {
            let entry = expected.entry(u).or_insert(0);
            *entry = entry.checked_add(b).ok_or(LedgerError::IntegerOverflow)?;
        }

        let mut actual: BTreeMap<UserId, i64> = BTreeMap::new();
        for t in transfers {
            assert!(t.amount_minor > 0, "transfer amount must be positive");
            assert_ne!(t.from, t.to, "self-transfer forbidden");
            // Paying reduces debt (increases debtor's settled contribution)
            let from_entry = actual.entry(t.from).or_insert(0);
            *from_entry = from_entry
                .checked_sub(t.amount_minor)
                .ok_or(LedgerError::IntegerOverflow)?;
            let to_entry = actual.entry(t.to).or_insert(0);
            *to_entry = to_entry
                .checked_add(t.amount_minor)
                .ok_or(LedgerError::IntegerOverflow)?;
        }

        let all_users: Vec<UserId> = expected.keys().copied().collect();
        for u in all_users {
            assert_eq!(
                actual.get(&u).copied().unwrap_or(0),
                expected.get(&u).copied().unwrap_or(0),
                "net balance mismatch for {u:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn verified_six_user_counterexample_dp_four_vs_greedy_five() -> Result<(), LedgerError> {
        let balances = [
            (uid(1), -10_000), // Alice
            (uid(2), -6_000),  // Bob
            (uid(3), -5_000),  // Cara
            (uid(4), 7_000),   // Dave
            (uid(5), 3_000),   // Eve
            (uid(6), 11_000),  // Frank
        ];

        let exact = simplify_debts(&balances)?;
        assert_eq!(exact.algorithm, SolverAlgorithm::ExactBitmaskDp);
        assert_eq!(exact.transfers.len(), 4);
        assert_conserves_net_balances(&balances, &exact.transfers)?;

        let greedy = solve_two_heap_greedy(&balances)?;
        assert_eq!(greedy.len(), 5);
        assert_conserves_net_balances(&balances, &greedy)?;

        // Shuffling input order must yield identical deterministic output.
        let shuffled = [
            balances[5],
            balances[2],
            balances[0],
            balances[4],
            balances[1],
            balances[3],
        ];
        assert_eq!(simplify_debts(&shuffled)?, exact);
        Ok(())
    }

    #[test]
    fn empty_and_all_zero_balances_produce_no_transfers() -> Result<(), LedgerError> {
        let empty = simplify_debts(&[])?;
        assert_eq!(empty.algorithm, SolverAlgorithm::ExactBitmaskDp);
        assert!(empty.transfers.is_empty());

        let zeros = simplify_debts(&[(uid(1), 0), (uid(2), 0)])?;
        assert_eq!(zeros.algorithm, SolverAlgorithm::ExactBitmaskDp);
        assert!(zeros.transfers.is_empty());
        Ok(())
    }

    #[test]
    fn aggregates_duplicate_users_and_rejects_unbalanced() -> Result<(), LedgerError> {
        let dup = [(uid(1), -3_000), (uid(1), -2_000), (uid(2), 5_000)];
        let res = simplify_debts(&dup)?;
        assert_eq!(res.transfers.len(), 1);
        assert_conserves_net_balances(&dup, &res.transfers)?;

        assert_eq!(
            simplify_debts(&[(uid(1), 100), (uid(2), -90)]),
            Err(LedgerError::NonZeroSum { residual_minor: 10 })
        );
        Ok(())
    }

    #[test]
    fn dispatches_greedy_above_threshold_and_dp_at_threshold() -> Result<(), LedgerError> {
        // Exactly N = 20 -> ExactBitmaskDp (10 matched pairs -> exactly 10 transfers!)
        let mut at_threshold = Vec::with_capacity(20);
        for i in 1u128..=10 {
            let amt = i64::try_from(i * 100).map_err(|_| LedgerError::IntegerOverflow)?;
            at_threshold.push((uid(i * 2 - 1), amt));
            at_threshold.push((uid(i * 2), -amt));
        }
        let dp_res = simplify_debts(&at_threshold)?;
        assert_eq!(dp_res.algorithm, SolverAlgorithm::ExactBitmaskDp);
        assert_eq!(dp_res.transfers.len(), 10);
        assert_conserves_net_balances(&at_threshold, &dp_res.transfers)?;

        // N = 26 (> 20) -> TwoHeapGreedy
        let mut above_threshold = Vec::with_capacity(26);
        for i in 1u128..=13 {
            let amt = i64::try_from(i * 100).map_err(|_| LedgerError::IntegerOverflow)?;
            above_threshold.push((uid(i * 2 - 1), amt));
            above_threshold.push((uid(i * 2), -amt));
        }
        let greedy_res = simplify_debts(&above_threshold)?;
        assert_eq!(greedy_res.algorithm, SolverAlgorithm::TwoHeapGreedy);
        assert!(greedy_res.transfers.len() <= 25);
        assert_conserves_net_balances(&above_threshold, &greedy_res.transfers)?;
        Ok(())
    }

    #[test]
    fn handles_i64_min_without_panic() {
        let balances = [(uid(1), i64::MIN), (uid(2), i64::MAX), (uid(3), 1)];
        assert_eq!(simplify_debts(&balances), Err(LedgerError::IntegerOverflow));
    }
}
