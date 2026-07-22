//! DataFusion over the Parquet catalogue.
//!
//! TEACHES (Rust): DataFusion is a query *engine*, not a store — it reads the
//! same Parquet files the catalogue writes. That is why storage and query are
//! separate concerns here: one SQL surface over data that other tools can also
//! read, with no database server involved.

use datafusion::logical_expr::WindowUDF;
use datafusion::prelude::{DataFrame, SessionContext};

use crate::core::{Error, Result, Symbol, Timeframe, Venue};
use crate::data::Catalog;

pub struct Query {
    ctx: SessionContext,
}

impl Query {
    /// Register one series as the table `bars`.
    ///
    /// Reads through the catalogue's object store, so a query works for any
    /// configured backend (local default, S3, GCS): the store is registered on
    /// the `SessionContext` and the series is registered by its object-store URL.
    pub async fn open(
        catalog: &Catalog,
        venue: Venue,
        symbol: &Symbol,
        tf: Timeframe,
    ) -> Result<Self> {
        let url = catalog.series_url(venue, symbol, tf)?;
        let ctx = SessionContext::new();
        register_indicators(&ctx);
        ctx.register_object_store(catalog.base_url(), catalog.store());
        ctx.register_parquet("bars", url.as_str(), Default::default())
            .await
            .map_err(|e| Error::Other(e.into()))?;
        Ok(Query { ctx })
    }

    /// Query over an explicit set of Parquet files.
    pub async fn open_path(dir: &std::path::Path) -> Result<Self> {
        let ctx = SessionContext::new();
        register_indicators(&ctx);
        ctx.register_parquet("bars", dir.to_string_lossy().as_ref(), Default::default())
            .await
            .map_err(|e| Error::Other(e.into()))?;
        Ok(Query { ctx })
    }

    pub async fn sql(&self, sql: &str) -> Result<DataFrame> {
        self.ctx.sql(sql).await.map_err(|e| Error::Other(e.into()))
    }

    /// Print a result set as a table.
    pub async fn show(&self, sql: &str) -> Result<()> {
        self.sql(sql)
            .await?
            .show()
            .await
            .map_err(|e| Error::Other(e.into()))
    }
}

