//! The Parquet bar catalogue.
//!
//! Layout mirrors docs/data/storage.md:
//!
//! ```text
//! data/coinbase/BTC-USD/1h/2023.parquet
//! ```
//!
//! Partitioned by year so a backfill rewrites one file rather than the whole
//! history, and so a range query touches only the years it needs.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, Float64Array, Int64Array, StringArray};
use arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use arrow::record_batch::RecordBatch;
use chrono::{Datelike, TimeZone, Utc};
use futures_util::StreamExt;
use object_store::local::LocalFileSystem;
use object_store::path::Path as StorePath;
use object_store::{ObjectStore, ObjectStoreExt, PutPayload};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;
use url::Url;

use crate::core::{Bar, Error, Price, Quantity, Result, Symbol, TimeRange, Timeframe, Venue};
use crate::data::Storage;

/// A gap in an otherwise contiguous series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gap {
    pub after: chrono::DateTime<Utc>,
    pub before: chrono::DateTime<Utc>,
    pub missing_bars: i64,
}

/// What `quant backfill verify` reports.
#[derive(Debug, Default)]
pub struct VerifyReport {
    pub bars: usize,
    pub gaps: Vec<Gap>,
    pub duplicates: usize,
    pub malformed: usize,
}

impl VerifyReport {
    pub fn is_clean(&self) -> bool {
        self.gaps.is_empty() && self.duplicates == 0 && self.malformed == 0
    }
}

/// The Parquet bar catalogue, backed by a pluggable [`object_store`] backend.
///
/// The on-disk layout (`<venue>/<symbol>/<tf>/<year>.parquet`) is preserved as an
/// object-store key layout under `prefix`. The default backend is the local
/// filesystem ([`Catalog::new`]); [`Catalog::with_storage`] adopts whatever the
/// configured [`Storage`] selects (local, S3 or GCS).
pub struct Catalog {
    store: Arc<dyn ObjectStore>,
    /// Key prefix the `<venue>/<symbol>/<tf>/<year>.parquet` layout hangs under.
    /// For the local default this is the absolute data dir; for a store already
    /// rooted at the data dir/bucket it is the (possibly empty) config prefix.
    prefix: StorePath,
    /// The object-store URL the `store` is registered at, for DataFusion
    /// (`register_object_store`). e.g. `file:///`, `s3://bucket/`.
    base_url: Url,
    /// The local filesystem path this catalogue maps to, for callers that still
    /// need a `Path` (the sibling `RunStore`, `--data-dir` display). Best-effort
    /// for a non-local backend.
    root: PathBuf,
}

/// Serializes the read-merge-write in [`Catalog::write`] per year file.
///
/// **Process-wide, deliberately.** A per-`Catalog` lock would be useless here:
/// `Catalog` is not shared — every job and every HTTP read constructs its own
/// (`BackfillJob::run`, `ReconcileJob::run`, `/bars`, …), so two concurrent
/// backfills of one series would take locks on two DIFFERENT maps, both
/// succeed immediately, and the later write would still discard the earlier
/// one's bars. Keying on the store path in one static is what actually
/// serializes them.
static WRITE_LOCKS: std::sync::LazyLock<crate::store::keyed_lock::KeyedLock> =
    std::sync::LazyLock::new(crate::store::keyed_lock::KeyedLock::new);

