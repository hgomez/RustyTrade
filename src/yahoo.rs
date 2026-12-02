//! Yahoo Finance implementation of the [`MarketProvider`] trait.
//!
//! Quotes and candle series come from the public chart endpoint
//! `https://query1.finance.yahoo.com/v8/finance/chart/{symbol}`, which serves
//! live market metadata without authentication (no cookie/crumb dance, unlike
//! the `v7/finance/quote` endpoint). Symbol search and news come from the
//! public `v1/finance/search` endpoint. See `docs/DECISIONS.md` (D-002, D-015).

use crate::provider::{
    Candle, MarketProvider, NewsItem, Quote, Range, SymbolMatch, USER_AGENT, agent,
};
use serde::Deserialize;

/// The Yahoo Finance market-data source. Stateless; the HTTP agent is shared.
#[derive(Clone, Copy, Debug, Default)]
pub struct Yahoo;

impl Yahoo {
    pub fn new() -> Self {
        Yahoo
    }
}

impl MarketProvider for Yahoo {
    fn name(&self) -> &'static str {
        "Yahoo Finance"
    }

    fn fetch_quote(&self, symbol: &str) -> Result<Quote, String> {
        fetch_chart_payload(symbol, &Range::Day1).and_then(|body| parse(&body, symbol))
    }

    fn fetch_candles(&self, symbol: &str, range: &Range) -> Result<Vec<Candle>, String> {
        fetch_chart_payload(symbol, range).and_then(|body| parse_candles(&body, symbol))
    }

    fn search_symbols(&self, query: &str) -> Result<Vec<SymbolMatch>, String> {
        let url = format!(
            "https://query1.finance.yahoo.com/v1/finance/search?q={}&quotesCount=10&newsCount=0",
            encode_symbol(query)
        );
        let mut response = agent()
            .get(&url)
            .header("User-Agent", USER_AGENT)
            .call()
            .map_err(|e| format!("search request failed for {query}: {e}"))?;
        let data: SearchResponse = response
            .body_mut()
            .read_json()
            .map_err(|e| format!("invalid search response for {query}: {e}"))?;
        Ok(parse_symbol_matches(data))
    }

    fn fetch_news(&self, symbol: &str) -> Result<Vec<NewsItem>, String> {
        let url = format!(
            "https://query1.finance.yahoo.com/v1/finance/search?q={}&newsCount=10&quotesCount=0",
            encode_symbol(symbol)
        );
        let mut response = agent()
            .get(&url)
            .header("User-Agent", USER_AGENT)
            .call()
            .map_err(|e| format!("news request failed for {symbol}: {e}"))?;
        let data: SearchResponse = response
            .body_mut()
            .read_json()
            .map_err(|e| format!("invalid news response for {symbol}: {e}"))?;
        Ok(parse_news(data, symbol))
    }
}

// --- Range → query parameters -------------------------------------------------

impl Range {
    /// `(range, interval)` query parameters for the Yahoo presets.
    fn preset_params(&self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            Range::Day1 => ("1d", "5m"),
            Range::Day5 => ("5d", "15m"),
            Range::Month1 => ("1mo", "1d"),
            Range::Month6 => ("6mo", "1d"),
            Range::Ytd => ("ytd", "1d"),
            Range::Year1 => ("1y", "1d"),
            Range::Year5 => ("5y", "1wk"),
            Range::Custom { .. } | Range::Window { .. } => return None,
        })
    }

    /// The query string appended to the chart endpoint for this range.
    fn url_query(&self) -> String {
        if let Some((range, interval)) = self.preset_params() {
            return format!("range={range}&interval={interval}");
        }
        // Day bounds become second bounds (inclusive days); a drag selection is
        // already in seconds.
        let (from_ts, to_ts) = match self {
            Range::Custom { from_days, to_days } => {
                (*from_days * 86_400, (*to_days + 1) * 86_400 - 1)
            }
            Range::Window { from_ts, to_ts } => (*from_ts, *to_ts),
            _ => unreachable!("preset ranges are handled above"),
        };
        // Granularity grows with the span so long custom windows stay readable and small.
        let span_days = (to_ts - from_ts) / 86_400;
        let interval = if span_days <= 5 {
            "15m"
        } else if span_days <= 180 {
            "1d"
        } else {
            "1wk"
        };
        format!("period1={from_ts}&period2={to_ts}&interval={interval}")
    }
}

// --- Wire format --------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct ChartResponse {
    chart: ChartEnvelope,
}

