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

use arrow::array::{Array, ArrayRef, Float64Array, Int64Array, StringArray};
use arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use arrow::record_batch::RecordBatch;
use chrono::{DateTime, Datelike, Utc};
use feed_rs::parser;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use parquet::arrow::ArrowWriter;
use parquet::basic::Compression;
use parquet::file::properties::WriterProperties;

use crate::core::{Error, Result};

/// One normalized news article. `url` is the identity — items dedup on it across
/// feeds and re-crawls.
#[derive(Debug, Clone, PartialEq)]
pub struct NewsItem {
    /// Canonical link to the article (the identity key).
    pub url: String,
    /// Headline.
    pub title: String,
    /// Summary/description (from the feed or the page's og:description).
    pub description: String,
    /// Main article text, boilerplate removed (from a crawled HTML page; empty
    /// when the source is a feed that carried no full content).
    pub body: String,
    /// Author(s), comma-joined, or empty when the source named none.
    pub author: String,
    /// VADER compound sentiment over the headline + description, in `[-1, 1]`
    /// (negative … positive); `0.0` when there was no text to score.
    pub sentiment: f64,
    /// The feed's/site's title, or the URL host when it has none.
    pub source: String,
    /// Publication time, if the source carried one.
    pub pubdate: Option<DateTime<Utc>>,
    /// Last-modified time, if the source carried one.
    pub moddate: Option<DateTime<Utc>>,
}

/// The process-wide VADER analyzer (loads its lexicon once).
fn analyzer() -> &'static vader_sentiment::SentimentIntensityAnalyzer<'static> {
    use std::sync::OnceLock;
    static A: OnceLock<vader_sentiment::SentimentIntensityAnalyzer<'static>> = OnceLock::new();
    A.get_or_init(vader_sentiment::SentimentIntensityAnalyzer::new)
}

/// The VADER compound sentiment of `text`, in `[-1, 1]`; `0.0` for empty text.
fn score_sentiment(text: &str) -> f64 {
    if text.trim().is_empty() {
        return 0.0;
    }
    analyzer()
        .polarity_scores(text)
        .get("compound")
        .copied()
        .unwrap_or(0.0)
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

    /// Crawl ONE configured URL. It may be a feed (RSS/Atom/JSON) or a news-site
    /// article page: the body is parsed as a feed first, and if that is not a
    /// feed it is treated as an HTML article and its metadata + main text
    /// extracted. Errors only on a transport failure or unparseable content.
    pub async fn crawl(&self, url: &str) -> Result<Vec<NewsItem>> {
        let body = self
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
        // If it parses as a feed it IS a feed — return its items (even zero: a
        // feed whose entries lack links is still a feed, not an HTML article to
        // scrape). Only a genuine parse failure falls through to article
        // extraction.
        match parse_feed(&body, url) {
            Ok(items) => Ok(items),
            Err(_) => {
                let html = String::from_utf8_lossy(&body);
                Ok(extract_article(&html, url)?.into_iter().collect())
            }
        }
    }

    /// Crawl every configured URL, aggregate, dedup by URL, newest first. A URL
    /// that fails is logged and skipped — one broken source never sinks the batch.
    pub async fn fetch_all(&self) -> Vec<NewsItem> {
        let mut items = Vec::new();
        for url in &self.feeds {
            match self.crawl(url).await {
                Ok(mut v) => items.append(&mut v),
                Err(e) => tracing::warn!("skipping news source: {e}"),
            }
        }
        dedup_newest_first(items)
    }
}

