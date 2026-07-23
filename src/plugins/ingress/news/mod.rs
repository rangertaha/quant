//! News data source — pull headlines from RSS / Atom feeds.
//!
//! A different *shape* of ingress than market data: instead of OHLCV bars or an
//! order book, this fetches a configured set of feed URLs (RSS 0.9x/1.0/2.0,
//! Atom, or JSON Feed — and any news-site URL that serves one of those) and
//! normalizes their entries into [`NewsItem`]s. Parsing is delegated to
//! `feed-rs`, which handles the format zoo and date normalization; we only map
//! its model onto ours and make the batch fetch resilient.
//!
//! The feed URLs come from the plugin config (`news.feeds`, a string list); the
//! `news` descriptor in the plugin registry drives the config form. Downstream
//! wiring (storing items, deriving sentiment signals) is a follow-up — this
//! module is the fetch+parse core, unit-tested against static feed bodies.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use arrow::array::{Array, ArrayRef, Int64Array, StringArray};
use arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use arrow::record_batch::RecordBatch;
use chrono::{DateTime, Datelike, Utc};
use feed_rs::parser;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;

use crate::core::{Error, Result};

/// One normalized news article from a feed entry. `url` is the identity — items
/// dedup on it across feeds and re-crawls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewsItem {
    /// Canonical link to the article (the identity key).
    pub url: String,
    /// Headline.
    pub title: String,
    /// Summary/description (may contain HTML from the feed, kept verbatim).
    pub description: String,
    /// Author(s), comma-joined, or empty when the feed named none.
    pub author: String,
    /// The feed's title, or the feed URL's host when it has none.
    pub source: String,
    /// Publication time, if the feed carried one.
    pub pubdate: Option<DateTime<Utc>>,
    /// Last-modified time (`updated`), if the feed carried one.
    pub moddate: Option<DateTime<Utc>>,
}

/// A news data source: a set of feed URLs, fetched and parsed into items.
pub struct NewsSource {
    feeds: Vec<String>,
    http: reqwest::Client,
}

impl NewsSource {
    /// Build from a list of feed URLs.
    pub fn new(feeds: impl IntoIterator<Item = String>) -> Self {
        NewsSource {
            feeds: feeds.into_iter().filter(|u| !u.trim().is_empty()).collect(),
            http: reqwest::Client::builder()
                .user_agent(concat!("quant/", env!("CARGO_PKG_VERSION")))
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .expect("reqwest client builds with valid settings"),
        }
    }

    /// The configured feed URLs.
    pub fn feeds(&self) -> &[String] {
        &self.feeds
    }

    /// Fetch and parse ONE feed URL into items. Errors on a transport failure or
    /// a body that is not a recognizable feed (e.g. a plain HTML page that
    /// carries no feed).
    pub async fn fetch_feed(&self, url: &str) -> Result<Vec<NewsItem>> {
        let bytes = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| Error::Other(anyhow::anyhow!("NEWS.FETCH {url}: {e}")))?
            .error_for_status()
            .map_err(|e| Error::Other(anyhow::anyhow!("NEWS.HTTP {url}: {e}")))?
            .bytes()
            .await
            .map_err(|e| Error::Other(anyhow::anyhow!("NEWS.BODY {url}: {e}")))?;
        parse_feed(&bytes, url)
    }

    /// Fetch every configured feed, aggregate, dedup by URL, newest first. A feed
    /// that fails is logged and skipped — one broken URL never sinks the batch.
    pub async fn fetch_all(&self) -> Vec<NewsItem> {
        let mut items = Vec::new();
        for url in &self.feeds {
            match self.fetch_feed(url).await {
                Ok(mut v) => items.append(&mut v),
                Err(e) => tracing::warn!("skipping news feed: {e}"),
            }
        }
        dedup_newest_first(items)
    }
}

/// Parse feed bytes into items, tagging `source` from the feed title (falling
/// back to the URL host). Entries without a link are dropped — an item with no
/// URL is not addressable and cannot be deduped.
fn parse_feed(bytes: &[u8], url: &str) -> Result<Vec<NewsItem>> {
    let feed =
        parser::parse(bytes).map_err(|e| Error::Other(anyhow::anyhow!("NEWS.PARSE {url}: {e}")))?;
    let source = feed
        .title
        .map(|t| t.content)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| host_of(url));
    let items = feed
        .entries
        .into_iter()
        .filter_map(|e| {
            let link = e.links.into_iter().find(|l| !l.href.is_empty())?.href;
            let author = e
                .authors
                .into_iter()
                .map(|p| p.name)
                .filter(|n| !n.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            Some(NewsItem {
                url: link,
                title: e.title.map(|t| t.content).unwrap_or_default(),
                description: e.summary.map(|t| t.content).unwrap_or_default(),
                author,
                source: source.clone(),
                pubdate: e.published,
                moddate: e.updated,
            })
        })
        .collect();
    Ok(items)
}

