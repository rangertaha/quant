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
}