/// Extract a single [`NewsItem`] from a news-site HTML page — the Rust-native
/// equivalent of Trafilatura: `scraper` reads the Open Graph / `article:` /
/// standard meta tags for the metadata, and `readability` extracts the main
/// article text (boilerplate removed). Sentiment is scored over title +
/// description. `page_url` is the fetched URL, used when the page names no
/// canonical one.
fn extract_article(html: &str, page_url: &str) -> Result<Option<NewsItem>> {
    use scraper::{Html, Selector};

    let doc = Html::parse_document(html);
    // `<meta property=..>`/`<meta name=..>` content, first match.
    let meta = |key: &str| -> Option<String> {
        for attr in ["property", "name", "itemprop"] {
            let sel = Selector::parse(&format!("meta[{attr}=\"{key}\"]")).ok()?;
            if let Some(v) = doc.select(&sel).find_map(|e| e.value().attr("content")) {
                if !v.trim().is_empty() {
                    return Some(v.trim().to_string());
                }
            }
        }
        None
    };
    let first = |keys: &[&str]| keys.iter().find_map(|k| meta(k));

    let doc_title = Selector::parse("title")
        .ok()
        .and_then(|s| doc.select(&s).next().map(|e| e.text().collect::<String>()))
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty());
    let canonical = Selector::parse("link[rel=\"canonical\"]")
        .ok()
        .and_then(|s| {
            doc.select(&s)
                .find_map(|e| e.value().attr("href").map(String::from))
        });

    let title = first(&["og:title", "twitter:title"])
        .or(doc_title)
        .unwrap_or_default();
    let url = first(&["og:url"])
        .or(canonical)
        .unwrap_or_else(|| page_url.to_string());
    let description =
        first(&["og:description", "description", "twitter:description"]).unwrap_or_default();
    let author = first(&[
        "author",
        "article:author",
        "og:article:author",
        "dc.creator",
    ])
    .unwrap_or_default();
    let pubdate = first(&[
        "article:published_time",
        "og:article:published_time",
        "date",
        "dc.date",
    ])
    .and_then(|s| parse_dt(&s));
    let moddate = first(&["article:modified_time", "og:updated_time"]).and_then(|s| parse_dt(&s));
    let source = first(&["og:site_name"]).unwrap_or_else(|| host_of(page_url));

    // Main article text (boilerplate removed). A failure here is non-fatal — we
    // still have the metadata — so the body just stays empty.
    let body = reqwest::Url::parse(page_url)
        .ok()
        .and_then(|u| readability::extractor::extract(&mut html.as_bytes(), &u).ok())
        .map(|p| p.text)
        .unwrap_or_default();

    // A page with no headline AND no extractable body is not an article (a
    // paywall stub, a JS shell, a redirect) — drop it rather than persist a
    // contentless row keyed by the fetched URL.
    if title.trim().is_empty() && body.trim().is_empty() {
        return Ok(None);
    }

    let sentiment = score_sentiment(&format!("{title}. {description}"));
    Ok(Some(NewsItem {
        url,
        title,
        description,
        body,
        author,
        sentiment,
        source,
        pubdate,
        moddate,
    }))
}