/// The host of a URL, for a source label when the feed has no title.
fn host_of(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(String::from))
        .unwrap_or_else(|| url.to_string())
}

/// Sort newest-first by `pubdate` (undated items last) and drop later duplicate
/// URLs.
fn dedup_newest_first(mut items: Vec<NewsItem>) -> Vec<NewsItem> {
    // `None` pubdate sorts after any `Some` (oldest/undated last).
    items.sort_by(|a, b| match (b.pubdate, a.pubdate) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (None, None) => std::cmp::Ordering::Equal,
    });
    let mut seen = std::collections::HashSet::new();
    items.retain(|i| seen.insert(i.url.clone()));
    items
}

// -- persistence: a DataFusion-queryable Parquet store ------------------------

/// The Parquet news store, laid out beside the bar catalogue and the signal
/// store so the DataFusion query layer can read it:
///
/// ```text
/// data/news/2026.parquet
/// data/news/undated.parquet
/// ```
///
/// Partitioned by the `pubdate` year (undated items in their own file), so a
/// re-crawl rewrites only the current year. Articles are keyed by `url`: a
/// re-crawl of the same article replaces the stored row (its `moddate` may have
/// advanced) rather than duplicating it.
pub struct NewsStore {
    root: PathBuf,
}

impl NewsStore {
    /// `root` is the catalogue root; news lives under `root/news`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        NewsStore {
            root: root.into().join("news"),
        }
    }

    /// The store's directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn file(&self, year: Option<i32>) -> PathBuf {
        match year {
            Some(y) => self.root.join(format!("{y}.parquet")),
            None => self.root.join("undated.parquet"),
        }
    }

    /// Persist `items`, merging with what is already stored. Incoming rows win a
    /// URL collision, so a re-crawl refreshes an article (e.g. an updated
    /// `moddate`/`description`) instead of duplicating it. Returns the number of
    /// distinct articles now stored across the touched partitions.
    pub fn write(&self, items: &[NewsItem]) -> Result<usize> {
        let mut by_year: BTreeMap<Option<i32>, Vec<NewsItem>> = BTreeMap::new();
        for it in items {
            by_year
                .entry(it.pubdate.map(|d| d.year()))
                .or_default()
                .push(it.clone());
        }
        let mut written = 0;
        for (year, incoming) in by_year {
            let path = self.file(year);
            // INCOMING FIRST so a re-crawl of the same url replaces the stored
            // row; dedup keeps the first occurrence of each url.
            let mut merged = incoming;
            merged.extend(self.read_file(&path)?);
            let mut seen = std::collections::HashSet::new();
            merged.retain(|i| seen.insert(i.url.clone()));
            std::fs::create_dir_all(path.parent().expect("file has a parent"))?;
            self.write_file(&path, &merged)?;
            written += merged.len();
        }
        Ok(written)
    }

    /// Every stored article, newest first.
    pub fn read(&self) -> Result<Vec<NewsItem>> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let mut files: Vec<_> = std::fs::read_dir(&self.root)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "parquet"))
            .collect();
        files.sort();
        let mut out = Vec::new();
        for path in files {
            out.extend(self.read_file(&path)?);
        }
        Ok(dedup_newest_first(out))
    }

    fn read_file(&self, path: &Path) -> Result<Vec<NewsItem>> {
        if !path.exists() {
            return Ok(Vec::new());
        }
        let file = std::fs::File::open(path)?;
        let reader = ParquetRecordBatchReaderBuilder::try_new(file)
            .map_err(|e| Error::Other(e.into()))?
            .build()
            .map_err(|e| Error::Other(e.into()))?;
        let mut out = Vec::new();
        for batch in reader {
            let batch = batch.map_err(|e| Error::Other(e.into()))?;
            out.extend(batch_to_items(&batch)?);
        }
        Ok(out)
    }

    fn write_file(&self, path: &Path, items: &[NewsItem]) -> Result<()> {
        let batch = items_to_batch(items)?;
        let mut buf: Vec<u8> = Vec::new();
        let props = WriterProperties::builder()
            .set_compression(Compression::SNAPPY)
            .build();
        let mut writer = ArrowWriter::try_new(&mut buf, batch.schema(), Some(props))
            .map_err(|e| Error::Other(e.into()))?;
        writer.write(&batch).map_err(|e| Error::Other(e.into()))?;
        writer.close().map_err(|e| Error::Other(e.into()))?;
        // Atomic temp+rename, like the signal store, so a crash mid-write never
        // leaves a torn parquet that would make the whole partition unreadable.
        crate::server::runs::write_atomic(path, &buf)
    }
}

