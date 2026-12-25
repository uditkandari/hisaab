//! Immutable double-entry financial ledger types and Hamilton split allocator.
//!
//! All monetary values are signed 64-bit integer minor units (`i64`) with
//! overflow-checked arithmetic and `u128` intermediates for proportional division.

use std::collections::BTreeMap;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UserId(pub Uuid);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CurrencyCode(pub [u8; 3]); // e.g., *b"USD", *b"JPY", *b"KWD"

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LedgerError {
    #[error("ledger transaction must contain at least one non-zero entry")]
    EmptyEntries,
    #[error("total amount must be strictly positive")]
    ZeroOrNegativeTotal,
    #[error("participant weights must sum to a strictly positive value")]
    InvalidWeightSum,
    #[error("integer overflow in fixed-point monetary calculation")]
    IntegerOverflow,
    #[error("ledger entries do not sum to zero (residual_minor={residual_minor})")]
    NonZeroSum { residual_minor: i64 },
    #[error("payer sum ({paid_sum}) does not match expense total ({total})")]
    PayerShareMismatch { paid_sum: i64, total: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerPosting {
    pub user_id: UserId,
    /// Positive (+): user is owed money (credit); Negative (-): user owes money (debit).
    pub net_minor: i64,
}

/// Type-state guarantee: cannot exist unless non-empty and `SUM(postings.net_minor) == 0`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedLedgerTx {
    currency: CurrencyCode,
    postings: Vec<LedgerPosting>,
}

impl ValidatedLedgerTx {
    pub fn try_new(
        currency: CurrencyCode,
        raw_postings: Vec<LedgerPosting>,
    ) -> Result<Self, LedgerError> {
        // Aggregate by UserId in deterministic BTreeMap order and strip 0-net entries.
        let mut by_user: BTreeMap<UserId, i64> = BTreeMap::new();
        for p in raw_postings {
            let entry = by_user.entry(p.user_id).or_insert(0);
            *entry = entry
                .checked_add(p.net_minor)
                .ok_or(LedgerError::IntegerOverflow)?;
        }

        let postings: Vec<LedgerPosting> = by_user
            .into_iter()
            .filter(|(_, amt)| *amt != 0)
            .map(|(user_id, net_minor)| LedgerPosting { user_id, net_minor })
            .collect();

        if postings.is_empty() {
            return Err(LedgerError::EmptyEntries);
        }

        let mut sum: i64 = 0;
        for p in &postings {
            sum = sum
                .checked_add(p.net_minor)
                .ok_or(LedgerError::IntegerOverflow)?;
        }
        if sum != 0 {
            return Err(LedgerError::NonZeroSum {
                residual_minor: sum,
            });
        }

        Ok(Self { currency, postings })
    }

    pub fn currency(&self) -> CurrencyCode {
        self.currency
    }

    pub fn postings(&self) -> &[LedgerPosting] {
        &self.postings
    }

    /// Produces exact negating compensating transaction for soft-delete or edit reversal.
    pub fn negate(&self) -> Result<Self, LedgerError> {
        let negated = self
            .postings
            .iter()
            .map(|p| {
                Ok(LedgerPosting {
                    user_id: p.user_id,
                    net_minor: p
                        .net_minor
                        .checked_neg()
                        .ok_or(LedgerError::IntegerOverflow)?,
                })
            })
            .collect::<Result<Vec<_>, LedgerError>>()?;
        Self::try_new(self.currency, negated)
    }
}

/// Deterministic Hamilton (Largest Remainder) Weighted Split Allocator.
///
/// Supports EQUAL (all weights=1), SHARES (integer weights), and PERCENTAGE
/// (basis points, sum=10_000). Uses `u128` intermediates to guarantee zero
/// overflow even near `i64::MAX`, with ascending `UserId` lexical tie-breaking.
pub fn allocate_hamilton_weighted(
    total_minor: i64,
    weights: &[(UserId, u64)],
) -> Result<Vec<(UserId, i64)>, LedgerError> {
    if total_minor <= 0 {
        return Err(LedgerError::ZeroOrNegativeTotal);
    }

    let total_weight: u128 = weights
        .iter()
        .try_fold(0u128, |acc, &(_, w)| acc.checked_add(u128::from(w)))
        .ok_or(LedgerError::IntegerOverflow)?;
    if total_weight == 0 {
        return Err(LedgerError::InvalidWeightSum);
    }

    struct ShareRow {
        user_id: UserId,
        base: i64,
        rem: u128,
    }

    let mut rows = Vec::with_capacity(weights.len());
    let mut allocated: i64 = 0;
    let total_128 = u128::try_from(total_minor).map_err(|_| LedgerError::ZeroOrNegativeTotal)?;

    for &(user_id, w) in weights {
        let num = total_128
            .checked_mul(u128::from(w))
            .ok_or(LedgerError::IntegerOverflow)?;
        let base_u128 = num / total_weight;
        let rem = num % total_weight;
        let base = i64::try_from(base_u128).map_err(|_| LedgerError::IntegerOverflow)?;
        allocated = allocated
            .checked_add(base)
            .ok_or(LedgerError::IntegerOverflow)?;
        rows.push(ShareRow { user_id, base, rem });
    }

    let leftover = total_minor
        .checked_sub(allocated)
        .ok_or(LedgerError::IntegerOverflow)?;
    let leftover_usize = usize::try_from(leftover).map_err(|_| LedgerError::IntegerOverflow)?;

    // Sort descending by remainder; break ties deterministically by ascending UserId.
    rows.sort_by(|a, b| b.rem.cmp(&a.rem).then_with(|| a.user_id.cmp(&b.user_id)));
    for row in rows.iter_mut().take(leftover_usize) {
        row.base = row
            .base
            .checked_add(1)
            .ok_or(LedgerError::IntegerOverflow)?;
    }

    // Canonical output ordering by ascending UserId.
    rows.sort_by_key(|r| r.user_id);
    Ok(rows.into_iter().map(|r| (r.user_id, r.base)).collect())
}

/// Builds a `ValidatedLedgerTx` from multi-payer contributions and participant shares.
pub fn build_expense_tx(
    currency: CurrencyCode,
    total_minor: i64,
    payers: &[(UserId, i64)],
    shares: &[(UserId, i64)],
) -> Result<ValidatedLedgerTx, LedgerError> {
    if total_minor <= 0 {
        return Err(LedgerError::ZeroOrNegativeTotal);
    }
    let paid_sum: i64 = payers
        .iter()
        .try_fold(0i64, |acc, &(_, p)| acc.checked_add(p))
        .ok_or(LedgerError::IntegerOverflow)?;
    if paid_sum != total_minor {
        return Err(LedgerError::PayerShareMismatch {
            paid_sum,
            total: total_minor,
        });
    }

    let mut postings = Vec::with_capacity(payers.len() + shares.len());
    for &(user_id, paid) in payers {
        postings.push(LedgerPosting {
            user_id,
            net_minor: paid,
        });
    }
    for &(user_id, share) in shares {
        postings.push(LedgerPosting {
            user_id,
            net_minor: share.checked_neg().ok_or(LedgerError::IntegerOverflow)?,
        });
    }

    ValidatedLedgerTx::try_new(currency, postings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uid(n: u128) -> UserId {
        UserId(Uuid::from_u128(n))
    }

    #[test]
    fn hamilton_hundred_dollars_three_way_equal_split() -> Result<(), LedgerError> {
        let alice = uid(1);
        let bob = uid(2);
        let charlie = uid(3);

        // Input intentionally shuffled to prove ascending UserId tie-breaking.
        let shares = allocate_hamilton_weighted(10_000, &[(charlie, 1), (alice, 1), (bob, 1)])?;
        assert_eq!(shares, vec![(alice, 3334), (bob, 3333), (charlie, 3333)]);
        Ok(())
    }

    #[test]
    fn hamilton_zero_and_three_decimal_currencies() -> Result<(), LedgerError> {
        let a = uid(1);
        let b = uid(2);
        let c = uid(3);

        // JPY (exponent 0): 1000 yen across 3 people
        let jpy = allocate_hamilton_weighted(1_000, &[(a, 1), (b, 1), (c, 1)])?;
        assert_eq!(jpy, vec![(a, 334), (b, 333), (c, 333)]);

        // KWD (exponent 3): 1000 fils across 3 people
        let kwd = allocate_hamilton_weighted(1_000, &[(a, 1), (b, 1), (c, 1)])?;
        assert_eq!(kwd, vec![(a, 334), (b, 333), (c, 333)]);
        Ok(())
    }

    #[test]
    fn hamilton_weighted_largest_remainder_order() -> Result<(), LedgerError> {
        let a = uid(1);
        let b = uid(2);
        let c = uid(3);

        // Basis points (sum=10_000): 50%, 30%, 20% of 101 minor units
        // exact: 50.5, 30.3, 20.2 -> base: 50, 30, 20 -> leftover 1 goes to 50.5 (a)
        let shares = allocate_hamilton_weighted(101, &[(a, 5000), (b, 3000), (c, 2000)])?;
        assert_eq!(shares, vec![(a, 51), (b, 30), (c, 20)]);
        Ok(())
    }

    #[test]
    fn hamilton_near_i64_max_does_not_overflow() -> Result<(), LedgerError> {
        let a = uid(1);
        let b = uid(2);
        let total = i64::MAX;
        let shares = allocate_hamilton_weighted(total, &[(a, 1), (b, 1)])?;
        let sum = shares
            .iter()
            .try_fold(0i64, |acc, &(_, s)| acc.checked_add(s))
            .ok_or(LedgerError::IntegerOverflow)?;
        assert_eq!(sum, total);
        assert_eq!(shares[0].1, (total / 2) + 1);
        assert_eq!(shares[1].1, total / 2);
        Ok(())
    }

    #[test]
    fn hamilton_rejects_invalid_inputs() {
        let a = uid(1);
        assert_eq!(
            allocate_hamilton_weighted(0, &[(a, 1)]),
            Err(LedgerError::ZeroOrNegativeTotal)
        );
        assert_eq!(
            allocate_hamilton_weighted(-50, &[(a, 1)]),
            Err(LedgerError::ZeroOrNegativeTotal)
        );
        assert_eq!(
            allocate_hamilton_weighted(100, &[]),
            Err(LedgerError::InvalidWeightSum)
        );
        assert_eq!(
            allocate_hamilton_weighted(100, &[(a, 0)]),
            Err(LedgerError::InvalidWeightSum)
        );
    }

    #[test]
    fn validated_tx_invariants_and_negation() -> Result<(), LedgerError> {
        let usd = CurrencyCode(*b"USD");
        let a = uid(1);
        let b = uid(2);
        let c = uid(3);

        assert_eq!(
            ValidatedLedgerTx::try_new(usd, vec![]),
            Err(LedgerError::EmptyEntries)
        );
        assert_eq!(
            ValidatedLedgerTx::try_new(
                usd,
                vec![LedgerPosting {
                    user_id: a,
                    net_minor: 500
                }]
            ),
            Err(LedgerError::NonZeroSum {
                residual_minor: 500
            })
        );

        let tx = build_expense_tx(
            usd,
            10_000,
            &[(a, 7_000), (b, 3_000)],
            &allocate_hamilton_weighted(10_000, &[(a, 1), (b, 1), (c, 1)])?,
        )?;
        assert_eq!(tx.currency(), usd);
        assert_eq!(
            tx.postings(),
            &[
                LedgerPosting {
                    user_id: a,
                    net_minor: 3_666
                },
                LedgerPosting {
                    user_id: b,
                    net_minor: -333
                },
                LedgerPosting {
                    user_id: c,
                    net_minor: -3_333
                },
            ]
        );

        let rev = tx.negate()?;
        assert_eq!(rev.negate()?, tx);

        // Negating i64::MIN must return IntegerOverflow, never panic.
        let overflow_tx = ValidatedLedgerTx::try_new(
            usd,
            vec![
                LedgerPosting {
                    user_id: a,
                    net_minor: i64::MIN,
                },
                LedgerPosting {
                    user_id: b,
                    net_minor: i64::MAX,
                },
                LedgerPosting {
                    user_id: c,
                    net_minor: 1,
                },
            ],
        )?;
        assert_eq!(overflow_tx.negate(), Err(LedgerError::IntegerOverflow));
        Ok(())
    }

    #[test]
    fn build_expense_tx_rejects_payer_mismatch() {
        let usd = CurrencyCode(*b"USD");
        let a = uid(1);
        let b = uid(2);
        let err = build_expense_tx(usd, 10_000, &[(a, 9_999)], &[(a, 5_000), (b, 5_000)]);
        assert_eq!(
            err,
            Err(LedgerError::PayerShareMismatch {
                paid_sum: 9_999,
                total: 10_000,
            })
        );
    }
}
