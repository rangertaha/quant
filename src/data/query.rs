//! DataFusion over the Parquet catalogue.
//!
//! TEACHES (Rust): DataFusion is a query *engine*, not a store — it reads the
//! same Parquet files the catalogue writes. That is why storage and query are
//! separate concerns here: one SQL surface over data that other tools can also
//! read, with no database server involved.

use datafusion::prelude::{DataFrame, SessionContext};

use crate::core::{Error, Result, Symbol, Timeframe, Venue};
use crate::data::Catalog;

pub struct Query {
    ctx: SessionContext,
}

impl Query {
    /// Register one series as the table `bars`.
    pub async fn open(
        catalog: &Catalog,
        venue: Venue,
        symbol: &Symbol,
        tf: Timeframe,
    ) -> Result<Self> {
        let dir = catalog
            .root()
            .join(venue.as_str())
            .join(symbol.as_str())
            .join(tf.as_str());
        let ctx = SessionContext::new();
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