/// The Arrow schema DataFusion sees. Timestamps are epoch milliseconds (nullable
/// — a feed entry may carry neither a pubdate nor a moddate).
fn news_schema() -> SchemaRef {
    Arc::new(Schema::new(vec![
        Field::new("url", DataType::Utf8, false),
        Field::new("title", DataType::Utf8, false),
        Field::new("description", DataType::Utf8, false),
        Field::new("author", DataType::Utf8, false),
        Field::new("source", DataType::Utf8, false),
        Field::new("pubdate_ms", DataType::Int64, true),
        Field::new("moddate_ms", DataType::Int64, true),
    ]))
}

fn items_to_batch(items: &[NewsItem]) -> Result<RecordBatch> {
    let url: Vec<&str> = items.iter().map(|i| i.url.as_str()).collect();
    let title: Vec<&str> = items.iter().map(|i| i.title.as_str()).collect();
    let desc: Vec<&str> = items.iter().map(|i| i.description.as_str()).collect();
    let author: Vec<&str> = items.iter().map(|i| i.author.as_str()).collect();
    let source: Vec<&str> = items.iter().map(|i| i.source.as_str()).collect();
    let pubdate: Vec<Option<i64>> = items
        .iter()
        .map(|i| i.pubdate.map(|d| d.timestamp_millis()))
        .collect();
    let moddate: Vec<Option<i64>> = items
        .iter()
        .map(|i| i.moddate.map(|d| d.timestamp_millis()))
        .collect();
    let cols: Vec<ArrayRef> = vec![
        Arc::new(StringArray::from(url)),
        Arc::new(StringArray::from(title)),
        Arc::new(StringArray::from(desc)),
        Arc::new(StringArray::from(author)),
        Arc::new(StringArray::from(source)),
        Arc::new(Int64Array::from(pubdate)),
        Arc::new(Int64Array::from(moddate)),
    ];
    RecordBatch::try_new(news_schema(), cols).map_err(|e| Error::Other(e.into()))
}

