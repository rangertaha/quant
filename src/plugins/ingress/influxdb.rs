//! InfluxDB ingress — query and pull time-series data IN from an InfluxDB v2
//! bucket via a Flux query.
//!
//! The dual of the egress sink (`plugins::egress::influxdb`): where that pushes
//! telemetry out, this pulls it (or any series in the bucket) back in — for
//! reading external metrics, or the telemetry this system wrote, into the engine
//! or a tool. It runs a Flux query against `POST /api/v2/query` and parses the
//! annotated-CSV response into typed records.
//!
//! Like every venue adapter here it never panics on a malformed response: a row
//! that does not parse is simply absent from the results. The query token is
//! supplied at construction (read from `QUANT_INFLUXDB_TOKEN` by the caller,
//! never stored in config).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};

use crate::core::{Error, Result};

/// One row of a Flux query result: the column values keyed by column name.
///
/// InfluxDB's annotated CSV names the standard columns `_time`, `_value`,
/// `_field`, `_measurement`, plus any tag columns; the typed accessors cover the
/// common ones and `get` reaches the rest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryRecord {
    columns: BTreeMap<String, String>,
}

impl QueryRecord {
    /// The raw value of a named column, if present.
    pub fn get(&self, column: &str) -> Option<&str> {
        self.columns.get(column).map(String::as_str)
    }

    /// The `_time` column parsed as UTC, if present and RFC3339.
    pub fn time(&self) -> Option<DateTime<Utc>> {
        let t = self.get("_time")?;
        DateTime::parse_from_rfc3339(t)
            .ok()
            .map(|d| d.with_timezone(&Utc))
    }

    /// The `_value` column parsed as f64, if present and numeric.
    pub fn value_f64(&self) -> Option<f64> {
        self.get("_value")?.parse().ok()
    }

    /// The `_field` column (which field this row is a sample of).
    pub fn field(&self) -> Option<&str> {
        self.get("_field")
    }

    /// The `_measurement` column.
    pub fn measurement(&self) -> Option<&str> {
        self.get("_measurement")
    }
}

/// Runs Flux queries against an InfluxDB v2 org and parses the results.
pub struct InfluxDbIngress {
    base: String,
    org: String,
    token: String,
    http: reqwest::Client,
}

impl InfluxDbIngress {
    /// `base` is the server root (e.g. `http://localhost:8086`); `token` is the
    /// v2 API read token, read by name from the environment by the caller.
    pub fn new(base: impl Into<String>, org: impl Into<String>, token: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(concat!("quant/", env!("CARGO_PKG_VERSION")))
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .expect("reqwest client builds with valid settings");
        InfluxDbIngress {
            base: base.into(),
            org: org.into(),
            token: token.into(),
            http,
        }
    }