#[derive(Debug, Deserialize)]
struct ChartEnvelope {
    /// Yahoo returns `"result": null` on errors; accept both `null` and a missing key.
    #[serde(default, deserialize_with = "null_to_empty_vec")]
    result: Vec<ChartResult>,
    error: Option<ChartError>,
}

fn null_to_empty_vec<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Deserialize)]
struct ChartError {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChartResult {
    meta: Meta,
    #[serde(default)]
    timestamp: Option<Vec<i64>>,
    indicators: Option<Indicators>,
}

#[derive(Debug, Deserialize)]
struct Indicators {
    #[serde(default)]
    quote: Vec<QuoteSeries>,
}

#[derive(Debug, Deserialize)]
struct QuoteSeries {
    open: Option<Vec<Option<f64>>>,
    high: Option<Vec<Option<f64>>>,
    low: Option<Vec<Option<f64>>>,
    close: Option<Vec<Option<f64>>>,
    volume: Option<Vec<Option<f64>>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    symbol: Option<String>,
    long_name: Option<String>,
    short_name: Option<String>,
    currency: Option<String>,
    full_exchange_name: Option<String>,
    regular_market_price: Option<f64>,
    chart_previous_close: Option<f64>,
    previous_close: Option<f64>,
    regular_market_day_low: Option<f64>,
    regular_market_day_high: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(default)]
    news: Vec<NewsEntry>,
    #[serde(default)]
    quotes: Vec<QuoteEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuoteEntry {
    symbol: Option<String>,
    // Yahoo sends the lowercase `shortname`/`longname` here (the camelCase variants are
    // accepted for robustness).
    #[serde(default, rename = "shortname", alias = "shortName")]
    short_name: Option<String>,
    #[serde(default, rename = "longname", alias = "longName")]
    long_name: Option<String>,
    exchange: Option<String>,
    quote_type: Option<String>,
}

/// Quote types a user can reasonably watch; everything else (options, futures, …) is
/// filtered out of label searches.
const WATCHABLE_TYPES: [&str; 6] = [
    "EQUITY",
    "ETF",
    "INDEX",
    "CRYPTOCURRENCY",
    "CURRENCY",
    "MUTUALFUND",
];

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewsEntry {
    title: Option<String>,
    publisher: Option<String>,
    link: Option<String>,
    provider_publish_time: Option<i64>,
}

// --- Fetching and parsing ------------------------------------------------------

/// Percent-encodes a symbol for use as a URL path segment (`^FCHI` → `%5EFCHI`).
fn encode_symbol(symbol: &str) -> String {
    let mut out = String::with_capacity(symbol.len());
    for byte in symbol.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn fetch_chart_payload(symbol: &str, range: &Range) -> Result<ChartResponse, String> {
    let url = format!(
        "https://query1.finance.yahoo.com/v8/finance/chart/{}?{}",
        encode_symbol(symbol),
        range.url_query()
    );
    let mut response = agent()
        .get(&url)
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| format!("request failed for {symbol}: {e}"))?;
    response
        .body_mut()
        .read_json::<ChartResponse>()
        .map_err(|e| format!("invalid response for {symbol}: {e}"))
}

/// Parses a decoded chart payload into an OHLC series (points without a close are
/// dropped; a missing open/high/low mirrors the close so the close scale stays exact
/// and patterns simply see a doji; a missing volume reads 0, as on indices).
fn parse_candles(data: &ChartResponse, requested: &str) -> Result<Vec<Candle>, String> {
    if let Some(error) = &data.chart.error {
        return Err(format!(
            "Yahoo error for {requested}: {} ({})",
            error.code.as_deref().unwrap_or("unknown code"),
            error.description.as_deref().unwrap_or("no description")
        ));
    }
    let result = data
        .chart
        .result
        .first()
        .ok_or_else(|| format!("no data for {requested} (unknown or delisted symbol)"))?;
    let Some(timestamps) = &result.timestamp else {
        return Err(format!("no time series for {requested}"));
    };
    let closes = result
        .indicators
        .as_ref()
        .and_then(|i| i.quote.first())
        .and_then(|q| q.close.as_ref())
        .ok_or_else(|| format!("no price series for {requested}"))?;
    let quote_series = result.indicators.as_ref().and_then(|i| i.quote.first());
    let opens = quote_series.and_then(|q| q.open.as_ref());
    let highs = quote_series.and_then(|q| q.high.as_ref());
    let lows = quote_series.and_then(|q| q.low.as_ref());
    let volumes = quote_series.and_then(|q| q.volume.as_ref());
    let field = |series: Option<&Vec<Option<f64>>>, index: usize| {
        series.and_then(|s| s.get(index)).and_then(|v| *v)
    };

    let candles: Vec<Candle> = timestamps
        .iter()
        .enumerate()
        .filter_map(|(index, &time)| {
            let close = closes.get(index).and_then(|v| *v)?;
            let open = field(opens, index).unwrap_or(close);
            let high = field(highs, index).unwrap_or(close);
            let low = field(lows, index).unwrap_or(close);
            let volume = field(volumes, index).unwrap_or(0.0);
            Some(Candle {
                time,
                open,
                high,
                low,
                close,
                volume,
            })
        })
        .collect();
    if candles.is_empty() {
        return Err(format!("empty series for {requested}"));
    }
    Ok(candles)
}

/// Parses an already-decoded chart payload into a [`Quote`].
fn parse(data: &ChartResponse, requested: &str) -> Result<Quote, String> {
    if let Some(error) = &data.chart.error {
        return Err(format!(
            "Yahoo error for {requested}: {} ({})",
            error.code.as_deref().unwrap_or("unknown code"),
            error.description.as_deref().unwrap_or("no description")
        ));
    }
    let result = data
        .chart
        .result
        .first()
        .ok_or_else(|| format!("no data for {requested} (unknown or delisted symbol)"))?;
    let meta = &result.meta;

    let price = meta
        .regular_market_price
        .ok_or_else(|| format!("no market price for {requested}"))?;

    let previous_close = meta.chart_previous_close.or(meta.previous_close);
    let (change, change_pct) = match previous_close {
        Some(prev) if prev != 0.0 => {
            let change = price - prev;
            (Some(change), Some(change / prev * 100.0))
        }
        _ => (None, None),
    };

    let symbol = meta.symbol.clone().unwrap_or_else(|| requested.to_string());
    let name = meta
        .long_name
        .clone()
        .or_else(|| meta.short_name.clone())
        .unwrap_or_else(|| symbol.clone());

    Ok(Quote {
        symbol,
        name,
        currency: meta.currency.clone().unwrap_or_default(),
        exchange: meta.full_exchange_name.clone().unwrap_or_default(),
        price,
        previous_close,
        change,
        change_pct,
        day_low: meta.regular_market_day_low,
        day_high: meta.regular_market_day_high,
    })
}

/// Parses a decoded search payload into watchable symbol suggestions.
fn parse_symbol_matches(data: SearchResponse) -> Vec<SymbolMatch> {
    data.quotes
        .into_iter()
        .filter_map(|entry| {
            let symbol = entry.symbol?;
            let quote_type = entry.quote_type.unwrap_or_default();
            if !WATCHABLE_TYPES.contains(&quote_type.as_str()) {
                return None;
            }
            Some(SymbolMatch {
                symbol,
                name: entry.long_name.or(entry.short_name).unwrap_or_default(),
                exchange: entry.exchange.unwrap_or_default(),
            })
        })
        .collect()
}

/// Parses a decoded search payload; entries without a title or link are dropped.
fn parse_news(data: SearchResponse, requested: &str) -> Vec<NewsItem> {
    data.news
        .into_iter()
        .filter_map(|entry| {
            let title = entry.title?;
            let link = entry.link?;
            Some(NewsItem {
                title,
                publisher: entry.publisher.unwrap_or_default(),
                link,
                time: entry.provider_publish_time.unwrap_or(0),
            })
        })
        .inspect(|item| {
            if item.time == 0 {
                eprintln!("rustytrade: news item for {requested} has no publish time");
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time;

    fn parse_str(json: &str, requested: &str) -> Result<Quote, String> {
        let data: ChartResponse =
            serde_json::from_str(json).map_err(|e| format!("fixture is not valid JSON: {e}"))?;
        parse(&data, requested)
    }

    const SAMPLE: &str = r#"{
        "chart": {
            "result": [{
                "meta": {
                    "currency": "USD",
                    "symbol": "AAPL",
                    "fullExchangeName": "NasdaqGS",
                    "longName": "Apple Inc.",
                    "regularMarketPrice": 358.54,
                    "chartPreviousClose": 354.83,
                    "regularMarketDayHigh": 359.5,
                    "regularMarketDayLow": 355.64
                }
            }],
            "error": null
        }
    }"#;

    #[test]
    fn parses_a_full_sample() {
        let quote = parse_str(SAMPLE, "AAPL").expect("parses");
        assert_eq!(quote.symbol, "AAPL");
        assert_eq!(quote.name, "Apple Inc.");
        assert_eq!(quote.currency, "USD");
        assert_eq!(quote.exchange, "NasdaqGS");
        assert!((quote.price - 358.54).abs() < 1e-9);
        assert!((quote.change.unwrap() - 3.71).abs() < 1e-9);
        assert!((quote.change_pct.unwrap() - 3.71 / 354.83 * 100.0).abs() < 1e-9);
        assert_eq!(quote.day_low, Some(355.64));
        assert_eq!(quote.day_high, Some(359.5));
    }

    #[test]
    fn falls_back_to_previous_close_when_chart_previous_close_is_missing() {
        let json = r#"{
            "chart": { "result": [{ "meta": {
                "symbol": "AAPL", "regularMarketPrice": 100.0, "previousClose": 125.0
            }}], "error": null }
        }"#;
        let quote = parse_str(json, "AAPL").expect("parses");
        assert_eq!(quote.previous_close, Some(125.0));
        assert!((quote.change.unwrap() - (-25.0)).abs() < 1e-9);
    }

    #[test]
    fn reports_the_yahoo_error_envelope() {
        let json = r#"{
            "chart": {
                "result": null,
                "error": { "code": "Not Found", "description": "No data found, symbol may be delisted" }
            }
        }"#;
        let error = parse_str(json, "BOGUS").expect_err("errors");
        assert!(error.contains("No data found"), "{error}");
    }

    #[test]
    fn reports_an_empty_result_as_an_unknown_symbol() {
        let json = r#"{ "chart": { "result": [], "error": null } }"#;
        let error = parse_str(json, "BOGUS").expect_err("errors");
        assert!(error.contains("no data for BOGUS"), "{error}");
    }

    #[test]
    fn reports_a_missing_market_price() {
        let json = r#"{ "chart": { "result": [{ "meta": { "symbol": "X" } }], "error": null } }"#;
        let error = parse_str(json, "X").expect_err("errors");
        assert!(error.contains("no market price"), "{error}");
    }

    #[test]
    fn url_encodes_special_characters() {
        assert_eq!(encode_symbol("^FCHI"), "%5EFCHI");
        assert_eq!(encode_symbol("BTC-EUR"), "BTC-EUR");
        assert_eq!(encode_symbol("BRK-B"), "BRK-B");
    }

    #[test]
    #[ignore = "network"]
    fn fetches_a_live_quote() {
        let quote = Yahoo.fetch_quote("AAPL").expect("live quote");
        assert!(quote.price > 0.0, "{quote:?}");
        let cac = Yahoo.fetch_quote("^FCHI").expect("live index quote");
        assert_eq!(cac.symbol, "^FCHI");
    }

    const SERIES: &str = r#"{
        "chart": {
            "result": [{
                "meta": { "symbol": "AAPL" },
                "timestamp": [100, 200, 300, 400],
                "indicators": { "quote": [{ "close": [100.0, null, 102.5, 101.0] }] }
            }],
            "error": null
        }
    }"#;