/// Parse a feed/meta timestamp: RFC 3339 first (the common `article:*` form),
/// then RFC 2822 (`pubDate`).
fn parse_dt(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s.trim())
        .or_else(|_| DateTime::parse_from_rfc2822(s.trim()))
        .ok()
        .map(|d| d.with_timezone(&Utc))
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
            let title = e.title.map(|t| t.content).unwrap_or_default();
            let description = e.summary.map(|t| t.content).unwrap_or_default();
            // Some feeds embed the full article; others only a summary.
            let body = e.content.and_then(|c| c.body).unwrap_or_default();
            let sentiment = score_sentiment(&format!("{title}. {description}"));
            Some(NewsItem {
                url: link,
                title,
                description,
                body,
                author,
                sentiment,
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

    /// Persist `items`, merging with what is already stored. A re-crawl refreshes
    /// an article (updated `moddate`/`description`) instead of duplicating it,
    /// even if its `pubdate` — and thus its partition — changed between crawls.
    /// Returns the number of distinct articles now stored across all partitions.
    pub fn write(&self, items: &[NewsItem]) -> Result<usize> {
        if items.is_empty() {
            return Ok(self.read()?.len());
        }
        let incoming_urls: std::collections::HashSet<&str> =
            items.iter().map(|i| i.url.as_str()).collect();

        // STEP 1 — evict every incoming URL from ALL existing partitions. An
        // article whose pubdate year changed would otherwise leave a stale copy
        // in its old partition; on read, dedup-by-newest-pubdate could then keep
        // the STALE row and shadow this refresh. So a URL lives in exactly one
        // partition — the one its current pubdate selects below.
        for path in self.partitions()? {
            let existing = self.read_file(&path)?;
            let kept: Vec<NewsItem> = existing
                .iter()
                .filter(|i| !incoming_urls.contains(i.url.as_str()))
                .cloned()
                .collect();
            if kept.len() != existing.len() {
                if kept.is_empty() {
                    let _ = std::fs::remove_file(&path);
                } else {
                    self.write_file(&path, &kept)?;
                }
            }
        }

        // STEP 2 — insert each incoming item into its current pubdate-year
        // partition (now free of that URL), incoming-first so a within-batch
        // duplicate keeps the first occurrence.
        let mut by_year: BTreeMap<Option<i32>, Vec<NewsItem>> = BTreeMap::new();
        for it in items {
            by_year
                .entry(it.pubdate.map(|d| d.year()))
                .or_default()
                .push(it.clone());
        }
        for (year, incoming) in by_year {
            let path = self.file(year);
            let mut merged = incoming;
            merged.extend(self.read_file(&path)?);
            let mut seen = std::collections::HashSet::new();
            merged.retain(|i| seen.insert(i.url.clone()));
            std::fs::create_dir_all(path.parent().expect("file has a parent"))?;
            self.write_file(&path, &merged)?;
        }
        Ok(self.read()?.len())
    }

    /// The parquet partition files, sorted.
    fn partitions(&self) -> Result<Vec<PathBuf>> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let mut files: Vec<_> = std::fs::read_dir(&self.root)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "parquet"))
            .collect();
        files.sort();
        Ok(files)
    }

    /// Every stored article, newest first.
    pub fn read(&self) -> Result<Vec<NewsItem>> {
        let mut out = Vec::new();
        for path in self.partitions()? {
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
        Field::new("body", DataType::Utf8, false),
        Field::new("author", DataType::Utf8, false),
        Field::new("sentiment", DataType::Float64, false),
        Field::new("source", DataType::Utf8, false),
        Field::new("pubdate_ms", DataType::Int64, true),
        Field::new("moddate_ms", DataType::Int64, true),
    ]))
}