    /// Run a Flux query and return its rows. A transport failure is
    /// `VenueUnavailable`; a non-2xx is `VenueRejected` with the status and body.
    /// A malformed row is dropped, never a panic.
    pub async fn query(&self, flux: &str) -> Result<Vec<QueryRecord>> {
        let url = reqwest::Url::parse_with_params(
            &format!("{}/api/v2/query", self.base),
            &[("org", self.org.as_str())],
        )
        .map_err(|e| Error::VenueUnavailable(format!("influxdb query url: {e}")))?;

        let resp = self
            .http
            .post(url)
            .header("Authorization", format!("Token {}", self.token))
            // The query travels as a raw Flux body; ask for CSV back.
            .header("Content-Type", "application/vnd.flux")
            .header("Accept", "application/csv")
            .body(flux.to_string())
            .send()
            .await
            .map_err(|e| Error::VenueUnavailable(format!("influxdb query failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let body = resp.text().await.unwrap_or_default();
            return Err(Error::VenueRejected { status, body });
        }
        let text = resp
            .text()
            .await
            .map_err(|e| Error::VenueUnavailable(format!("influxdb query body: {e}")))?;
        Ok(parse_annotated_csv(&text))
    }
}

/// Parse InfluxDB's annotated CSV into records.
///
/// The query API returns `#datatype`/`#group`/`#default` annotation lines, then a
/// header row of column names, then data rows — and a blank line begins a new
/// table (a fresh header). Annotation lines are skipped; each data row maps to
/// the current header by position. The unnamed leading marker column is dropped.
fn parse_annotated_csv(text: &str) -> Vec<QueryRecord> {
    let mut records = Vec::new();
    let mut header: Option<Vec<String>> = None;
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() {
            // Blank line: the next non-annotation row is a new table's header.
            header = None;
            continue;
        }
        if line.starts_with('#') {
            continue; // annotation line
        }
        let cols = parse_csv_line(line);
        match &header {
            None => header = Some(cols),
            Some(h) => {
                let mut columns = BTreeMap::new();
                for (i, name) in h.iter().enumerate() {
                    if name.is_empty() {
                        continue; // the leading result/annotation marker column
                    }
                    if let Some(v) = cols.get(i) {
                        columns.insert(name.clone(), v.clone());
                    }
                }
                records.push(QueryRecord { columns });
            }
        }
    }
    records
}

/// Split one CSV line into fields, honoring RFC4180 double-quoting: a field may
/// be wrapped in `"` to contain commas or quotes, and `""` inside a quoted field
/// is a literal quote.
fn parse_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    cur.push('"');
                    chars.next();
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(c);
            }
        } else {
            match c {
                '"' => in_quotes = true,
                ',' => fields.push(std::mem::take(&mut cur)),
                _ => cur.push(c),
            }
        }
    }
    fields.push(cur);
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_csv_line_handles_quotes_commas_and_escapes() {
        assert_eq!(parse_csv_line("a,b,c"), vec!["a", "b", "c"]);
        assert_eq!(
            parse_csv_line(r#"a,"b,c",d"#),
            vec!["a", "b,c", "d"],
            "a quoted field keeps its comma"
        );
        assert_eq!(
            parse_csv_line(r#""he said ""hi""",x"#),
            vec![r#"he said "hi""#, "x"],
            "doubled quotes are one literal quote"
        );
        assert_eq!(parse_csv_line(",a,"), vec!["", "a", ""], "empty fields");
    }

    /// A representative annotated-CSV response from the Flux query API.
    const SAMPLE: &str = "\
#datatype,string,long,dateTime:RFC3339,dateTime:RFC3339,dateTime:RFC3339,double,string,string
#group,false,false,true,true,false,false,true,true
#default,_result,,,,,,,
,result,table,_start,_stop,_time,_value,_field,_measurement
,,0,2024-01-01T00:00:00Z,2024-01-01T01:00:00Z,2024-01-01T00:30:00Z,10250.5,equity,account
,,0,2024-01-01T00:00:00Z,2024-01-01T01:00:00Z,2024-01-01T00:31:00Z,10300,equity,account
";

    #[test]
    fn parse_annotated_csv_extracts_typed_records() {
        let records = parse_annotated_csv(SAMPLE);
        assert_eq!(records.len(), 2);
        let first = &records[0];
        assert_eq!(first.measurement(), Some("account"));
        assert_eq!(first.field(), Some("equity"));
        assert_eq!(first.value_f64(), Some(10250.5));
        assert_eq!(
            first.time().unwrap().to_rfc3339(),
            "2024-01-01T00:30:00+00:00"
        );
        // The unnamed leading marker column is not surfaced.
        assert!(first.get("").is_none());
        assert_eq!(records[1].value_f64(), Some(10300.0));
    }

    #[test]
    fn a_blank_line_starts_a_new_table_with_its_own_header() {
        let two_tables = "\
#datatype,string,long,double
,result,table,_value
,,0,1.0

#datatype,string,long,string
,result,table,note
,,1,hello
";
        let records = parse_annotated_csv(two_tables);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].value_f64(), Some(1.0));
        assert_eq!(records[1].get("note"), Some("hello"));
    }

    // -- the delivered query, against a mock InfluxDB (wiremock) ---------------
    use wiremock::matchers::{body_string_contains, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn a_flux_query_posts_with_auth_and_parses_the_csv() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/query"))
            .and(query_param("org", "my-org"))
            .and(header("authorization", "Token read-token"))
            .and(header("content-type", "application/vnd.flux"))
            .and(body_string_contains("from(bucket:"))
            .respond_with(ResponseTemplate::new(200).set_body_string(SAMPLE))
            .expect(1)
            .mount(&server)
            .await;

        let client = InfluxDbIngress::new(server.uri(), "my-org", "read-token");
        let rows = client
            .query(r#"from(bucket:"quant") |> range(start:-1h)"#)
            .await
            .expect("a 2xx returns parsed rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].value_f64(), Some(10250.5));
    }

    #[tokio::test]
    async fn a_non_2xx_query_is_a_rejection_with_status_and_body() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v2/query"))
            .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
            .mount(&server)
            .await;
        let client = InfluxDbIngress::new(server.uri(), "o", "bad-token");
        match client.query("from(bucket:\"q\")").await.unwrap_err() {
            Error::VenueRejected { status, body } => {
                assert_eq!(status, 401);
                assert!(body.contains("unauthorized"), "body: {body}");
            }
            other => panic!("expected VenueRejected, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_unreachable_server_is_venue_unavailable() {
        let client = InfluxDbIngress::new("http://127.0.0.1:1", "o", "t");
        match client.query("from(bucket:\"q\")").await.unwrap_err() {
            Error::VenueUnavailable(msg) => assert!(msg.contains("influxdb query failed")),
            other => panic!("expected VenueUnavailable, got {other:?}"),
        }
    }
}
