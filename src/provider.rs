//! Market-data abstraction layer.
//!
//! [`MarketProvider`] is the single seam between the UI windows and the data
//! source: quotes, candle series, symbol search and news. The concrete
//! implementation is selected once per process by [`provider`] (currently
//! Yahoo Finance, see `docs/DECISIONS.md` D-002/D-015). All methods are
//! blocking and must be called from background threads (D-003); errors are
//! plain strings surfaced inline in the UI, never swallowed.
//!
//! Article reading (`fetch_article`) is deliberately not part of the trait:
//! any headline is an HTTP link readable without knowing the source, so it is
//! a free function shared by every provider.

pub use crate::yahoo::Yahoo;

use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use std::time::Duration;

/// A chart range: one of the presets, a custom day window, or a selected
/// second-precision window (a drag selection on a chart).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Range {
    Day1,
    Day5,
    Month1,
    Month6,
    Ytd,
    Year1,
    Year5,
    /// Inclusive day window (days since the Unix epoch), as typed by the user.
    Custom {
        from_days: i64,
        to_days: i64,
    },
    /// A selected window in Unix seconds (drag selection on a chart).
    Window {
        from_ts: i64,
        to_ts: i64,
    },
}

impl Range {
    /// Whether this range yields intraday timestamps (used for axis formatting).
    pub fn is_intraday(&self) -> bool {
        match self {
            Range::Day1 | Range::Day5 => true,
            Range::Custom { from_days, to_days } => to_days - from_days <= 5,
            Range::Window { from_ts, to_ts } => to_ts - from_ts <= 5 * 86_400,
            _ => false,
        }
    }
}

/// One OHLC sample of a series. The close drives the line chart; the open,
/// high and low feed the price-action analysis (candlestick patterns, the
/// support/resistance and channel overlay). `volume` is the traded share/
/// contract count of the sample (0 when the source reports none, e.g. for
/// indices). Yahoo omits or nulls some fields on thin series; the parser
/// then mirrors the close into the missing ones, which degrades patterns to
/// "no pattern" without skewing the close scale.
#[derive(Clone, Debug, PartialEq)]
pub struct Candle {
    pub time: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

/// A parsed quote for one symbol.
#[derive(Debug, Clone, PartialEq)]
pub struct Quote {
    pub symbol: String,
    pub name: String,
    pub currency: String,
    pub exchange: String,
    pub price: f64,
    pub previous_close: Option<f64>,
    /// `price - previous_close`; `None` when no previous close is known.
    pub change: Option<f64>,
    /// `change / previous_close * 100`.
    pub change_pct: Option<f64>,
    pub day_low: Option<f64>,
    pub day_high: Option<f64>,
}

/// One news story about a symbol.
#[derive(Debug, Clone, PartialEq)]
pub struct NewsItem {
    pub title: String,
    pub publisher: String,
    pub link: String,
    /// Unix timestamp of the story's publication time.
    pub time: i64,
}

/// One symbol returned by a label search (name/exchange match).
#[derive(Debug, Clone, PartialEq)]
pub struct SymbolMatch {
    pub symbol: String,
    pub name: String,
    pub exchange: String,
}

/// A source of market data: quotes, candle series, symbol search and news.
///
/// Implementations are blocking (call from background threads, D-003) and
/// return errors as display-ready strings, rendered inline on the row or in
/// the status line, never unwrapped or swallowed. A source that cannot serve
/// one capability returns `Err("not supported by {name}")` rather than
/// panicking.
pub trait MarketProvider: Send + Sync {
    /// Human-readable source name (for status lines and error context). Unused
    /// while a single source exists; part of the trait contract so a second
    /// provider is identifiable without an API change.
    #[allow(dead_code)]
    fn name(&self) -> &'static str;
    /// Fetches and parses the quote for one symbol.
    fn fetch_quote(&self, symbol: &str) -> Result<Quote, String>;
    /// Fetches the close-price series for a symbol over a [`Range`].
    fn fetch_candles(&self, symbol: &str, range: &Range) -> Result<Vec<Candle>, String>;
    /// Searches symbols by code or label (for "did you mean" suggestions).
    fn search_symbols(&self, query: &str) -> Result<Vec<SymbolMatch>, String>;
    /// Fetches recent news stories about one symbol.
    fn fetch_news(&self, symbol: &str) -> Result<Vec<NewsItem>, String>;
}

/// The process-wide market provider (D-015). One shared instance: the
/// implementation is stateless and `ureq`'s agent is a process-wide
/// `OnceLock` anyway. When a second source exists, this is the single place
/// to select it (e.g. from `RUSTYTRADE_PROVIDER`).
pub fn provider() -> &'static dyn MarketProvider {
    static PROVIDER: OnceLock<Yahoo> = OnceLock::new();
    PROVIDER.get_or_init(Yahoo::new)
}