fn items_to_batch(items: &[NewsItem]) -> Result<RecordBatch> {
    let url: Vec<&str> = items.iter().map(|i| i.url.as_str()).collect();
    let title: Vec<&str> = items.iter().map(|i| i.title.as_str()).collect();
    let desc: Vec<&str> = items.iter().map(|i| i.description.as_str()).collect();
    let body: Vec<&str> = items.iter().map(|i| i.body.as_str()).collect();
    let author: Vec<&str> = items.iter().map(|i| i.author.as_str()).collect();
    let sentiment: Vec<f64> = items.iter().map(|i| i.sentiment).collect();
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
        Arc::new(StringArray::from(body)),
        Arc::new(StringArray::from(author)),
        Arc::new(Float64Array::from(sentiment)),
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
    if batch.num_columns() != 9 {
        return Err(schema_err());
    }
    let (url, title, desc, body, author, source) = (
        str_col(0)?,
        str_col(1)?,
        str_col(2)?,
        str_col(3)?,
        str_col(4)?,
        str_col(6)?,
    );
    let sentiment = batch
        .column(5)
        .as_any()
        .downcast_ref::<Float64Array>()
        .ok_or_else(schema_err)?;
    let (pubdate, moddate) = (i64_col(7)?, i64_col(8)?);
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
            body: body.value(r).to_string(),
            author: author.value(r).to_string(),
            sentiment: sentiment.value(r),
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

    const ARTICLE: &str = r#"<!doctype html><html><head>
      <title>Fallback Title</title>
      <meta property="og:title" content="Chip maker soars on record demand">
      <meta property="og:description" content="Shares jump after a stellar outlook.">
      <meta property="og:url" content="https://news.example/story-1">
      <meta property="og:site_name" content="Example News">
      <meta name="author" content="Jane Reporter">
      <meta property="article:published_time" content="2026-07-21T14:30:00Z">
      <meta property="article:modified_time" content="2026-07-21T16:00:00Z">
      </head><body>
      <article><p>The company reported blowout earnings and raised guidance,
      delighting investors across the sector.</p></article>
      </body></html>"#;

    #[test]
    fn extract_article_reads_meta_and_scores_sentiment() {
        let it = extract_article(ARTICLE, "https://news.example/story-1?utm=x")
            .unwrap()
            .expect("a titled article is kept");
        assert_eq!(
            it.title, "Chip maker soars on record demand",
            "og:title wins over <title>"
        );
        assert_eq!(it.url, "https://news.example/story-1");
        assert_eq!(it.description, "Shares jump after a stellar outlook.");
        assert_eq!(it.author, "Jane Reporter");
        assert_eq!(it.source, "Example News");
        assert_eq!(
            it.pubdate,
            Some(
                DateTime::parse_from_rfc3339("2026-07-21T14:30:00Z")
                    .unwrap()
                    .with_timezone(&Utc)
            )
        );
        assert!(it.moddate.is_some());
        // A clearly positive headline scores positive.
        assert!(
            it.sentiment > 0.2,
            "positive sentiment, got {}",
            it.sentiment
        );
    }

    #[test]
    fn extract_article_falls_back_to_the_page_url_and_title() {
        let it = extract_article(
            "<html><head><title>Bare</title></head><body>x</body></html>",
            "https://x/z",
        )
        .unwrap()
        .expect("has a title");
        assert_eq!(it.title, "Bare");
        assert_eq!(
            it.url, "https://x/z",
            "no og:url/canonical → the fetched URL"
        );
    }

    #[test]
    fn extract_article_drops_a_titleless_bodyless_page() {
        // A JS shell / paywall stub with no title and nothing readable is not an
        // article — it must not produce a contentless row.
        let it =
            extract_article("<html><head></head><body></body></html>", "https://x/stub").unwrap();
        assert!(it.is_none(), "a contentless page is dropped");
    }

    #[test]
    fn store_write_moves_an_article_across_partitions_on_a_pubdate_change() {
        let dir = tempfile::tempdir().unwrap();
        let store = NewsStore::new(dir.path());
        // First crawl: pubdate in 2026.
        let mut a = item("https://x/a", Some("2026-03-01T00:00:00Z"));
        a.title = "original".into();
        store.write(&[a.clone()]).unwrap();
        assert!(store.root().join("2026.parquet").exists());

        // Re-crawl: the feed CORRECTED the date back to 2025 and revised the
        // title. The article must move partitions AND refresh — not leave a
        // stale 2026 copy that shadows it on read.
        let mut a2 = item("https://x/a", Some("2025-12-31T00:00:00Z"));
        a2.title = "revised".into();
        store.write(&[a2]).unwrap();

        let all = store.read().unwrap();
        assert_eq!(all.len(), 1, "still exactly one article, no stale copy");
        assert_eq!(
            all[0].title, "revised",
            "the refresh won, not the stale row"
        );
        assert!(
            !store.root().join("2026.parquet").exists(),
            "empty old partition removed"
        );
    }

    #[test]
    fn sentiment_is_signed_and_bounded() {
        assert!(score_sentiment("great wonderful excellent rally") > 0.3);
        assert!(score_sentiment("terrible crash disaster losses") < -0.3);
        assert_eq!(score_sentiment("   "), 0.0);
    }

    fn item(url: &str, ts: Option<&str>) -> NewsItem {
        NewsItem {
            url: url.into(),
            title: url.into(),
            description: String::new(),
            body: String::new(),
            author: String::new(),
            sentiment: 0.0,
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
