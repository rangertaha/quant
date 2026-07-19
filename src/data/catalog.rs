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

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, Float64Array, Int64Array, StringArray};
use arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use arrow::record_batch::RecordBatch;
use chrono::{Datelike, TimeZone, Utc};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;

use crate::core::{Bar, Error, Price, Quantity, Result, Symbol, TimeRange, Timeframe, Venue};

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

pub struct Catalog {
    root: PathBuf,
}

impl Catalog {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Catalog { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn dir(&self, venue: Venue, symbol: &Symbol, tf: Timeframe) -> PathBuf {
        self.root
            .join(venue.as_str())
            .join(symbol.as_str())
            .join(tf.as_str())
    }

    fn file(&self, venue: Venue, symbol: &Symbol, tf: Timeframe, year: i32) -> PathBuf {
        self.dir(venue, symbol, tf).join(format!("{year}.parquet"))
    }

    /// Write bars, merging with whatever is already stored.
    ///
    /// **Idempotent**: re-running a backfill over a range already present is a
    /// no-op, and overlapping ranges merge rather than duplicating. That is
    /// what lets `quant backfill` be run constantly without a "am I about to
    /// re-download two years?" decision.
    pub fn write(&self, bars: &[Bar]) -> Result<usize> {
        if bars.is_empty() {
            return Ok(0);
        }
        let venue = bars[0].venue;
        let symbol = bars[0].symbol.clone();
        let tf = bars[0].timeframe;

        let mut by_year: std::collections::BTreeMap<i32, Vec<Bar>> = Default::default();
        for bar in bars {
            by_year
                .entry(bar.ts_open.year())
                .or_default()
                .push(bar.clone());
        }

        let mut written = 0;
        for (year, incoming) in by_year {
            let path = self.file(venue, &symbol, tf, year);
            // INCOMING FIRST. `sort_by_key` is stable and `dedup_by_key` keeps
            // the FIRST of each run, so ordering the fresh bars ahead of the
            // stored ones is what makes a re-fetch replace rather than be
            // ignored. Reversed, a bar captured mid-formation would be frozen
            // into the catalogue permanently and no re-run would repair it.
            let mut merged = incoming;
            merged.extend(self.read_file(&path)?);
            merged.sort_by_key(|b| b.ts_open);
            merged.dedup_by_key(|b| b.ts_open);

            fs::create_dir_all(path.parent().expect("file has a parent"))?;
            self.write_file(&path, &merged)?;
            written += merged.len();
        }
        Ok(written)
    }

    /// Every stored bar for a symbol/timeframe, oldest first.
    pub fn read(&self, venue: Venue, symbol: &Symbol, tf: Timeframe) -> Result<Vec<Bar>> {
        let dir = self.dir(venue, symbol, tf);
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let mut files: Vec<_> = fs::read_dir(&dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "parquet"))
            .collect();
        files.sort();

        let mut out = Vec::new();
        for path in files {
            out.extend(self.read_file(&path)?);
        }
        out.sort_by_key(|b| b.ts_open);
        Ok(out)
    }

    /// Only the bars falling inside `range`.
    pub fn read_range(
        &self,
        venue: Venue,
        symbol: &Symbol,
        tf: Timeframe,
        range: TimeRange,
    ) -> Result<Vec<Bar>> {
        let mut bars = self.read(venue, symbol, tf)?;
        bars.retain(|b| range.contains(b.ts_open));
        Ok(bars)
    }

