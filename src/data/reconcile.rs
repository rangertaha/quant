//! Official-candle reconciliation (`DATA.BAR_MISMATCH`).
//!
//! A live session builds bars locally by aggregating ticks ([`super::aggregate`]).
//! The venue also publishes official candles for the same buckets. When a tick
//! is dropped — a websocket gap, a reconnect — the locally-built bar silently
//! disagrees with the venue's, and every downstream decision inherits the
//! error. Reconciliation is the check that surfaces it: pair the two series by
//! bucket and report any OHLC field that diverges beyond a tolerance, plus any
//! bucket present on one side and not the other.
//!
//! Pure and offline — two bar slices in, the discrepancies out — so it is the
//! same check whether run after a paper session or over the catalogue. Volume
//! is deliberately *not* compared: a venue counts trades on a different basis
//! than a tick aggregator, so a volume gap is expected and not a correctness
//! signal. OHLC is what a strategy reads, and what must agree.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;

use crate::core::Bar;

/// Which OHLC field diverged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BarField {
    Open,
    High,
    Low,
    Close,
}

impl BarField {
    pub const fn as_str(self) -> &'static str {
        match self {
            BarField::Open => "open",
            BarField::High => "high",
            BarField::Low => "low",
            BarField::Close => "close",
        }
    }
}

/// Why a bucket did not reconcile.
#[derive(Debug, Clone, PartialEq)]
pub enum MismatchKind {
    /// Built locally, but the venue published no official candle for the bucket.
    MissingOfficial,
    /// The venue published a candle the local series never built — a bucket we
    /// missed entirely (e.g. the feed was down for that interval).
    MissingLocal,
    /// Both sides have the bucket, but an OHLC field diverged past tolerance.
    /// Carries the *worst* field and the size of its divergence.
    FieldDiverged {
        field: BarField,
        local: Decimal,
        official: Decimal,
        bps: f64,
    },
}

/// One reconciliation discrepancy, keyed by the bucket start.
#[derive(Debug, Clone, PartialEq)]
pub struct BarMismatch {
    pub ts_open: DateTime<Utc>,
    pub kind: MismatchKind,
}

/// Reconcile a locally-aggregated series against the venue's official candles.
///
/// Buckets are paired by `ts_open`. A field is a mismatch when its relative
/// deviation exceeds `tolerance_bps` (basis points of the official value). The
/// result is empty when the two series agree; each entry is one bucket, and for
/// a diverged bucket only the single worst field is reported — enough to say
/// "this bar is off" without a row per field. Entries come back in time order.
pub fn reconcile(local: &[Bar], official: &[Bar], tolerance_bps: f64) -> Vec<BarMismatch> {
    let local_by: BTreeMap<DateTime<Utc>, &Bar> = local.iter().map(|b| (b.ts_open, b)).collect();
    let official_by: BTreeMap<DateTime<Utc>, &Bar> =
        official.iter().map(|b| (b.ts_open, b)).collect();

    // Every bucket either side knows about, in time order (BTreeMap keys are
    // already sorted; merge-dedup the two key streams).
    let mut buckets: Vec<DateTime<Utc>> =
        local_by.keys().chain(official_by.keys()).copied().collect();
    buckets.sort_unstable();
    buckets.dedup();

    let mut out = Vec::new();
    for ts in buckets {
        match (local_by.get(&ts), official_by.get(&ts)) {
            (Some(_), None) => out.push(BarMismatch {
                ts_open: ts,
                kind: MismatchKind::MissingOfficial,
            }),
            (None, Some(_)) => out.push(BarMismatch {
                ts_open: ts,
                kind: MismatchKind::MissingLocal,
            }),
            (Some(l), Some(o)) => {
                if let Some(kind) = worst_field(l, o, tolerance_bps) {
                    out.push(BarMismatch { ts_open: ts, kind });
                }
            }
            // A bucket only exists because one of the maps yielded it.
            (None, None) => unreachable!("bucket came from a map key"),
        }
    }
    out
}

/// The worst-diverging OHLC field between two bars, if any exceeds tolerance.
fn worst_field(local: &Bar, official: &Bar, tolerance_bps: f64) -> Option<MismatchKind> {
    let fields = [
        (BarField::Open, local.open.0, official.open.0),
        (BarField::High, local.high.0, official.high.0),
        (BarField::Low, local.low.0, official.low.0),
        (BarField::Close, local.close.0, official.close.0),
    ];

    let mut worst: Option<(BarField, Decimal, Decimal, f64)> = None;
    for (field, l, o) in fields {
        let bps = deviation_bps(l, o);
        if bps <= tolerance_bps {
            continue;
        }
        let beats = worst.map(|(_, _, _, w)| bps > w).unwrap_or(true);
        if beats {
            worst = Some((field, l, o, bps));
        }
    }
    worst.map(
        |(field, local, official, bps)| MismatchKind::FieldDiverged {
            field,
            local,
            official,
            bps,
        },
    )
}

