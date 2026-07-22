//! The Parquet signal-history store.
//!
//! Layout mirrors the bar catalogue:
//!
//! ```text
//! data/signals/funding_rate/2024.parquet
//! ```
//!
//! Partitioned by the year of `ts_event`, for the same reason bars are: a
//! backfill rewrites one file, and a range query touches only the years it
//! needs.
//!
//! **History accrues only forward.** A signal that was not being recorded in
//! 2023 has no 2023 history and never will — no amount of later effort
//! reconstructs what a source published at the time. This is why
//! docs/guide/extending.md says to start recording a signal *before* you have a bot
//! that needs it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, Float64Array, Int64Array, StringArray};
use arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use arrow::record_batch::RecordBatch;
use chrono::{DateTime, Datelike, TimeZone, Utc};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;

use crate::core::signal::{SignalDatum, SignalKind, SignalName, SignalValue};
use crate::core::{Error, Result, TimeRange};

/// Recorded history for named signals.
pub struct SignalStore {
    root: PathBuf,
}

impl SignalStore {
    /// `root` is the catalogue root; signals live under `root/signals`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        SignalStore {
            root: root.into().join("signals"),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn dir(&self, name: &SignalName) -> PathBuf {
        self.root.join(name.as_str())
    }

    fn file(&self, name: &SignalName, year: i32) -> PathBuf {
        self.dir(name).join(format!("{year}.parquet"))
    }

    /// Record observations, merging with whatever is already stored.
    ///
    /// Values for different signals may be mixed; they are routed by name.
    pub fn write(&self, values: &[SignalValue]) -> Result<usize> {
        let mut by_name: BTreeMap<&SignalName, Vec<&SignalValue>> = BTreeMap::new();
        for v in values {
            by_name.entry(&v.name).or_default().push(v);
        }

        let mut written = 0;
        for (name, group) in by_name {
            let mut by_year: BTreeMap<i32, Vec<SignalValue>> = BTreeMap::new();
            for v in group {
                by_year
                    .entry(v.ts_event.year())
                    .or_default()
                    .push((*v).clone());
            }

            for (year, incoming) in by_year {
                let path = self.file(name, year);
                // INCOMING FIRST, so a re-record of the same observation
                // replaces the stored one rather than being ignored — the same
                // reasoning as `Catalog::write`.
                let mut merged = incoming;
                merged.extend(self.read_file(&path)?);
                merged.sort_by_key(|v| (v.ts_event, v.ts_available));
                // THE DEDUP KEY IS THE PAIR, NOT `ts_event` ALONE.
                //
                // A source may revise a figure: published at 08:05, corrected
                // at 09:00, both describing 08:00. Those are two distinct
                // observations and BOTH must survive, because a backtest
                // standing at 08:30 must see the original and one standing at
                // 09:30 must see the correction.
                //
                // Deduping on `ts_event` alone would keep only one of them and
                // reintroduce exactly the lookahead this module exists to
                // prevent: the 08:30 reader would be handed a correction that
                // did not exist until 09:00.
                merged
                    .dedup_by(|a, b| a.ts_event == b.ts_event && a.ts_available == b.ts_available);

                fs::create_dir_all(path.parent().expect("file has a parent"))?;
                self.write_file(&path, &merged)?;
                written += merged.len();
            }
        }
        Ok(written)
    }

    /// Every recorded observation for a signal, oldest first.
    ///
    /// Includes superseded revisions — this is the raw record, not a
    /// point-in-time view. Use `as_of` or `latest_as_of` to read it honestly.
    pub fn read(&self, name: &SignalName) -> Result<Vec<SignalValue>> {
        let dir = self.dir(name);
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
        out.sort_by_key(|v| (v.ts_event, v.ts_available));
        Ok(out)
    }