    #[test]
    fn parses_a_close_series_dropping_null_points() {
        let data: ChartResponse = serde_json::from_str(SERIES).expect("fixture");
        let candles = parse_candles(&data, "AAPL").expect("series");
        assert_eq!(
            candles,
            vec![
                Candle {
                    time: 100,
                    open: 100.0,
                    high: 100.0,
                    low: 100.0,
                    close: 100.0,
                    volume: 0.0
                },
                Candle {
                    time: 300,
                    open: 102.5,
                    high: 102.5,
                    low: 102.5,
                    close: 102.5,
                    volume: 0.0
                },
                Candle {
                    time: 400,
                    open: 101.0,
                    high: 101.0,
                    low: 101.0,
                    close: 101.0,
                    volume: 0.0
                },
            ]
        );
    }

    #[test]
    fn parses_an_ohlc_series_mirroring_missing_fields() {
        let json = r#"{
            "chart": {
                "result": [{
                    "meta": { "symbol": "AAPL" },
                    "timestamp": [100, 200, 300],
                    "indicators": { "quote": [{
                        "open": [99.0, null, 102.0],
                        "high": [101.0, 103.0, null],
                        "low": [98.0, 100.0, null],
                        "close": [100.0, 102.5, 101.0]
                    }] }
                }],
                "error": null
            }
        }"#;
        let data: ChartResponse = serde_json::from_str(json).expect("fixture");
        let candles = parse_candles(&data, "AAPL").expect("series");
        assert_eq!(
            candles,
            vec![
                Candle {
                    time: 100,
                    open: 99.0,
                    high: 101.0,
                    low: 98.0,
                    close: 100.0,
                    volume: 0.0
                },
                // Null open mirrors the close (a doji for the pattern reader).
                Candle {
                    time: 200,
                    open: 102.5,
                    high: 103.0,
                    low: 100.0,
                    close: 102.5,
                    volume: 0.0
                },
                Candle {
                    time: 300,
                    open: 102.0,
                    high: 101.0,
                    low: 101.0,
                    close: 101.0,
                    volume: 0.0
                },
            ]
        );
    }

    #[test]
    fn parses_the_volume_series_defaulting_to_zero() {
        let json = r#"{
            "chart": {
                "result": [{
                    "meta": { "symbol": "AAPL" },
                    "timestamp": [100, 200, 300],
                    "indicators": { "quote": [{
                        "close": [100.0, 101.0, 102.0],
                        "volume": [1000, null, 3000]
                    }] }
                }],
                "error": null
            }
        }"#;
        let data: ChartResponse = serde_json::from_str(json).expect("fixture");
        let candles = parse_candles(&data, "AAPL").expect("series");
        assert_eq!(candles[0].volume, 1_000.0);
        assert_eq!(candles[1].volume, 0.0, "a null volume reads 0");
        assert_eq!(candles[2].volume, 3_000.0);

        // A series with no volume field at all (indices, currencies) reads 0.
        let data: ChartResponse = serde_json::from_str(SERIES).expect("fixture");
        let candles = parse_candles(&data, "AAPL").expect("series");
        assert!(candles.iter().all(|c| c.volume == 0.0));
    }

    #[test]
    fn reports_a_series_without_timestamps() {
        let json = r#"{ "chart": { "result": [{ "meta": { "symbol": "X" } }], "error": null } }"#;
        let data: ChartResponse = serde_json::from_str(json).expect("fixture");
        let error = parse_candles(&data, "X").expect_err("errors");
        assert!(error.contains("no time series"), "{error}");
    }

    #[test]
    fn parses_news_and_drops_incomplete_entries() {
        let json = r#"{
            "news": [
                {
                    "title": "Apple beats earnings",
                    "publisher": "Reuters",
                    "link": "https://finance.yahoo.com/a",
                    "providerPublishTime": 1796057221,
                    "type": "STORY"
                },
                { "title": "No link here", "publisher": "X" },
                { "link": "https://finance.yahoo.com/b" },
                {
                    "title": "No publisher",
                    "link": "https://finance.yahoo.com/c",
                    "providerPublishTime": 1796000000
                }
            ]
        }"#;
        let data: SearchResponse = serde_json::from_str(json).expect("fixture");
        let items = parse_news(data, "AAPL");
        assert_eq!(items.len(), 2, "entries without title or link are dropped");
        assert_eq!(items[0].title, "Apple beats earnings");
        assert_eq!(items[0].publisher, "Reuters");
        assert_eq!(items[0].link, "https://finance.yahoo.com/a");
        assert_eq!(items[0].time, 1796057221);
        assert_eq!(items[1].publisher, "", "missing publisher is empty");
    }

    #[test]
    fn an_empty_news_list_is_not_an_error() {
        let data: SearchResponse = serde_json::from_str(r#"{ "news": [] }"#).expect("fixture");
        assert!(parse_news(data, "BOGUS").is_empty());
    }

    #[test]
    #[ignore = "network"]
    fn fetches_live_news() {
        let items = Yahoo.fetch_news("AAPL").expect("live news");
        assert!(!items.is_empty(), "{} items", items.len());
        assert!(items.iter().all(|item| item.link.starts_with("http")));
    }

    #[test]
    #[ignore = "network"]
    fn fetches_a_live_article() {
        let news = Yahoo.fetch_news("AAPL").expect("live news");
        let link = news.first().expect("at least one story").link.clone();
        let article = crate::provider::fetch_article(&link).expect("article text");
        assert!(
            article.chars().count() > 200,
            "{} chars",
            article.chars().count()
        );
    }

    #[test]
    fn parses_label_matches_and_filters_unwatchable_types() {
        // Keys as the real endpoint sends them (lowercase names, camelCase type/time).
        let json = r#"{
            "quotes": [
                {
                    "symbol": "SGO.PA",
                    "longname": "Compagnie de Saint-Gobain S.A.",
                    "shortname": "SAINT GOBAIN",
                    "exchange": "PAR",
                    "quoteType": "EQUITY"
                },
                {
                    "symbol": "AAPL230616C00150000",
                    "shortname": "AAPL Jun 2023 150 Call",
                    "quoteType": "OPTION"
                },
                { "shortname": "no symbol here", "quoteType": "EQUITY" },
                {
                    "symbol": "BTC-EUR",
                    "shortname": "Bitcoin EUR",
                    "exchange": "CCC",
                    "quoteType": "CRYPTOCURRENCY"
                },
                {
                    "symbol": "LEG",
                    "longName": "CamelCase fallback",
                    "quoteType": "EQUITY"
                }
            ]
        }"#;
        let data: SearchResponse = serde_json::from_str(json).expect("fixture");
        let matches = parse_symbol_matches(data);
        assert_eq!(matches.len(), 3, "options and symbol-less entries drop");
        assert_eq!(matches[0].symbol, "SGO.PA");
        assert_eq!(
            matches[0].name, "Compagnie de Saint-Gobain S.A.",
            "long name preferred"
        );
        assert_eq!(matches[0].exchange, "PAR");
        assert_eq!(matches[1].symbol, "BTC-EUR");
        assert_eq!(matches[1].name, "Bitcoin EUR", "short name fallback");
        assert_eq!(matches[2].name, "CamelCase fallback");
    }

    #[test]
    #[ignore = "network"]
    fn searches_symbols_by_label() {
        let matches = Yahoo.search_symbols("microsoft").expect("live search");
        assert!(matches.iter().any(|m| m.symbol == "MSFT"), "{matches:?}");
    }

    #[test]
    fn preset_ranges_map_to_yahoo_parameters() {
        assert_eq!(Range::Day1.url_query(), "range=1d&interval=5m");
        assert_eq!(Range::Day5.url_query(), "range=5d&interval=15m");
        assert_eq!(Range::Month1.url_query(), "range=1mo&interval=1d");
        assert_eq!(Range::Month6.url_query(), "range=6mo&interval=1d");
        assert_eq!(Range::Ytd.url_query(), "range=ytd&interval=1d");
        assert_eq!(Range::Year1.url_query(), "range=1y&interval=1d");
        assert_eq!(Range::Year5.url_query(), "range=5y&interval=1wk");
    }

    #[test]
    fn custom_ranges_use_period_bounds_and_coarse_intervals() {
        let from = time::days_from_civil(2026, 1, 5);
        let to = time::days_from_civil(2026, 1, 9);
        let week = Range::Custom {
            from_days: from,
            to_days: to,
        };
        assert_eq!(
            week.url_query(),
            format!(
                "period1={}&period2={}&interval=15m",
                from * 86_400,
                (to + 1) * 86_400 - 1
            )
        );
        let year = Range::Custom {
            from_days: from,
            to_days: from + 364,
        };
        assert!(year.url_query().ends_with("interval=1wk"));
        let quarter = Range::Custom {
            from_days: from,
            to_days: from + 89,
        };
        assert!(quarter.url_query().ends_with("interval=1d"));
    }

    #[test]
    fn intraday_detection_matches_the_range_span() {
        assert!(Range::Day1.is_intraday());
        assert!(Range::Day5.is_intraday());
        assert!(!Range::Month1.is_intraday());
        let from = time::days_from_civil(2026, 1, 5);
        assert!(
            Range::Custom {
                from_days: from,
                to_days: from + 5
            }
            .is_intraday()
        );
        assert!(
            !Range::Custom {
                from_days: from,
                to_days: from + 6
            }
            .is_intraday()
        );
    }

    #[test]
    #[ignore = "network"]
    fn fetches_live_series_for_every_range() {
        for range in [
            Range::Day1,
            Range::Day5,
            Range::Month1,
            Range::Month6,
            Range::Ytd,
            Range::Year1,
            Range::Year5,
        ] {
            let candles = Yahoo
                .fetch_candles("AAPL", &range)
                .unwrap_or_else(|e| panic!("{range:?}: {e}"));
            assert!(candles.len() > 5, "{range:?}: {} points", candles.len());
            assert!(candles.iter().all(|c| c.close > 0.0));
        }
    }
}