fn batch_to_items(batch: &RecordBatch) -> Result<Vec<NewsItem>> {
    // Resolve every column to its expected Arrow type up front, returning a clean
    // error rather than panicking — `read` globs every parquet under the news
    // directory, so a truncated write or a foreign file must not crash.
    let schema_err = || {
        Error::Other(anyhow::anyhow!(
            "DATA.SCHEMA_MISMATCH: news parquet has an unexpected schema — a \
             truncated, foreign, or version-mismatched file may be in data/news"
        ))
    };
    let str_col = |i: usize| -> Result<&StringArray> {
        batch
            .column(i)
            .as_any()
            .downcast_ref::<StringArray>()
            .ok_or_else(schema_err)
    };
    let i64_col = |i: usize| -> Result<&Int64Array> {
        batch
            .column(i)
            .as_any()
            .downcast_ref::<Int64Array>()
            .ok_or_else(schema_err)
    };
    if batch.num_columns() != 7 {
        return Err(schema_err());
    }
    let (url, title, desc, author, source) = (
        str_col(0)?,
        str_col(1)?,
        str_col(2)?,
        str_col(3)?,
        str_col(4)?,
    );
    let (pubdate, moddate) = (i64_col(5)?, i64_col(6)?);
    let ms = |a: &Int64Array, r: usize| {
        if a.is_null(r) {
            None
        } else {
            DateTime::from_timestamp_millis(a.value(r))
        }
    };
    Ok((0..batch.num_rows())
        .map(|r| NewsItem {
            url: url.value(r).to_string(),
            title: title.value(r).to_string(),
            description: desc.value(r).to_string(),
            author: author.value(r).to_string(),
            source: source.value(r).to_string(),
            pubdate: ms(pubdate, r),
            moddate: ms(moddate, r),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const RSS: &str = r#"<?xml version="1.0"?>
<rss version="2.0"><channel>
  <title>Acme Wire</title>
  <item>
    <title>Markets rally</title>
    <link>https://acme.example/a</link>
    <description>Stocks up 2%.</description>
    <pubDate>Tue, 21 Jul 2026 10:00:00 GMT</pubDate>
  </item>
  <item>
    <title>Rates hold</title>
    <link>https://acme.example/b</link>
    <description>No change.</description>
    <pubDate>Wed, 22 Jul 2026 10:00:00 GMT</pubDate>
  </item>
</channel></rss>"#;

    const ATOM: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>Beta News</title>
  <entry>
    <title>New listing</title>
    <link href="https://beta.example/x"/>
    <updated>2026-07-20T08:00:00Z</updated>
    <summary>A token lists.</summary>
  </entry>
</feed>"#;

    #[test]
    fn parses_rss_items() {
        let items = parse_feed(RSS.as_bytes(), "https://acme.example/feed").unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Markets rally");
        assert_eq!(items[0].url, "https://acme.example/a");
        assert_eq!(items[0].description, "Stocks up 2%.");
        assert_eq!(items[0].source, "Acme Wire", "source is the feed title");
        assert!(items[0].pubdate.is_some());
    }

    #[test]
    fn parses_atom_entries() {
        let items = parse_feed(ATOM.as_bytes(), "https://beta.example/feed").unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "New listing");
        assert_eq!(items[0].url, "https://beta.example/x");
        assert_eq!(items[0].source, "Beta News");
    }

    #[test]
    fn non_feed_body_is_an_error() {
        let err = parse_feed(b"<html><body>not a feed</body></html>", "https://x/y").unwrap_err();
        assert!(err.to_string().contains("NEWS.PARSE"), "{err}");
    }

    fn item(url: &str, ts: Option<&str>) -> NewsItem {
        NewsItem {
            url: url.into(),
            title: url.into(),
            description: String::new(),
            author: String::new(),
            source: "s".into(),
            pubdate: ts.map(|t| DateTime::parse_from_rfc3339(t).unwrap().with_timezone(&Utc)),
            moddate: None,
        }
    }

    #[test]
    fn dedup_keeps_newest_first_and_drops_repeats() {
        let out = dedup_newest_first(vec![
            item("u1", Some("2026-07-20T00:00:00Z")),
            item("u2", Some("2026-07-22T00:00:00Z")),
            item("u1", Some("2026-07-21T00:00:00Z")), // duplicate url
            item("u3", None),                         // undated sinks last
        ]);
        assert_eq!(
            out.iter().map(|i| i.url.as_str()).collect::<Vec<_>>(),
            vec!["u2", "u1", "u3"],
            "newest first, dup dropped, undated last"
        );
    }

    #[test]
    fn store_round_trips_and_refreshes_by_url() {
        let dir = tempfile::tempdir().unwrap();
        let store = NewsStore::new(dir.path());

        let mut a = item("https://x/a", Some("2026-07-20T00:00:00Z"));
        a.title = "original".into();
        let b = item("https://x/b", Some("2026-07-22T00:00:00Z"));
        assert_eq!(store.write(&[a.clone(), b.clone()]).unwrap(), 2);

        // A re-crawl of `a` with a new title replaces the stored row (same url,
        // same pubdate year), and `b` remains — no duplication.
        let mut a2 = a.clone();
        a2.title = "revised".into();
        a2.moddate = Some(
            DateTime::parse_from_rfc3339("2026-07-21T00:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        );
        store.write(&[a2]).unwrap();

        let all = store.read().unwrap();
        assert_eq!(all.len(), 2, "still two distinct articles");
        // Newest first: b (22nd) then a (20th).
        assert_eq!(all[0].url, "https://x/b");
        let a_row = all.iter().find(|i| i.url == "https://x/a").unwrap();
        assert_eq!(a_row.title, "revised", "re-crawl refreshed the article");
        assert!(a_row.moddate.is_some());
    }

    #[test]
    fn store_partitions_dated_and_undated() {
        let dir = tempfile::tempdir().unwrap();
        let store = NewsStore::new(dir.path());
        store
            .write(&[
                item("https://x/d", Some("2026-01-01T00:00:00Z")),
                item("https://x/u", None),
            ])
            .unwrap();
        assert!(store.root().join("2026.parquet").exists());
        assert!(store.root().join("undated.parquet").exists());
        assert_eq!(store.read().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn fetch_all_aggregates_feeds_and_survives_a_bad_one() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rss"))
            .respond_with(ResponseTemplate::new(200).set_body_string(RSS))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/atom"))
            .respond_with(ResponseTemplate::new(200).set_body_string(ATOM))
            .mount(&server)
            .await;
        // A URL that 404s — fetch_all must skip it, not fail the batch.
        let src = NewsSource::new([
            format!("{}/rss", server.uri()),
            format!("{}/atom", server.uri()),
            format!("{}/missing", server.uri()),
        ]);
        let items = src.fetch_all().await;
        assert_eq!(items.len(), 3, "2 RSS + 1 Atom, the 404 skipped");
        // Newest first: the 22 Jul RSS item leads.
        assert_eq!(items[0].title, "Rates hold");
    }

    #[test]
    fn blank_feed_urls_are_dropped() {
        let src = NewsSource::new(["".into(), "  ".into(), "https://x/feed".into()]);
        assert_eq!(src.feeds(), &["https://x/feed".to_string()]);
    }
}