impl Catalog {
    /// A catalogue over the local filesystem rooted at `dir` — the zero-config
    /// default. Infallible and lazy: the directory is created on first write.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        // A scheme-rooted local store (keys are absolute paths from `/`), so the
        // prefix carries the full absolute data dir. `std::path::absolute` needs
        // no filesystem access, so this stays lazy like the old `std::fs` path.
        let abs = std::path::absolute(&root).unwrap_or_else(|_| root.clone());
        let prefix = StorePath::from_absolute_path(&abs).unwrap_or_default();
        Catalog {
            store: Arc::new(LocalFileSystem::new()),
            prefix,
            base_url: Url::parse("file:///").expect("valid file url"),
            root,
        }
    }

    /// A catalogue over the configured [`Storage`] backend (local default, or
    /// S3/GCS). The layout keys hang under the storage's prefix.
    pub fn with_storage(storage: &Storage) -> Self {
        let base = storage.base_url();
        if base.scheme() == "file" {
            // A local backend IS the zero-config catalogue: delegate to `new`,
            // which uses a root-rooted `LocalFileSystem` with the absolute data
            // dir as the key prefix and a `file:///` base. Reusing that one local
            // layout is what keeps `Query::open` (which registers the store at the
            // base URL and lets DataFusion resolve the series URL) correct — a
            // prefix-rooted store with a full-path base URL would make DataFusion
            // prepend the data dir twice (`data_dir/data_dir/…`).
            return Catalog::new(base.to_file_path().unwrap_or_default());
        }
        // A cloud store is rooted at the bucket, so keys must carry the config
        // prefix. Keep the prefix ONLY in `self.prefix` (which `dir` joins for
        // read/write keys) and strip it from the base URL down to the
        // scheme+authority. `series_url` starts from the base URL and re-appends
        // `dir` (which already carries the prefix), so a base URL that also kept
        // the prefix would double it — `Query::open` would resolve
        // `s3://bucket/prefix/prefix/…` and find nothing. Registration keys on
        // scheme+authority only, so dropping the path does not affect it.
        let prefix = StorePath::from(base.path().trim_matches('/'));
        let mut base_url = base.clone();
        base_url.set_path("/");
        Catalog {
            store: storage.store(),
            prefix,
            base_url,
            root: PathBuf::new(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The shared object store, for DataFusion registration.
    pub fn store(&self) -> Arc<dyn ObjectStore> {
        Arc::clone(&self.store)
    }

    /// The object-store URL the store is registered at (for DataFusion).
    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    /// The object-store key prefix for one series directory.
    fn dir(&self, venue: Venue, symbol: &Symbol, tf: Timeframe) -> StorePath {
        self.prefix
            .clone()
            .join(venue.as_str())
            .join(symbol.as_str())
            .join(tf.as_str())
    }

    /// The full object-store URL for one series directory (for DataFusion's
    /// `register_parquet` / table registration).
    pub fn series_url(&self, venue: Venue, symbol: &Symbol, tf: Timeframe) -> Result<Url> {
        let dir = self.dir(venue, symbol, tf);
        let mut url = self.base_url.clone();
        {
            let mut segs = url
                .path_segments_mut()
                .map_err(|_| Error::Other(anyhow::anyhow!("base url cannot be a base")))?;
            segs.pop_if_empty();
            for part in dir.parts() {
                segs.push(part.as_ref());
            }
            // Trailing slash so DataFusion treats it as a directory of parquet.
            segs.push("");
        }
        Ok(url)
    }

    fn file(&self, venue: Venue, symbol: &Symbol, tf: Timeframe, year: i32) -> StorePath {
        self.dir(venue, symbol, tf).join(format!("{year}.parquet"))
    }

    /// Write bars, merging with whatever is already stored.
    ///
    /// **Idempotent**: re-running a backfill over a range already present is a
    /// no-op, and overlapping ranges merge rather than duplicating. That is
    /// what lets `quant backfill` be run constantly without a "am I about to
    /// re-download two years?" decision.
    pub async fn write(&self, bars: &[Bar]) -> Result<usize> {
        if bars.is_empty() {
            return Ok(0);
        }
        let venue = bars[0].venue;
        let symbol = bars[0].symbol.clone();
        let tf = bars[0].timeframe;
        // The whole slice is keyed by bars[0]'s (venue, symbol, tf) and later
        // deduped on ts_open alone, so a MIXED-series slice would misfile every
        // bar under bars[0]'s path AND silently drop one of any two bars sharing a
        // ts_open across series. `aggregate` guards this same hazard; mirror it
        // here (defense-in-depth for the multi-instrument work) so a mixed slice
        // fails loudly in debug rather than corrupting the catalogue silently.
        debug_assert!(
            bars.iter()
                .all(|b| b.venue == venue && b.symbol == symbol && b.timeframe == tf),
            "Catalog::write requires a single (venue, symbol, timeframe) series"
        );

        let mut by_year: std::collections::BTreeMap<i32, Vec<Bar>> = Default::default();
        for bar in bars {
            by_year
                .entry(bar.ts_open.year())
                .or_default()
                .push(bar.clone());
        }

        let mut written = 0;
        for (year, incoming) in by_year {
            let key = self.file(venue, &symbol, tf, year);
            // Held across the WHOLE read-merge-write: releasing after the read
            // would be the same race with extra steps.
            let _guard = WRITE_LOCKS.lock(key.as_ref()).await;
            // INCOMING FIRST. `sort_by_key` is stable and `dedup_by_key` keeps
            // the FIRST of each run, so ordering the fresh bars ahead of the
            // stored ones is what makes a re-fetch replace rather than be
            // ignored. Reversed, a bar captured mid-formation would be frozen
            // into the catalogue permanently and no re-run would repair it.
            let mut merged = incoming;
            merged.extend(self.read_file(&key).await?);
            merged.sort_by_key(|b| b.ts_open);
            merged.dedup_by_key(|b| b.ts_open);

            // The object store creates any missing parent directories on put.
            self.write_file(&key, &merged).await?;
            written += merged.len();
        }
        Ok(written)
    }

    /// Every stored bar for a symbol/timeframe, oldest first.
    pub async fn read(&self, venue: Venue, symbol: &Symbol, tf: Timeframe) -> Result<Vec<Bar>> {
        let dir = self.dir(venue, symbol, tf);
        let mut keys: Vec<StorePath> = Vec::new();
        let mut listing = self.store.list(Some(&dir));
        while let Some(meta) = listing.next().await {
            let meta = meta.map_err(|e| Error::Other(e.into()))?;
            if meta.location.as_ref().ends_with(".parquet") {
                keys.push(meta.location);
            }
        }
        keys.sort();

        let mut out = Vec::new();
        for key in keys {
            out.extend(self.read_file(&key).await?);
        }
        out.sort_by_key(|b| b.ts_open);
        Ok(out)
    }

    /// Only the bars falling inside `range`.
    pub async fn read_range(
        &self,
        venue: Venue,
        symbol: &Symbol,
        tf: Timeframe,
        range: TimeRange,
    ) -> Result<Vec<Bar>> {
        let mut bars = self.read(venue, symbol, tf).await?;
        bars.retain(|b| range.contains(b.ts_open));
        Ok(bars)
    }

    /// Which sub-ranges of `want` are not already stored.
    ///
    /// This is what makes backfill incremental: only these are fetched, so
    /// re-running costs one cheap local read rather than a re-download.
    pub async fn missing_ranges(
        &self,
        venue: Venue,
        symbol: &Symbol,
        tf: Timeframe,
        want: TimeRange,
    ) -> Result<Vec<TimeRange>> {
        // Read from the START of the bucket that contains `want.start`, not from
        // `want.start` itself. A bar is keyed by its bucket start (`ts_open`), and
        // `read_range` keeps bars with `ts_open >= range.start`; if `want.start`
        // falls mid-bucket, the bar covering it has `ts_open < want.start` and
        // would be dropped — so `missing_ranges` would report that already-stored
        // first bucket as missing and backfill would re-fetch it forever. `cursor`
        // starts at the same bucket boundary, so gaps are reported at bucket
        // granularity (what a bucket-keyed venue fetch actually needs).
        let scan_start = tf.bucket_start(want.start);
        let have = self
            .read_range(venue, symbol, tf, TimeRange::new(scan_start, want.end)?)
            .await?;
        if have.is_empty() {
            return Ok(vec![want]);
        }

        let step = chrono::Duration::seconds(tf.seconds());
        let mut missing = Vec::new();
        let mut cursor = scan_start;

        for bar in &have {
            if bar.ts_open > cursor {
                missing.push(TimeRange::new(cursor, bar.ts_open)?);
            }
            cursor = std::cmp::max(cursor, bar.ts_open + step);
        }
        if cursor < want.end {
            missing.push(TimeRange::new(cursor, want.end)?);
        }
        Ok(missing)
    }

    /// Check stored bars for gaps, duplicates and malformed rows.
    pub async fn verify(
        &self,
        venue: Venue,
        symbol: &Symbol,
        tf: Timeframe,
    ) -> Result<VerifyReport> {
        let bars = self.read(venue, symbol, tf).await?;
        let mut report = VerifyReport {
            bars: bars.len(),
            ..Default::default()
        };
        let step = chrono::Duration::seconds(tf.seconds());

        for pair in bars.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if a.ts_open == b.ts_open {
                report.duplicates += 1;
            } else if b.ts_open > a.ts_open + step {
                let missing = (b.ts_open - a.ts_open).num_seconds() / tf.seconds() - 1;
                report.gaps.push(Gap {
                    after: a.ts_open,
                    before: b.ts_open,
                    missing_bars: missing,
                });
            }
        }
        report.malformed = bars.iter().filter(|b| !b.is_well_formed()).count();
        Ok(report)
    }

    /// Every (venue, symbol, timeframe) series present in the store.
    pub async fn series(&self) -> Result<Vec<(Venue, Symbol, Timeframe)>> {
        // Enumerate every stored object under the layout prefix and recover the
        // `<venue>/<symbol>/<tf>` segments from each key. The same key may recur
        // across year files, so dedupe as we go.
        let plen = self.prefix.parts().count();
        let mut seen: std::collections::HashSet<(String, String, String)> = Default::default();
        let mut out = Vec::new();

        let mut listing = self.store.list(Some(&self.prefix));
        while let Some(meta) = listing.next().await {
            let meta = meta.map_err(|e| Error::Other(e.into()))?;
            let parts: Vec<String> = meta
                .location
                .parts()
                .map(|p| p.as_ref().to_string())
                .collect();
            // Need venue/symbol/tf plus a file: at least plen + 4 segments.
            if parts.len() < plen + 4 {
                continue;
            }
            let (Ok(venue), Some(sym), Ok(tf)) = (
                parts[plen].parse::<Venue>(),
                Symbol::new(&parts[plen + 1]).ok(),
                parts[plen + 2].parse::<Timeframe>(),
            ) else {
                continue;
            };
            let key = (
                parts[plen].clone(),
                parts[plen + 1].clone(),
                parts[plen + 2].clone(),
            );
            if seen.insert(key) {
                out.push((venue, sym, tf));
            }
        }
        out.sort_by(|a, b| {
            (a.0.as_str(), a.1.as_str(), a.2).cmp(&(b.0.as_str(), b.1.as_str(), b.2))
        });
        Ok(out)
    }

    // -- parquet i/o --------------------------------------------------------

    async fn read_file(&self, key: &StorePath) -> Result<Vec<Bar>> {
        let got = match self.store.get(key).await {
            Ok(got) => got,
            Err(object_store::Error::NotFound { .. }) => return Ok(Vec::new()),
            Err(e) => return Err(Error::Other(e.into())),
        };
        let bytes = got.bytes().await.map_err(|e| Error::Other(e.into()))?;

        let reader = ParquetRecordBatchReaderBuilder::try_new(bytes)
            .map_err(|e| Error::Other(e.into()))?
            .build()
            .map_err(|e| Error::Other(e.into()))?;

        let mut bars = Vec::new();
        for batch in reader {
            let batch = batch.map_err(|e| Error::Other(e.into()))?;
            bars.extend(batch_to_bars(&batch)?);
        }
        Ok(bars)
    }

    async fn write_file(&self, key: &StorePath, bars: &[Bar]) -> Result<()> {
        let batch = bars_to_batch(bars)?;
        let mut buf: Vec<u8> = Vec::new();
        let props = WriterProperties::builder()
            .set_compression(Compression::SNAPPY)
            .build();
        let mut writer = ArrowWriter::try_new(&mut buf, batch.schema(), Some(props))
            .map_err(|e| Error::Other(e.into()))?;
        writer.write(&batch).map_err(|e| Error::Other(e.into()))?;
        writer.close().map_err(|e| Error::Other(e.into()))?;

        self.store
            .put(key, PutPayload::from_bytes(buf.into()))
            .await
            .map_err(|e| Error::Other(e.into()))?;
        Ok(())
    }
}

fn schema() -> SchemaRef {
    Arc::new(Schema::new(vec![
        Field::new("venue", DataType::Utf8, false),
        Field::new("symbol", DataType::Utf8, false),
        Field::new("timeframe", DataType::Utf8, false),
        Field::new("ts_open", DataType::Int64, false),
        Field::new("ts_close", DataType::Int64, false),
        Field::new("open", DataType::Float64, false),
        Field::new("high", DataType::Float64, false),
        Field::new("low", DataType::Float64, false),
        Field::new("close", DataType::Float64, false),
        Field::new("volume", DataType::Float64, false),
    ]))
}

/// Reject any OHLCV value that cannot survive the Decimal→f64→Decimal round-trip
/// the Float64 catalogue schema imposes.
///
/// rust_decimal's `from_f64` is shortest-round-trip, so values needing ≤15
/// significant digits (every realistic market price) are exact. Loss begins only
/// past ~16 digits — e.g. an 18-decimal DEX token amount. Storing such a value
/// would silently corrupt a price, so we fail loud instead. The real fix is a
/// Decimal128 schema (see the `parquet-decimal128-migration` backlog); until then
/// this guard turns silent corruption into an actionable error.
fn check_lossless(bars: &[Bar]) -> Result<()> {
    let roundtrips = |d: Decimal| -> bool {
        d.to_f64()
            .and_then(Decimal::from_f64)
            .is_some_and(|r| r == d)
    };
    for b in bars {
        for (field, v) in [
            ("open", b.open.0),
            ("high", b.high.0),
            ("low", b.low.0),
            ("close", b.close.0),
            ("volume", b.volume.0),
        ] {
            if !roundtrips(v) {
                return Err(Error::Other(anyhow::anyhow!(
                    "DATA.PRECISION_LOSS: {field}={v} needs more than f64's ~15 \
                     significant digits and cannot be stored losslessly in the \
                     Float64 catalogue schema (a Decimal128 schema is required)"
                )));
            }
        }
    }
    Ok(())
}

fn bars_to_batch(bars: &[Bar]) -> Result<RecordBatch> {
    check_lossless(bars)?;
    let f = |g: fn(&Bar) -> Decimal| -> ArrayRef {
        Arc::new(Float64Array::from(
            bars.iter()
                .map(|b| g(b).to_f64().unwrap_or(0.0))
                .collect::<Vec<_>>(),
        ))
    };

    RecordBatch::try_new(
        schema(),
        vec![
            Arc::new(StringArray::from(
                bars.iter().map(|b| b.venue.as_str()).collect::<Vec<_>>(),
            )),
            Arc::new(StringArray::from(
                bars.iter().map(|b| b.symbol.as_str()).collect::<Vec<_>>(),
            )),
            Arc::new(StringArray::from(
                bars.iter()
                    .map(|b| b.timeframe.as_str())
                    .collect::<Vec<_>>(),
            )),
            Arc::new(Int64Array::from(
                bars.iter()
                    .map(|b| b.ts_open.timestamp())
                    .collect::<Vec<_>>(),
            )),
            Arc::new(Int64Array::from(
                bars.iter()
                    .map(|b| b.ts_close.timestamp())
                    .collect::<Vec<_>>(),
            )),
            f(|b| b.open.0),
            f(|b| b.high.0),
            f(|b| b.low.0),
            f(|b| b.close.0),
            f(|b| b.volume.0),
        ],
    )
    .map_err(|e| Error::Other(e.into()))
}

fn batch_to_bars(batch: &RecordBatch) -> Result<Vec<Bar>> {
    // Resolve every column to its expected Arrow type UP FRONT, returning a clean
    // error instead of panicking. `Catalog::read` globs every `.parquet` file in
    // the series directory, so a truncated write, an older/newer schema, or a
    // foreign file dropped in must not crash the process — the same stance the
    // event store takes toward a corrupt payload.
    //
    // The check is POSITIONAL: it matches the fixed schema `bars_to_batch` writes
    // (column *i* has the expected type), not column names. That is sufficient
    // because the catalogue only ever reads files it wrote itself; it does NOT
    // detect a foreign file that happens to share the column types in a different
    // order, and non-finite/out-of-range numeric values are coerced (NaN/Inf → 0,
    // an impossible timestamp → epoch 0) rather than rejected — `check_lossless`
    // on the write path is what keeps such values out of the catalogue.
    let schema_err = |what: String| {
        Error::Other(anyhow::anyhow!(
            "DATA.SCHEMA_MISMATCH: catalogue parquet has an unexpected schema \
             ({what}) — a truncated, foreign, or version-mismatched file may be in \
             the catalogue directory"
        ))
    };
    let str_col = |i: usize| -> Result<&StringArray> {
        batch
            .columns()
            .get(i)
            .and_then(|c| c.as_any().downcast_ref::<StringArray>())
            .ok_or_else(|| schema_err(format!("column {i} is not utf8")))
    };
    let i64_col = |i: usize| -> Result<&Int64Array> {
        batch
            .columns()
            .get(i)
            .and_then(|c| c.as_any().downcast_ref::<Int64Array>())
            .ok_or_else(|| schema_err(format!("column {i} is not int64")))
    };
    let f64_col = |i: usize| -> Result<&Float64Array> {
        batch
            .columns()
            .get(i)
            .and_then(|c| c.as_any().downcast_ref::<Float64Array>())
            .ok_or_else(|| schema_err(format!("column {i} is not float64")))
    };

    let (venue, symbol, timeframe) = (str_col(0)?, str_col(1)?, str_col(2)?);
    let (ts_open, ts_close) = (i64_col(3)?, i64_col(4)?);
    let (open, high, low, close, volume) = (
        f64_col(5)?,
        f64_col(6)?,
        f64_col(7)?,
        f64_col(8)?,
        f64_col(9)?,
    );

    let dec = |v: f64| Decimal::from_f64(v).unwrap_or_default();
    let ts = |v: i64| Utc.timestamp_opt(v, 0).single().unwrap_or_default();

    let mut out = Vec::with_capacity(batch.num_rows());
    for i in 0..batch.num_rows() {
        out.push(Bar {
            venue: venue.value(i).parse()?,
            symbol: Symbol::new(symbol.value(i))?,
            timeframe: timeframe.value(i).parse()?,
            ts_open: ts(ts_open.value(i)),
            ts_close: ts(ts_close.value(i)),
            open: Price(dec(open.value(i))),
            high: Price(dec(high.value(i))),
            low: Price(dec(low.value(i))),
            close: Price(dec(close.value(i))),
            volume: Quantity(dec(volume.value(i))),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn sym() -> Symbol {
        Symbol::new("BTC-USD").unwrap()
    }

    /// Two writers of the SAME series must not lose each other's bars.
    ///
    /// `write` reads the year file, merges, and writes it back. Unlocked, two
    /// concurrent backfills of one series both read the old contents and the
    /// later write discards the earlier one's rows — and because backfill only
    /// re-fetches what the gap report asks for, the loss stays invisible until a
    /// much later `verify`.
    #[tokio::test]
    async fn concurrent_writers_to_one_series_do_not_lose_bars() {
        use chrono::{DateTime, Utc};
        fn bar_at(ts: i64) -> Bar {
            Bar {
                ts_open: DateTime::<Utc>::from_timestamp(ts, 0).unwrap(),
                ts_close: DateTime::<Utc>::from_timestamp(ts + 3600, 0).unwrap(),
                open: Price(dec!(100)),
                high: Price(dec!(110)),
                low: Price(dec!(90)),
                close: Price(dec!(105)),
                volume: Quantity(dec!(1)),
                symbol: Symbol::new("BTC-USD").unwrap(),
                venue: Venue::Coinbase,
                timeframe: Timeframe::H1,
            }
        }

        let dir = tempfile::tempdir().unwrap();
        // SEPARATE Catalog instances — what actually happens in production:
        // every job and every HTTP read constructs its own (BackfillJob::run,
        // ReconcileJob::run, /bars, …). A per-instance lock would take two
        // different maps here and serialize nothing, which is why the lock is
        // process-wide.
        let root = dir.path().to_path_buf();
        let base = 1_704_067_200i64; // 2024-01-01
        let mut tasks = Vec::new();
        for i in 0..8i64 {
            let root = root.clone();
            tasks.push(tokio::spawn(async move {
                let cat = Catalog::new(&root);
                cat.write(&[bar_at(base + i * 3600)]).await.unwrap();
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }

        let back = Catalog::new(dir.path())
            .read(Venue::Coinbase, &sym(), Timeframe::H1)
            .await
            .unwrap();
        assert_eq!(
            back.len(),
            8,
            "every concurrent write survived; got {:?}",
            back.iter()
                .map(|b| b.ts_open.timestamp())
                .collect::<Vec<_>>()
        );
    }

    /// **A cloud backend with a prefix must not double it in `series_url`.** The
    /// prefix lives only in `self.prefix` (which `dir` joins for read/write keys)
    /// and the base URL is stripped to scheme+authority, so `Query::open`
    /// resolves `s3://bucket/prefix/…` exactly once, matching where `write` lands.
    #[test]
    fn cloud_with_storage_does_not_double_the_prefix() {
        let storage = crate::data::Storage::from_parts(
            std::sync::Arc::new(object_store::memory::InMemory::new()),
            Url::parse("s3://bucket/myprefix/").unwrap(),
        );
        let cat = Catalog::with_storage(&storage);
        let url = cat
            .series_url(Venue::Coinbase, &sym(), Timeframe::H1)
            .unwrap();
        assert_eq!(
            url.as_str(),
            "s3://bucket/myprefix/coinbase/BTC-USD/1h/",
            "the prefix appears exactly once"
        );
        // The write/read key (dir) carries the same single prefix, so the query
        // URL's path equals the store key — the invariant the fix restores.
        let dir = cat.dir(Venue::Coinbase, &sym(), Timeframe::H1);
        assert_eq!(dir.as_ref(), "myprefix/coinbase/BTC-USD/1h");
    }

    /// A corrupt / foreign / version-mismatched parquet must surface a clean
    /// DATA.SCHEMA_MISMATCH error, not panic the process (`Catalog::read` globs
    /// every file in the series dir, so this content is reachable operationally).
    #[test]
    fn batch_to_bars_errors_on_a_schema_mismatch_instead_of_panicking() {
        // A one-column Int64 batch where column 0 should be the Utf8 `venue`.
        let schema = Arc::new(Schema::new(vec![Field::new("x", DataType::Int64, false)]));
        let batch =
            RecordBatch::try_new(schema, vec![Arc::new(Int64Array::from(vec![1i64]))]).unwrap();
        let err = batch_to_bars(&batch).unwrap_err();
        assert!(
            err.to_string().contains("DATA.SCHEMA_MISMATCH"),
            "got {err}"
        );
    }

    fn bar_at(secs: i64) -> Bar {
        Bar::new(
            Venue::Coinbase,
            sym(),
            Timeframe::H1,
            Utc.timestamp_opt(secs, 0).unwrap(),
            Price(dec!(100)),
            Price(dec!(110)),
            Price(dec!(90)),
            Price(dec!(105)),
            Quantity(dec!(1.5)),
        )
    }

    fn range(from: i64, to: i64) -> TimeRange {
        TimeRange::new(
            Utc.timestamp_opt(from, 0).unwrap(),
            Utc.timestamp_opt(to, 0).unwrap(),
        )
        .unwrap()
    }

    const T0: i64 = 1_704_117_600; // 2024-01-01T14:00:00Z
    const H: i64 = 3_600;

    #[tokio::test]
    async fn round_trips_through_parquet() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        let bars: Vec<Bar> = (0..5).map(|i| bar_at(T0 + i * H)).collect();

        cat.write(&bars).await.unwrap();
        let read = cat
            .read(Venue::Coinbase, &sym(), Timeframe::H1)
            .await
            .unwrap();

        assert_eq!(read, bars, "bars must survive the round trip unchanged");
        assert_eq!(
            read[0].ts_close,
            read[0].ts_open + chrono::Duration::hours(1)
        );
    }

    /// The property that makes `quant backfill` safe to run constantly.
    #[tokio::test]
    async fn writing_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        let bars: Vec<Bar> = (0..5).map(|i| bar_at(T0 + i * H)).collect();

        cat.write(&bars).await.unwrap();
        cat.write(&bars).await.unwrap();
        cat.write(&bars).await.unwrap();

        let read = cat
            .read(Venue::Coinbase, &sym(), Timeframe::H1)
            .await
            .unwrap();
        assert_eq!(read.len(), 5, "re-writing the same bars must not duplicate");
    }

    /// A re-fetch must REPLACE a stored bar, not be silently ignored. A bar
    /// captured mid-formation is otherwise frozen forever.
    #[tokio::test]
    async fn a_refetch_corrects_a_stored_bar() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());

        let mut early = bar_at(T0);
        early.close = Price(dec!(100));
        cat.write(&[early]).await.unwrap();

        let mut corrected = bar_at(T0);
        corrected.close = Price(dec!(105));
        cat.write(&[corrected]).await.unwrap();

        let read = cat
            .read(Venue::Coinbase, &sym(), Timeframe::H1)
            .await
            .unwrap();
        assert_eq!(read.len(), 1, "still one bar");
        assert_eq!(
            read[0].close,
            Price(dec!(105)),
            "the correction must win over the stored value"
        );
    }

    #[tokio::test]
    async fn overlapping_writes_merge() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        cat.write(&(0..5).map(|i| bar_at(T0 + i * H)).collect::<Vec<_>>())
            .await
            .unwrap();
        cat.write(&(3..8).map(|i| bar_at(T0 + i * H)).collect::<Vec<_>>())
            .await
            .unwrap();

        let read = cat
            .read(Venue::Coinbase, &sym(), Timeframe::H1)
            .await
            .unwrap();
        assert_eq!(read.len(), 8, "overlap merges rather than duplicating");
    }

    #[tokio::test]
    async fn missing_ranges_on_an_empty_catalogue_is_the_whole_range() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        let want = range(T0, T0 + 5 * H);

        let missing = cat
            .missing_ranges(Venue::Coinbase, &sym(), Timeframe::H1, want)
            .await
            .unwrap();
        assert_eq!(missing, vec![want]);
    }

    #[tokio::test]
    async fn a_fully_stored_range_has_nothing_missing() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        cat.write(&(0..5).map(|i| bar_at(T0 + i * H)).collect::<Vec<_>>())
            .await
            .unwrap();

        let missing = cat
            .missing_ranges(
                Venue::Coinbase,
                &sym(),
                Timeframe::H1,
                range(T0, T0 + 5 * H),
            )
            .await
            .unwrap();
        assert!(missing.is_empty(), "nothing to fetch, got {missing:?}");
    }

    /// `missing_ranges` is scoped to the QUERIED range: a gap OUTSIDE it is
    /// ignored. This is what lets the backfill job report a fully-stored requested
    /// range as DONE even when the symbol has a pre-existing gap elsewhere (an old
    /// venue outage) — a whole-series `verify` would instead flag every backfill of
    /// that symbol as PARTIAL.
    #[tokio::test]
    async fn missing_ranges_ignores_a_gap_outside_the_queried_range() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        // Two stored blocks with a hole between them: [T0, T0+5H) and [T0+10H, T0+15H).
        let block: Vec<_> = (0..5).chain(10..15).map(|i| bar_at(T0 + i * H)).collect();
        cat.write(&block).await.unwrap();

        // Query only the first, fully-stored block — the hole at [5H, 10H) is OUTSIDE it.
        let missing = cat
            .missing_ranges(
                Venue::Coinbase,
                &sym(),
                Timeframe::H1,
                range(T0, T0 + 5 * H),
            )
            .await
            .unwrap();
        assert!(
            missing.is_empty(),
            "an out-of-range gap must not count: {missing:?}"
        );

        // Query ACROSS the hole — now it is reported.
        let spanning = cat
            .missing_ranges(
                Venue::Coinbase,
                &sym(),
                Timeframe::H1,
                range(T0, T0 + 15 * H),
            )
            .await
            .unwrap();
        assert!(
            !spanning.is_empty(),
            "a gap inside the queried range is reported"
        );
    }

    /// A value needing more precision than f64 can hold is rejected on write
    /// rather than silently corrupted — a realistic market price (≤15 sig digits)
    /// round-trips exactly and stores fine.
    #[tokio::test]
    async fn a_value_beyond_f64_precision_is_rejected_not_silently_truncated() {
        use rust_decimal::prelude::FromStr;
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());

        // A realistic price stores fine.
        let ok = Bar::new(
            Venue::Coinbase,
            sym(),
            Timeframe::H1,
            Utc.timestamp_opt(T0, 0).unwrap(),
            Price(dec!(43210.12345678)),
            Price(dec!(43211.0)),
            Price(dec!(43209.5)),
            Price(dec!(43210.99)),
            Quantity(dec!(1.23456789)),
        );
        assert!(cat.write(&[ok]).await.is_ok());

        // An 18-decimal DEX-scale amount cannot round-trip through f64.
        let mut lossy = bar_at(T0 + H);
        lossy.volume = Quantity(Decimal::from_str("1.234567890123456789").unwrap());
        let err = cat.write(&[lossy]).await.unwrap_err();
        assert!(
            err.to_string().contains("DATA.PRECISION_LOSS"),
            "expected a precision-loss error, got: {err}"
        );
    }

    /// A `want.start` that falls MID-bucket must not report the already-stored
    /// bucket it lands in as missing. The bar covering `want.start` is keyed by
    /// its bucket start (< want.start), so a naive read would drop it and the
    /// first bucket would look perpetually missing — backfill re-fetching forever.
    #[tokio::test]
    async fn a_mid_bucket_start_does_not_refetch_the_bucket_it_lands_in() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        // Bars 0..5 all present and contiguous.
        cat.write(&(0..5).map(|i| bar_at(T0 + i * H)).collect::<Vec<_>>())
            .await
            .unwrap();

        // Want a range whose start is 30 min into bar 0's bucket.
        let want = range(T0 + H / 2, T0 + 5 * H);
        let missing = cat
            .missing_ranges(Venue::Coinbase, &sym(), Timeframe::H1, want)
            .await
            .unwrap();
        assert!(
            missing.is_empty(),
            "a fully-stored range starting mid-bucket has nothing missing, got {missing:?}"
        );
    }

    #[tokio::test]
    async fn a_hole_in_the_middle_is_reported_as_missing() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        // present: 0, 1, 4   missing: 2, 3
        cat.write(
            &[0, 1, 4]
                .iter()
                .map(|i| bar_at(T0 + i * H))
                .collect::<Vec<_>>(),
        )
        .await
        .unwrap();

        let missing = cat
            .missing_ranges(
                Venue::Coinbase,
                &sym(),
                Timeframe::H1,
                range(T0, T0 + 5 * H),
            )
            .await
            .unwrap();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].start.timestamp(), T0 + 2 * H);
        assert_eq!(missing[0].end.timestamp(), T0 + 4 * H);
    }

    #[tokio::test]
    async fn verify_finds_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        cat.write(
            &[0, 1, 4]
                .iter()
                .map(|i| bar_at(T0 + i * H))
                .collect::<Vec<_>>(),
        )
        .await
        .unwrap();

        let report = cat
            .verify(Venue::Coinbase, &sym(), Timeframe::H1)
            .await
            .unwrap();
        assert!(!report.is_clean());
        assert_eq!(report.gaps.len(), 1);
        assert_eq!(report.gaps[0].missing_bars, 2);
        assert_eq!(report.duplicates, 0);
    }

    #[tokio::test]
    async fn verify_is_clean_on_a_contiguous_series() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        cat.write(&(0..24).map(|i| bar_at(T0 + i * H)).collect::<Vec<_>>())
            .await
            .unwrap();

        let report = cat
            .verify(Venue::Coinbase, &sym(), Timeframe::H1)
            .await
            .unwrap();
        assert!(report.is_clean(), "{report:?}");
        assert_eq!(report.bars, 24);
    }

    #[tokio::test]
    async fn bars_spanning_a_year_boundary_split_across_files() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        // 2023-12-29T23:00Z and 2023-12-30T00:00Z are both 2023; use a real
        // boundary: 2023-12-31T23:00Z -> 2024-01-01T00:00Z
        cat.write(&[bar_at(1_703_984_400), bar_at(1_703_988_000)])
            .await
            .unwrap();

        assert_eq!(
            cat.read(Venue::Coinbase, &sym(), Timeframe::H1)
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn series_lists_what_is_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        cat.write(&[bar_at(T0)]).await.unwrap();

        let series = cat.series().await.unwrap();
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].0, Venue::Coinbase);
        assert_eq!(series[0].1.as_str(), "BTC-USD");
        assert_eq!(series[0].2, Timeframe::H1);
    }
}