/// Relative deviation of `local` from `official`, in basis points. Zero when
/// equal; infinite when the official value is zero but the local is not (a real
/// disagreement with no scale to measure it against).
fn deviation_bps(local: Decimal, official: Decimal) -> f64 {
    if local == official {
        return 0.0;
    }
    if official.is_zero() {
        return f64::INFINITY;
    }
    let rel = ((local - official) / official).abs();
    rel.to_f64().unwrap_or(f64::INFINITY) * 10_000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Price, Quantity, Symbol, Timeframe, Venue};
    use chrono::TimeZone;

    /// One hour in seconds — buckets are `1h`.
    const H: i64 = 3600;

    fn bar(ts: i64, o: &str, h: &str, l: &str, c: &str) -> Bar {
        Bar::new(
            Venue::Coinbase,
            Symbol::new("BTC-USD").unwrap(),
            Timeframe::H1,
            Utc.timestamp_opt(ts, 0).single().unwrap(),
            Price(o.parse().unwrap()),
            Price(h.parse().unwrap()),
            Price(l.parse().unwrap()),
            Price(c.parse().unwrap()),
            Quantity(Decimal::ONE),
        )
    }

    #[test]
    fn identical_series_reconcile_cleanly() {
        let a = vec![
            bar(0, "100", "110", "95", "105"),
            bar(H, "105", "108", "101", "102"),
        ];
        assert!(reconcile(&a, &a, 10.0).is_empty());
    }

    #[test]
    fn a_field_off_beyond_tolerance_is_flagged() {
        let local = vec![bar(0, "100", "110", "95", "105.5")];
        let official = vec![bar(0, "100", "110", "95", "105")];
        // close: |105.5 - 105| / 105 = 0.4762% ≈ 47.6 bps.
        let out = reconcile(&local, &official, 10.0);
        assert_eq!(out.len(), 1);
        let MismatchKind::FieldDiverged { field, bps, .. } = out[0].kind else {
            panic!("expected a field divergence");
        };
        assert_eq!(field, BarField::Close);
        assert!((bps - 47.62).abs() < 0.1, "≈47.6 bps, got {bps}");
    }

    #[test]
    fn a_small_diff_within_tolerance_is_not_flagged() {
        // close off by 5 bps (100 → 100.05), tolerance 10 bps.
        let local = vec![bar(0, "100", "110", "95", "100.05")];
        let official = vec![bar(0, "100", "110", "95", "100")];
        assert!(reconcile(&local, &official, 10.0).is_empty());
    }

    #[test]
    fn the_worst_field_is_the_one_reported() {
        // high off ~30 bps, close off ~60 bps — the close should win.
        let local = vec![bar(0, "100", "100.30", "95", "100.60")];
        let official = vec![bar(0, "100", "100", "95", "100")];
        let out = reconcile(&local, &official, 10.0);
        assert_eq!(out.len(), 1);
        let MismatchKind::FieldDiverged { field, .. } = out[0].kind else {
            panic!("expected a field divergence");
        };
        assert_eq!(field, BarField::Close, "close diverged more than high");
    }

    #[test]
    fn a_bucket_only_local_is_missing_officially() {
        let local = vec![
            bar(0, "100", "110", "95", "105"),
            bar(H, "1", "1", "1", "1"),
        ];
        let official = vec![bar(0, "100", "110", "95", "105")];
        let out = reconcile(&local, &official, 10.0);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, MismatchKind::MissingOfficial);
        assert_eq!(out[0].ts_open.timestamp(), H);
    }

    #[test]
    fn a_bucket_only_official_is_missing_locally() {
        let local = vec![bar(0, "100", "110", "95", "105")];
        let official = vec![
            bar(0, "100", "110", "95", "105"),
            bar(H, "1", "1", "1", "1"),
        ];
        let out = reconcile(&local, &official, 10.0);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, MismatchKind::MissingLocal);
    }

    #[test]
    fn results_are_in_time_order() {
        let local = vec![
            bar(2 * H, "1", "1", "1", "1"), // only local, latest
            bar(0, "100", "110", "95", "105"),
        ];
        let official = vec![
            bar(0, "100", "110", "95", "105"),
            bar(H, "1", "1", "1", "1"), // only official, middle
        ];
        let out = reconcile(&local, &official, 10.0);
        // Bucket 0 agrees; H missing-local; 2H missing-official — in that order.
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].ts_open.timestamp(), H);
        assert_eq!(out[0].kind, MismatchKind::MissingLocal);
        assert_eq!(out[1].ts_open.timestamp(), 2 * H);
        assert_eq!(out[1].kind, MismatchKind::MissingOfficial);
    }
}