    /// **The point-in-time read.** What was knowable about this signal at
    /// `as_of`, and nothing else.
    ///
    /// For each `ts_event`, the newest revision whose `ts_available <= as_of`.
    /// Observations published later are invisible, as they were at the time.
    ///
    /// This is the only read a backtest may use. `read` returns the full
    /// record including revisions that had not happened yet, which is correct
    /// for auditing and catastrophic for simulation.
    pub fn as_of(&self, name: &SignalName, as_of: DateTime<Utc>) -> Result<Vec<SignalValue>> {
        let all = self.read(name)?;

        // Sorted by (ts_event, ts_available), so for each ts_event the last
        // surviving entry is the newest revision that was available.
        let mut latest: BTreeMap<DateTime<Utc>, SignalValue> = BTreeMap::new();
        for v in all.into_iter().filter(|v| v.ts_available <= as_of) {
            latest.insert(v.ts_event, v);
        }
        Ok(latest.into_values().collect())
    }

    /// The single most recent value knowable at `as_of` — what a bot deciding
    /// at that instant would read.
    ///
    /// `None` if the signal has no history at all, or none yet available.
    pub fn latest_as_of(
        &self,
        name: &SignalName,
        as_of: DateTime<Utc>,
    ) -> Result<Option<SignalValue>> {
        Ok(self.as_of(name, as_of)?.pop())
    }

    /// Observations available within `range`, in the order a replay would see
    /// them — by `ts_available`, the moment each became knowable.
    ///
    /// This is what feeds the merged event stream of a backtest.
    pub fn available_in(&self, name: &SignalName, range: TimeRange) -> Result<Vec<SignalValue>> {
        let mut out = self.read(name)?;
        out.retain(|v| range.contains(v.ts_available));
        out.sort_by_key(|v| (v.ts_available, v.ts_event));
        Ok(out)
    }

    /// Whether the signal has any value knowable at `needed`.
    ///
    /// `quant validate` calls this: a bot subscribing to a signal with no
    /// history at the start of its backtest window cannot be backtested, and
    /// saying so at submission beats discovering it at bar one.
    pub fn has_history_at(&self, name: &SignalName, needed: DateTime<Utc>) -> Result<bool> {
        Ok(self.latest_as_of(name, needed)?.is_some())
    }

    /// Every signal with recorded history.
    pub fn signals(&self) -> Result<Vec<SignalName>> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let mut out: Vec<SignalName> = fs::read_dir(&self.root)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .filter_map(|p| {
                let n = p.file_name()?.to_string_lossy().into_owned();
                SignalName::new(n).ok()
            })
            .collect();
        out.sort();
        Ok(out)
    }

    // -- parquet i/o --------------------------------------------------------

    fn read_file(&self, path: &Path) -> Result<Vec<SignalValue>> {
        if !path.exists() {
            return Ok(Vec::new());
        }
        let file = fs::File::open(path)?;
        let reader = ParquetRecordBatchReaderBuilder::try_new(file)
            .map_err(|e| Error::Other(e.into()))?
            .build()
            .map_err(|e| Error::Other(e.into()))?;

        let mut out = Vec::new();
        for batch in reader {
            let batch = batch.map_err(|e| Error::Other(e.into()))?;
            out.extend(batch_to_values(&batch)?);
        }
        Ok(out)
    }

    fn write_file(&self, path: &Path, values: &[SignalValue]) -> Result<()> {
        let batch = values_to_batch(values)?;
        // Serialize to a buffer, then write atomically (temp + fsync + rename).
        // A direct `File::create` truncates the existing year-file in place, so a
        // crash / power-loss / ENOSPC mid-write leaves a truncated parquet AFTER
        // destroying the previously-good one — and one corrupt year-file makes the
        // WHOLE signal history unreadable, because `read()` aggregates every
        // year-file and propagates the first error. Reuse the same `write_atomic`
        // `RunStore` uses (the object-store catalogue gets this from
        // LocalFileSystem's put), so a reader always sees the old complete file or
        // the new one, never a torn parquet.
        let mut buf: Vec<u8> = Vec::new();
        let props = WriterProperties::builder()
            .set_compression(Compression::SNAPPY)
            .build();
        let mut writer = ArrowWriter::try_new(&mut buf, batch.schema(), Some(props))
            .map_err(|e| Error::Other(e.into()))?;
        writer.write(&batch).map_err(|e| Error::Other(e.into()))?;
        writer.close().map_err(|e| Error::Other(e.into()))?;
        crate::server::runs::write_atomic(path, &buf)
    }
}