// --- Shared HTTP configuration -----------------------------------------------

pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (RustyTrade quote viewer)";
pub(crate) const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::Agent::config_builder()
            .timeout_global(Some(REQUEST_TIMEOUT))
            .build()
            .new_agent()
    })
}

// --- Article reading (source-agnostic) ----------------------------------------

/// Max bytes read from an article page (pages run ~800 KB of HTML).
const ARTICLE_LIMIT: u64 = 2_000_000;

/// Fetches the readable text of a news article page: the page's paragraphs, with
/// navigation and boilerplate filtered out (see [`extract_article`]).
pub fn fetch_article(link: &str) -> Result<String, String> {
    if !link.starts_with("https://") && !link.starts_with("http://") {
        return Err(format!("unsupported article link: {link}"));
    }
    let mut response = agent()
        .get(link)
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| format!("article request failed: {e}"))?;
    let html = response
        .body_mut()
        .with_config()
        .limit(ARTICLE_LIMIT)
        .read_to_string()
        .map_err(|e| format!("article read failed: {e}"))?;
    extract_article(&html).ok_or_else(|| "no readable article text found".to_string())
}

/// Extracts the readable paragraphs of an HTML news page. Article pages render
/// their text server-side as `<p>` elements; navigation, cookie banners and short
/// boilerplate are filtered heuristically.
pub(crate) fn extract_article(html: &str) -> Option<String> {
    const NOISE: [&str; 4] = [
        "skip to",
        "oops, something went wrong",
        "sign in",
        "manage cookies",
    ];
    let mut paragraphs: Vec<String> = Vec::new();
    let mut rest = html;
    while let Some(start) = rest.find("<p") {
        rest = &rest[start..];
        let Some(tag_end) = rest.find('>') else { break };
        let Some(para_end) = rest[tag_end..].find("</p>") else {
            break;
        };
        let raw = &rest[tag_end + 1..tag_end + para_end];
        rest = &rest[tag_end + para_end + 4..];

        let text = decode_entities(&strip_tags(raw));
        let text = text.trim();
        if text.chars().count() < 40 {
            continue; // navigation, captions, share buttons
        }
        let lower = text.to_ascii_lowercase();
        if NOISE.iter().any(|noise| lower.contains(noise)) {
            continue;
        }
        paragraphs.push(text.to_string());
    }
    (!paragraphs.is_empty()).then(|| paragraphs.join("\n\n"))
}

/// Removes HTML tags from a fragment (`<a>` text stays, tags go).
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find('<') {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('>') else {
            return out; // unterminated tag: keep what we have
        };
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    out
}

/// Decodes the HTML entities a news page uses (`&amp;`, numeric, …); unknown entities
/// pass through untouched.
fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let Some(len) = rest.find(';').filter(|&len| len <= 10) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..len];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "39" => Some('\''),
            "nbsp" | "160" => Some(' '),
            other => other
                .strip_prefix('#')
                .and_then(|code| code.parse::<u32>().ok())
                .and_then(char::from_u32),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[len + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_readable_article_text() {
        let html = r#"<html><body>
            <nav><p>Skip to navigation Skip to main content Home</p></nav>
            <p>Oops, something went wrong</p>
            <p>Short.</p>
            <p>Alphabet&#39;s new dividend has the strongest balance sheet of the group, yet AI capex has pushed free cash flow lower.</p>
            <p>Retirees can use these dividend growers as a growth layer beside &amp; higher-yielding holdings that pay current bills.</p>
            <p>An <a href="x">unterminated but tagged</a> paragraph with enough words to survive the length filter.</p>
        </body></html>"#;
        let article = extract_article(html).expect("text");
        let paragraphs: Vec<&str> = article.split("\n\n").collect();
        assert_eq!(paragraphs.len(), 3, "noise is filtered: {article}");
        assert!(paragraphs[0].starts_with("Alphabet's"), "{article}");
        assert!(paragraphs[1].contains("& higher-yielding"), "{article}");
        assert!(
            paragraphs[2].contains("unterminated but tagged"),
            "{article}"
        );
    }

    #[test]
    fn a_page_without_paragraphs_yields_nothing() {
        assert_eq!(
            extract_article("<html><body><div>no p here</div></body></html>"),
            None
        );
    }

    #[test]
    fn fetch_article_rejects_non_http_links() {
        let error = fetch_article("file:///etc/passwd").expect_err("rejected");
        assert!(error.contains("unsupported"), "{error}");
    }

    #[test]
    fn the_provider_is_selectable_at_one_place() {
        assert_eq!(provider().name(), "Yahoo Finance");
    }
}