/// Register every indicator as a SQL window function.
///
/// The SAME implementations the live loop uses — see `data::udwf`. Research
/// SQL and the trading loop are therefore the same arithmetic by construction,
/// not by a test that happens to pass today.
fn register_indicators(ctx: &SessionContext) {
    for (name, build) in crate::data::udwf::registry() {
        ctx.register_udwf(WindowUDF::new_from_impl(
            crate::data::udwf::IncrementalUdwf::new(name, build),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Bar, Price, Quantity, Symbol, Timeframe, Venue};
    use crate::data::Catalog;
    use chrono::{TimeZone, Utc};
    use rust_decimal::Decimal;

    fn bars(n: usize) -> Vec<Bar> {
        (0..n)
            .map(|i| {
                let c = 100.0 + (i as f64 / 13.0).sin() * 20.0;
                let p = Price(Decimal::try_from(c).unwrap());
                Bar::new(
                    Venue::Coinbase,
                    Symbol::new("BTC-USD").unwrap(),
                    Timeframe::H1,
                    Utc.timestamp_opt(1_704_117_600 + i as i64 * 3600, 0)
                        .unwrap(),
                    p,
                    p,
                    p,
                    p,
                    Quantity(Decimal::ONE),
                )
            })
            .collect()
    }

    /// **Indicators are callable from SQL, and agree with the live loop.**
    ///
    /// This closes the loop the UDWF wrapper was built for: research queries
    /// and the trading engine run the same code, verified end to end through
    /// DataFusion rather than only at the evaluator.
    #[tokio::test]
    async fn sql_indicators_match_the_incremental_implementation() {
        use crate::data::indicators::{Indicator, Sma};

        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        let series = bars(300);
        cat.write(&series).await.unwrap();

        let q = Query::open(
            &cat,
            Venue::Coinbase,
            &Symbol::new("BTC-USD").unwrap(),
            Timeframe::H1,
        )
        .await
        .unwrap();

        let df = q
            .sql(
                "SELECT ts_open, sma(close, 20) OVER (ORDER BY ts_open) AS s \
                 FROM bars ORDER BY ts_open",
            )
            .await
            .unwrap();
        let batches = df.collect().await.unwrap();

        // The same indicator, driven incrementally.
        let mut sma = Sma::new(20);
        let expected: Vec<Option<f64>> = series
            .iter()
            .map(|b| sma.update(b.close.0.to_string().parse::<f64>().unwrap()))
            .collect();

        let mut got: Vec<Option<f64>> = Vec::new();
        for batch in &batches {
            use arrow::array::{Array, AsArray};
            let column = batch.column_by_name("s").unwrap();
            let col = column.as_primitive::<arrow::datatypes::Float64Type>();
            for i in 0..col.len() {
                got.push(col.is_valid(i).then(|| col.value(i)));
            }
        }

        assert_eq!(got.len(), expected.len());
        for (i, (a, b)) in got.iter().zip(&expected).enumerate() {
            match (a, b) {
                (None, None) => {}
                (Some(x), Some(y)) => {
                    assert!((x - y).abs() < 1e-9, "row {i}: SQL {x} vs incremental {y}")
                }
                _ => panic!("row {i}: null mismatch {a:?} vs {b:?}"),
            }
        }
    }

    /// **`Query::open` resolves over a local `with_storage` catalogue.** The CLI
    /// now builds its catalogue via `[storage]` (`Catalog::with_storage`), so
    /// `bars --sql` must find the parquet without the double-data-dir path a
    /// prefix-rooted local store would have produced. Reading back every written
    /// row proves the URL resolved.
    #[tokio::test]
    async fn query_open_resolves_over_a_local_with_storage_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let storage = crate::data::Storage::local(dir.path()).unwrap();
        let cat = Catalog::with_storage(&storage);
        cat.write(&bars(50)).await.unwrap();

        let q = Query::open(
            &cat,
            Venue::Coinbase,
            &Symbol::new("BTC-USD").unwrap(),
            Timeframe::H1,
        )
        .await
        .unwrap();
        let batches = q
            .sql("SELECT ts_open FROM bars")
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        let rows: usize = batches.iter().map(|b| b.num_rows()).sum();
        assert_eq!(
            rows, 50,
            "all written bars are readable — path resolved once"
        );
    }

    #[tokio::test]
    async fn both_registered_indicators_are_callable_from_sql() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        cat.write(&bars(120)).await.unwrap();
        let q = Query::open(
            &cat,
            Venue::Coinbase,
            &Symbol::new("BTC-USD").unwrap(),
            Timeframe::H1,
        )
        .await
        .unwrap();

        for expr in ["sma(close, 20)", "ema(close, 12)"] {
            let sql = format!("SELECT {expr} OVER (ORDER BY ts_open) AS v FROM bars LIMIT 5");
            assert!(q.sql(&sql).await.is_ok(), "{expr} should be callable");
        }
    }

    /// A period literal from user SQL must never reach `VecDeque::with_capacity`
    /// unbounded: a huge value would abort the process via a failed allocation,
    /// and a negative one would wrap past `usize::MAX.max(1)` into a
    /// `capacity overflow` panic. `partition_evaluator` rejects anything outside
    /// `1..=MAX_INDICATOR_PERIOD` as a clean plan error instead.
    #[tokio::test]
    async fn an_out_of_range_sql_period_is_a_clean_error_not_a_panic() {
        use crate::data::indicators::MAX_INDICATOR_PERIOD;

        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        cat.write(&bars(50)).await.unwrap();
        let q = Query::open(
            &cat,
            Venue::Coinbase,
            &Symbol::new("BTC-USD").unwrap(),
            Timeframe::H1,
        )
        .await
        .unwrap();

        let run = |period: String| {
            let q = &q;
            async move {
                let sql =
                    format!("SELECT sma(close, {period}) OVER (ORDER BY ts_open) AS s FROM bars");
                match q.sql(&sql).await {
                    Ok(df) => df.collect().await.map(|_| ()).map_err(|e| e.to_string()),
                    Err(e) => Err(e.to_string()),
                }
            }
        };

        // Just over the cap and absurdly large: both must error, not abort.
        assert!(
            run(format!("{}", MAX_INDICATOR_PERIOD + 1)).await.is_err(),
            "one past the cap must be rejected"
        );
        assert!(
            run("5000000000".into()).await.is_err(),
            "a giant period must be rejected"
        );
        // At the cap is still allowed.
        assert!(
            run(format!("{MAX_INDICATOR_PERIOD}")).await.is_ok(),
            "exactly the cap is allowed"
        );
        // A negative literal must not panic (it either errors or folds to the
        // default, but never wraps into a capacity-overflow abort).
        let _ = run("-1".into()).await;
    }
}