/// Timestamps are **milliseconds**, where the bar catalogue uses seconds.
///
/// A venue candle is second-aligned by construction, so seconds lose nothing
/// there. A signal arrives whenever its source publishes, and two revisions of
/// the same figure can land inside one second. Truncating to seconds would
/// collapse them into a single `(ts_event, ts_available)` key and silently
/// discard one — destroying exactly the revision history `as_of` depends on.
fn schema() -> SchemaRef {
    Arc::new(Schema::new(vec![
        Field::new("name", DataType::Utf8, false),
        Field::new("ts_event_ms", DataType::Int64, false),
        Field::new("ts_available_ms", DataType::Int64, false),
        Field::new("kind", DataType::Utf8, false),
        // Exactly one of these is populated, selected by `kind`. Nullable
        // columns rather than a single stringly-typed value column, so a float
        // signal stays numeric for DataFusion aggregates.
        Field::new("float_value", DataType::Float64, true),
        Field::new("text_value", DataType::Utf8, true),
    ]))
}

fn values_to_batch(values: &[SignalValue]) -> Result<RecordBatch> {
    let names: Vec<&str> = values.iter().map(|v| v.name.as_str()).collect();
    let kinds: Vec<&str> = values.iter().map(|v| v.value.kind().as_str()).collect();
    let ts_event: Vec<i64> = values
        .iter()
        .map(|v| v.ts_event.timestamp_millis())
        .collect();
    let ts_avail: Vec<i64> = values
        .iter()
        .map(|v| v.ts_available.timestamp_millis())
        .collect();
    let floats: Vec<Option<f64>> = values.iter().map(|v| v.value.as_float()).collect();
    let texts: Vec<Option<&str>> = values.iter().map(|v| v.value.as_text()).collect();

    let cols: Vec<ArrayRef> = vec![
        Arc::new(StringArray::from(names)),
        Arc::new(Int64Array::from(ts_event)),
        Arc::new(Int64Array::from(ts_avail)),
        Arc::new(StringArray::from(kinds)),
        Arc::new(Float64Array::from(floats)),
        Arc::new(StringArray::from(texts)),
    ];
    RecordBatch::try_new(schema(), cols).map_err(|e| Error::Other(e.into()))
}