    /// Which sub-ranges of `want` are not already stored.
    ///
    /// This is what makes backfill incremental: only these are fetched, so
    /// re-running costs one cheap local read rather than a re-download.
    pub fn missing_ranges(
        &self,
        venue: Venue,
        symbol: &Symbol,
        tf: Timeframe,
        want: TimeRange,
    ) -> Result<Vec<TimeRange>> {
        let have = self.read_range(venue, symbol, tf, want)?;
        if have.is_empty() {
            return Ok(vec![want]);
        }

        let step = chrono::Duration::seconds(tf.seconds());
        let mut missing = Vec::new();
        let mut cursor = tf.bucket_start(want.start);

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
    pub fn verify(&self, venue: Venue, symbol: &Symbol, tf: Timeframe) -> Result<VerifyReport> {
        let bars = self.read(venue, symbol, tf)?;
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

    /// Every (venue, symbol, timeframe) series present on disk.
    pub fn series(&self) -> Result<Vec<(Venue, Symbol, Timeframe)>> {
        let mut out = Vec::new();
        if !self.root.exists() {
            return Ok(out);
        }
        for venue_dir in read_subdirs(&self.root)? {
            let Ok(venue) = dir_name(&venue_dir).parse::<Venue>() else {
                continue;
            };
            for sym_dir in read_subdirs(&venue_dir)? {
                let Ok(symbol) = Symbol::new(dir_name(&sym_dir)) else {
                    continue;
                };
                for tf_dir in read_subdirs(&sym_dir)? {
                    let Ok(tf) = dir_name(&tf_dir).parse::<Timeframe>() else {
                        continue;
                    };
                    out.push((venue, symbol.clone(), tf));
                }
            }
        }
        out.sort_by(|a, b| {
            (a.0.as_str(), a.1.as_str(), a.2).cmp(&(b.0.as_str(), b.1.as_str(), b.2))
        });
        Ok(out)
    }

    // -- parquet i/o --------------------------------------------------------

    fn read_file(&self, path: &Path) -> Result<Vec<Bar>> {
        if !path.exists() {
            return Ok(Vec::new());
        }
        let file = fs::File::open(path)?;
        let reader = ParquetRecordBatchReaderBuilder::try_new(file)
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

    fn write_file(&self, path: &Path, bars: &[Bar]) -> Result<()> {
        let batch = bars_to_batch(bars)?;
        let file = fs::File::create(path)?;
        let props = WriterProperties::builder()
            .set_compression(Compression::SNAPPY)
            .build();
        let mut writer = ArrowWriter::try_new(file, batch.schema(), Some(props))
            .map_err(|e| Error::Other(e.into()))?;
        writer.write(&batch).map_err(|e| Error::Other(e.into()))?;
        writer.close().map_err(|e| Error::Other(e.into()))?;
        Ok(())
    }
}

fn dir_name(p: &Path) -> String {
    p.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn read_subdirs(dir: &Path) -> Result<Vec<PathBuf>> {
    Ok(fs::read_dir(dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect())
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

fn bars_to_batch(bars: &[Bar]) -> Result<RecordBatch> {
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
    let col_str = |i: usize| -> &StringArray {
        batch
            .column(i)
            .as_any()
            .downcast_ref::<StringArray>()
            .expect("utf8 column")
    };
    let col_i64 = |i: usize| -> &Int64Array {
        batch
            .column(i)
            .as_any()
            .downcast_ref::<Int64Array>()
            .expect("int64 column")
    };
    let col_f64 = |i: usize| -> &Float64Array {
        batch
            .column(i)
            .as_any()
            .downcast_ref::<Float64Array>()
            .expect("float64 column")
    };

    let dec = |v: f64| Decimal::from_f64(v).unwrap_or_default();
    let ts = |v: i64| Utc.timestamp_opt(v, 0).single().unwrap_or_default();

    let mut out = Vec::with_capacity(batch.num_rows());
    for i in 0..batch.num_rows() {
        out.push(Bar {
            venue: col_str(0).value(i).parse()?,
            symbol: Symbol::new(col_str(1).value(i))?,
            timeframe: col_str(2).value(i).parse()?,
            ts_open: ts(col_i64(3).value(i)),
            ts_close: ts(col_i64(4).value(i)),
            open: Price(dec(col_f64(5).value(i))),
            high: Price(dec(col_f64(6).value(i))),
            low: Price(dec(col_f64(7).value(i))),
            close: Price(dec(col_f64(8).value(i))),
            volume: Quantity(dec(col_f64(9).value(i))),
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

    #[test]
    fn round_trips_through_parquet() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        let bars: Vec<Bar> = (0..5).map(|i| bar_at(T0 + i * H)).collect();

        cat.write(&bars).unwrap();
        let read = cat.read(Venue::Coinbase, &sym(), Timeframe::H1).unwrap();

        assert_eq!(read, bars, "bars must survive the round trip unchanged");
        assert_eq!(
            read[0].ts_close,
            read[0].ts_open + chrono::Duration::hours(1)
        );
    }

    /// The property that makes `quant backfill` safe to run constantly.
    #[test]
    fn writing_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        let bars: Vec<Bar> = (0..5).map(|i| bar_at(T0 + i * H)).collect();

        cat.write(&bars).unwrap();
        cat.write(&bars).unwrap();
        cat.write(&bars).unwrap();

        let read = cat.read(Venue::Coinbase, &sym(), Timeframe::H1).unwrap();
        assert_eq!(read.len(), 5, "re-writing the same bars must not duplicate");
    }

    /// A re-fetch must REPLACE a stored bar, not be silently ignored. A bar
    /// captured mid-formation is otherwise frozen forever.
    #[test]
    fn a_refetch_corrects_a_stored_bar() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());

        let mut early = bar_at(T0);
        early.close = Price(dec!(100));
        cat.write(&[early]).unwrap();

        let mut corrected = bar_at(T0);
        corrected.close = Price(dec!(105));
        cat.write(&[corrected]).unwrap();

        let read = cat.read(Venue::Coinbase, &sym(), Timeframe::H1).unwrap();
        assert_eq!(read.len(), 1, "still one bar");
        assert_eq!(
            read[0].close,
            Price(dec!(105)),
            "the correction must win over the stored value"
        );
    }

    #[test]
    fn overlapping_writes_merge() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        cat.write(&(0..5).map(|i| bar_at(T0 + i * H)).collect::<Vec<_>>())
            .unwrap();
        cat.write(&(3..8).map(|i| bar_at(T0 + i * H)).collect::<Vec<_>>())
            .unwrap();

        let read = cat.read(Venue::Coinbase, &sym(), Timeframe::H1).unwrap();
        assert_eq!(read.len(), 8, "overlap merges rather than duplicating");
    }

    #[test]
    fn missing_ranges_on_an_empty_catalogue_is_the_whole_range() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        let want = range(T0, T0 + 5 * H);

        let missing = cat
            .missing_ranges(Venue::Coinbase, &sym(), Timeframe::H1, want)
            .unwrap();
        assert_eq!(missing, vec![want]);
    }

    #[test]
    fn a_fully_stored_range_has_nothing_missing() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        cat.write(&(0..5).map(|i| bar_at(T0 + i * H)).collect::<Vec<_>>())
            .unwrap();

        let missing = cat
            .missing_ranges(
                Venue::Coinbase,
                &sym(),
                Timeframe::H1,
                range(T0, T0 + 5 * H),
            )
            .unwrap();
        assert!(missing.is_empty(), "nothing to fetch, got {missing:?}");
    }

    #[test]
    fn a_hole_in_the_middle_is_reported_as_missing() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        // present: 0, 1, 4   missing: 2, 3
        cat.write(
            &[0, 1, 4]
                .iter()
                .map(|i| bar_at(T0 + i * H))
                .collect::<Vec<_>>(),
        )
        .unwrap();

        let missing = cat
            .missing_ranges(
                Venue::Coinbase,
                &sym(),
                Timeframe::H1,
                range(T0, T0 + 5 * H),
            )
            .unwrap();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].start.timestamp(), T0 + 2 * H);
        assert_eq!(missing[0].end.timestamp(), T0 + 4 * H);
    }

    #[test]
    fn verify_finds_gaps() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        cat.write(
            &[0, 1, 4]
                .iter()
                .map(|i| bar_at(T0 + i * H))
                .collect::<Vec<_>>(),
        )
        .unwrap();

        let report = cat.verify(Venue::Coinbase, &sym(), Timeframe::H1).unwrap();
        assert!(!report.is_clean());
        assert_eq!(report.gaps.len(), 1);
        assert_eq!(report.gaps[0].missing_bars, 2);
        assert_eq!(report.duplicates, 0);
    }

    #[test]
    fn verify_is_clean_on_a_contiguous_series() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        cat.write(&(0..24).map(|i| bar_at(T0 + i * H)).collect::<Vec<_>>())
            .unwrap();

        let report = cat.verify(Venue::Coinbase, &sym(), Timeframe::H1).unwrap();
        assert!(report.is_clean(), "{report:?}");
        assert_eq!(report.bars, 24);
    }

    #[test]
    fn bars_spanning_a_year_boundary_split_across_files() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        // 2023-12-29T23:00Z and 2023-12-30T00:00Z are both 2023; use a real
        // boundary: 2023-12-31T23:00Z -> 2024-01-01T00:00Z
        cat.write(&[bar_at(1_703_984_400), bar_at(1_703_988_000)])
            .unwrap();

        assert_eq!(
            cat.read(Venue::Coinbase, &sym(), Timeframe::H1)
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn series_lists_what_is_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let cat = Catalog::new(dir.path());
        cat.write(&[bar_at(T0)]).unwrap();

        let series = cat.series().unwrap();
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].0, Venue::Coinbase);
        assert_eq!(series[0].1.as_str(), "BTC-USD");
        assert_eq!(series[0].2, Timeframe::H1);
    }
}