fn batch_to_values(batch: &RecordBatch) -> Result<Vec<SignalValue>> {
    // Resolve every column to its expected Arrow type UP FRONT, returning a
    // clean error instead of panicking — `SignalStore::read` globs every
    // `.parquet` under the signal directory, so a truncated write, an
    // older/newer schema, or a foreign file dropped in must not crash the
    // process. The same positional-schema hardening `Catalog::batch_to_bars`
    // applies (this store's write path shares that operational exposure but
    // previously indexed columns and downcast with `.expect`).
    let schema_err = |what: String| {
        Error::Other(anyhow::anyhow!(
            "DATA.SCHEMA_MISMATCH: signal parquet has an unexpected schema \
             ({what}) — a truncated, foreign, or version-mismatched file may be \
             in the signal directory"
        ))
    };
    let col_str = |i: usize| -> Result<&StringArray> {
        batch
            .columns()
            .get(i)
            .and_then(|c| c.as_any().downcast_ref::<StringArray>())
            .ok_or_else(|| schema_err(format!("column {i} is not utf8")))
    };
    let col_i64 = |i: usize| -> Result<&Int64Array> {
        batch
            .columns()
            .get(i)
            .and_then(|c| c.as_any().downcast_ref::<Int64Array>())
            .ok_or_else(|| schema_err(format!("column {i} is not int64")))
    };
    // Bind each column once so a mismatch errors before the per-row loop.
    let (names, ts_event, ts_avail, kinds) = (col_str(0)?, col_i64(1)?, col_i64(2)?, col_str(3)?);
    let floats = batch
        .columns()
        .get(4)
        .and_then(|c| c.as_any().downcast_ref::<Float64Array>())
        .ok_or_else(|| schema_err("column 4 is not float64".into()))?;
    let texts = col_str(5)?;

    let ts = |ms: i64| {
        Utc.timestamp_millis_opt(ms)
            .single()
            .ok_or_else(|| Error::Other(anyhow::anyhow!("unrepresentable timestamp {ms}ms")))
    };

    let mut out = Vec::with_capacity(batch.num_rows());
    for i in 0..batch.num_rows() {
        let name = SignalName::new(names.value(i))?;
        let kind: SignalKind = kinds.value(i).parse()?;
        let value = match kind {
            SignalKind::Float if floats.is_valid(i) => SignalDatum::Float(floats.value(i)),
            SignalKind::Text if texts.is_valid(i) => SignalDatum::Text(texts.value(i).to_string()),
            // A row whose declared kind has no value in the matching column is
            // corrupt. Erroring beats defaulting to 0.0 — a bot thresholding
            // on a silently-invented zero would trade on it.
            _ => {
                return Err(Error::BadSignalValue {
                    name: name.to_string(),
                    reason: format!("stored row declares kind '{kind}' but that column is null"),
                })
            }
        };
        // Back through the checked constructor: a file edited by hand, or
        // written by an older buggy version, cannot smuggle in a lookahead
        // value simply by living on disk.
        out.push(SignalValue::new(
            name,
            ts(ts_event.value(i))?,
            ts(ts_avail.value(i))?,
            value,
        )?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(secs, 0).single().unwrap()
    }

    fn name() -> SignalName {
        SignalName::new("funding_rate").unwrap()
    }

    /// A value for `event`, published at `available`.
    fn val(event: i64, available: i64, v: f64) -> SignalValue {
        SignalValue::new(name(), t(event), t(available), SignalDatum::Float(v)).unwrap()
    }

    const T0: i64 = 1_704_117_600; // 2024-01-01T14:00:00Z
    const H: i64 = 3_600;

    #[test]
    fn round_trips_through_parquet() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        let vals = vec![val(T0, T0 + 60, 0.01), val(T0 + H, T0 + H + 60, 0.02)];

        store.write(&vals).unwrap();
        assert_eq!(store.read(&name()).unwrap(), vals);
    }

    /// A rewrite must be an atomic rename of a fresh file, not an in-place
    /// truncate — otherwise a crash mid-write destroys the existing year-file, and
    /// one corrupt file makes the whole signal history unreadable. The observable
    /// difference (Unix): an atomic rename gives the path a NEW inode; a
    /// `File::create` truncate keeps the same one.
    #[cfg(unix)]
    #[test]
    fn a_rewrite_is_an_atomic_rename_not_an_in_place_truncate() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        let path = store.file(&name(), 2024);

        store.write(&[val(T0, T0 + 60, 0.01)]).unwrap();
        let ino1 = fs::metadata(&path).unwrap().ino();

        // A second write to the same year-file overwrites it (read-modify-write).
        store.write(&[val(T0 + H, T0 + H + 60, 0.02)]).unwrap();
        let ino2 = fs::metadata(&path).unwrap().ino();

        assert_ne!(
            ino1, ino2,
            "an atomic write renames a fresh file (new inode); an in-place truncate keeps it"
        );
        // And both values survive the rewrite — the merge is intact.
        assert_eq!(store.read(&name()).unwrap().len(), 2);
    }

    #[test]
    fn a_foreign_schema_batch_errors_rather_than_panicking() {
        // A file with the wrong types / too few columns (a version-mismatched or
        // foreign parquet dropped into the signal directory) must surface a
        // clean DATA.SCHEMA_MISMATCH, not panic the process on an out-of-bounds
        // column index or a bad downcast.
        let wrong_types = RecordBatch::try_new(
            Arc::new(Schema::new(vec![
                Field::new("name", DataType::Int64, false), // should be Utf8
                Field::new("x", DataType::Int64, false),
            ])),
            vec![
                Arc::new(Int64Array::from(vec![1_i64])) as ArrayRef,
                Arc::new(Int64Array::from(vec![2_i64])) as ArrayRef,
            ],
        )
        .unwrap();
        let err = batch_to_values(&wrong_types).unwrap_err();
        assert!(
            err.to_string().contains("DATA.SCHEMA_MISMATCH"),
            "clean schema error, got: {err}"
        );

        // Too few columns: column 4/5 access must not index out of bounds.
        let too_few = RecordBatch::try_new(
            Arc::new(Schema::new(vec![Field::new("name", DataType::Utf8, false)])),
            vec![Arc::new(StringArray::from(vec!["funding_rate"])) as ArrayRef],
        )
        .unwrap();
        let err = batch_to_values(&too_few).unwrap_err();
        assert!(err.to_string().contains("DATA.SCHEMA_MISMATCH"), "{err}");
    }

    #[test]
    fn text_signals_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        let regime = SignalName::new("regime").unwrap();
        let v = SignalValue::immediate(regime.clone(), t(T0), SignalDatum::Text("risk_off".into()))
            .unwrap();

        store.write(std::slice::from_ref(&v)).unwrap();
        assert_eq!(store.read(&regime).unwrap(), vec![v]);
    }

    #[test]
    fn writing_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        let vals = vec![val(T0, T0, 0.01), val(T0 + H, T0 + H, 0.02)];

        store.write(&vals).unwrap();
        store.write(&vals).unwrap();
        store.write(&vals).unwrap();

        assert_eq!(store.read(&name()).unwrap().len(), 2);
    }

    /// A revision is a SECOND observation, not a replacement. Both survive,
    /// because a reader standing before the correction must not see it.
    #[test]
    fn a_revision_does_not_overwrite_the_original() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());

        store.write(&[val(T0, T0 + 300, 0.01)]).unwrap(); // published 08:05
        store.write(&[val(T0, T0 + 3_600, 0.09)]).unwrap(); // corrected 09:00

        let all = store.read(&name()).unwrap();
        assert_eq!(all.len(), 2, "both observations are kept");
    }

    /// THE test this module exists for.
    #[test]
    fn a_point_in_time_read_cannot_see_a_later_correction() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        store
            .write(&[val(T0, T0 + 300, 0.01), val(T0, T0 + 3_600, 0.09)])
            .unwrap();

        // Standing at 08:30: only the original was knowable.
        let early = store.latest_as_of(&name(), t(T0 + 1_800)).unwrap().unwrap();
        assert_eq!(early.value, SignalDatum::Float(0.01));

        // Standing at 09:30: the correction has been published.
        let late = store.latest_as_of(&name(), t(T0 + 5_400)).unwrap().unwrap();
        assert_eq!(late.value, SignalDatum::Float(0.09));
    }

    #[test]
    fn a_value_published_later_is_invisible_before_publication() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        store.write(&[val(T0, T0 + 300, 0.01)]).unwrap();

        // At T0 the figure describes *now* but has not been published.
        assert_eq!(store.latest_as_of(&name(), t(T0)).unwrap(), None);
        assert!(!store.has_history_at(&name(), t(T0)).unwrap());

        // One second after publication it is readable.
        assert!(store.has_history_at(&name(), t(T0 + 301)).unwrap());
    }

    #[test]
    fn as_of_returns_one_row_per_event_time() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        store
            .write(&[
                val(T0, T0, 0.01),
                val(T0, T0 + 60, 0.02), // revision of the same event
                val(T0 + H, T0 + H, 0.03),
            ])
            .unwrap();

        let view = store.as_of(&name(), t(T0 + H)).unwrap();
        assert_eq!(view.len(), 2, "two event times, not three observations");
        assert_eq!(view[0].value, SignalDatum::Float(0.02), "newest revision");
        assert_eq!(view[1].value, SignalDatum::Float(0.03));
    }

    /// Replay order is publication order, so a late figure is delivered late.
    #[test]
    fn available_in_orders_by_publication_not_by_event() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        store
            .write(&[
                val(T0, T0 + 7_200, 0.01), // refers early, published late
                val(T0 + H, T0 + H, 0.02), // refers later, published on time
            ])
            .unwrap();

        let range = TimeRange::new(t(T0), t(T0 + 10_000)).unwrap();
        let seen = store.available_in(&name(), range).unwrap();
        assert_eq!(
            seen[0].value,
            SignalDatum::Float(0.02),
            "the on-time value is knowable first despite referring to a later period"
        );
    }

    #[test]
    fn values_spanning_a_year_boundary_split_across_files() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        // 2023-12-31T23:00Z and 2024-01-01T00:00Z
        store
            .write(&[val(1_703_984_400, 1_703_984_400, 0.01)])
            .unwrap();
        store
            .write(&[val(1_703_988_000, 1_703_988_000, 0.02)])
            .unwrap();

        assert_eq!(store.read(&name()).unwrap().len(), 2);
    }

    #[test]
    fn an_unrecorded_signal_reads_empty_rather_than_erroring() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        assert!(store.read(&name()).unwrap().is_empty());
        assert!(!store.has_history_at(&name(), t(T0)).unwrap());
    }

    #[test]
    fn signals_lists_what_has_history() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        store.write(&[val(T0, T0, 0.01)]).unwrap();
        store
            .write(&[SignalValue::immediate(
                SignalName::new("fear_greed").unwrap(),
                t(T0),
                SignalDatum::Float(50.0),
            )
            .unwrap()])
            .unwrap();

        let names: Vec<String> = store
            .signals()
            .unwrap()
            .iter()
            .map(|n| n.to_string())
            .collect();
        assert_eq!(names, vec!["fear_greed", "funding_rate"]);
    }

    /// Two revisions inside the same second must both survive — the reason
    /// timestamps are stored in milliseconds rather than seconds.
    #[test]
    fn sub_second_revisions_are_not_collapsed() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        let a = SignalValue::new(
            name(),
            t(T0),
            Utc.timestamp_millis_opt(T0 * 1_000 + 100).unwrap(),
            SignalDatum::Float(0.01),
        )
        .unwrap();
        let b = SignalValue::new(
            name(),
            t(T0),
            Utc.timestamp_millis_opt(T0 * 1_000 + 900).unwrap(),
            SignalDatum::Float(0.02),
        )
        .unwrap();

        store.write(&[a, b]).unwrap();
        assert_eq!(
            store.read(&name()).unwrap().len(),
            2,
            "seconds resolution would have merged these into one"
        );
    }

    #[test]
    fn values_for_different_signals_are_routed_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let store = SignalStore::new(dir.path());
        let other = SignalName::new("fear_greed").unwrap();

        store
            .write(&[
                val(T0, T0, 0.01),
                SignalValue::immediate(other.clone(), t(T0), SignalDatum::Float(50.0)).unwrap(),
            ])
            .unwrap();

        assert_eq!(store.read(&name()).unwrap().len(), 1);
        assert_eq!(store.read(&other).unwrap().len(), 1);
    }
}
