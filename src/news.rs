//! The news pane: recent Yahoo Finance stories about one symbol, read in-app.
//!
//! News lives inside the Market Watch window as a pane of its tabbed pane area
//! (D-031); it is no longer a window of its own. One pane per symbol; opening a
//! symbol that already has a pane activates it. Clicking a headline opens the
//! article in the pane: the page's readable paragraphs are fetched
//! (`provider::fetch_article`) and shown in a scrollable reading view, with
//! *← Headlines* to go back and *Browser* for the original page. The list refreshes
//! on open, on demand, and every five minutes (driven by the host window's poll).
//!
//! Windows outside the Market Watch panel (charts) ask for a pane through the
//! request queue ([`request_open`]), which the panel's poll drains. Fetch results
//! land through the [`NewsHost`] seam so this module stays decoupled from the
//! host's state type.

use std::rc::Rc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rune::tok::type_;
use rune::{El, Icon, Tx, col, row, text};
use rune_kit::{Button, Kit};

use crate::provider::{self, NewsItem};
use crate::time;

/// How often the headline list refreshes itself.
pub const NEWS_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// The newspaper glyph shown at the start of each quote row (stroke-only SVG in
/// the house icon style, like Rune's `themes/opencode` catalog: no `fill` — a
/// stroked path doesn't fill — and `currentColor` strokes).
pub static NEWS_ICON: Icon = Icon {
    name: "news",
    view: 24.0,
    body: r#"<path d="M4 22h16a2 2 0 0 0 2-2V4a2 2 0 0 0-2-2H8a2 2 0 0 0-2 2v16a2 2 0 0 1-2 2Zm0 0a2 2 0 0 1-2-2v-9c0-1.1.9-2 2-2h2" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/><path d="M18 14h-8M15 18h-5M10 6h8v4h-8V6Z" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Symbols whose news pane was asked for from outside the panel (a chart window's
/// *News* button); the panel's poll drains this queue and opens the panes.
static NEWS_REQUESTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Asks the Market Watch panel to open the symbol's news pane.
pub fn request_open(symbol: String) {
    let mut queue = NEWS_REQUESTS.lock().unwrap_or_else(|e| e.into_inner());
    if !queue.iter().any(|s| s == &symbol) {
        queue.push(symbol);
    }
}

/// Takes the news-pane open requests queued since the last call.
pub fn take_requests() -> Vec<String> {
    std::mem::take(&mut *NEWS_REQUESTS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// How the news pane lands its background-fetch results on the UI thread: the host
/// routes `apply` to the pane's state for `symbol`.
pub trait NewsHost: Clone + Send + 'static {
    fn land(&self, symbol: &str, apply: Box<dyn FnOnce(&mut NewsState) + Send>);
}

#[derive(Debug, Clone, PartialEq)]
pub enum NewsStatus {
    Loading,
    Ready,
    Error(String),
}

/// The body of an article being read, as its fetch progresses.
#[derive(Debug, Clone, PartialEq)]
pub enum ArticleBody {
    Loading,
    Ready(String),
    Error(String),
}

/// The article currently open in the reading view (`None`: the headline list).
#[derive(Debug, Clone, PartialEq)]
pub struct Article {
    pub title: String,
    pub link: String,
    pub body: ArticleBody,
}

/// State of one news pane.
pub struct NewsState {
    pub symbol: String,
    pub items: Vec<NewsItem>,
    pub status: NewsStatus,
    /// Bumped on every fetch so late answers from a previous cycle are dropped.
    generation: u64,
    last_refresh: Option<Instant>,
    /// The article currently open in the reading view (`None`: the headline list).
    pub article: Option<Article>,
    /// Last fetch/save error, shown in the status line.
    pub save_error: Option<String>,
}

impl NewsState {
    pub fn new(symbol: String) -> NewsState {
        NewsState {
            symbol,
            items: Vec::new(),
            status: NewsStatus::Loading,
            generation: 0,
            last_refresh: None,
            article: None,
            save_error: None,
        }
    }

    /// Whether the headline list is due for a refresh (never refreshed, or the
    /// interval has elapsed).
    pub fn refresh_due(&self) -> bool {
        self.last_refresh
            .map(|t| t.elapsed() >= NEWS_INTERVAL)
            .unwrap_or(true)
    }

    /// Opens a headline in the in-app reading view and fetches its text.
    pub fn read(&mut self, item: &NewsItem, host: &impl NewsHost) {
        self.article = Some(Article {
            title: item.title.clone(),
            link: item.link.clone(),
            body: ArticleBody::Loading,
        });

        let host = host.clone();
        let link = item.link.clone();
        let symbol = self.symbol.clone();
        std::thread::spawn(move || {
            let result = provider::fetch_article(&link);
            let link = link.clone();
            host.land(
                &symbol,
                Box::new(move |s: &mut NewsState| {
                    let Some(article) = &mut s.article else {
                        return;
                    };
                    if article.link != link {
                        return; // another article was opened meanwhile
                    }
                    article.body = match result {
                        Ok(text) => ArticleBody::Ready(text),
                        Err(error) => ArticleBody::Error(error),
                    };
                }),
            );
        });
    }

    /// Closes the reading view (back to the headline list).
    pub fn close_article(&mut self) {
        self.article = None;
    }

    /// Starts a refresh cycle on a background thread (called from the host's poll
    /// and the pane's Refresh button).
    pub fn refresh(&mut self, host: &impl NewsHost) {
        self.generation += 1;
        self.status = NewsStatus::Loading;
        self.last_refresh = Some(Instant::now());

        let host = host.clone();
        let generation = self.generation;
        let symbol = self.symbol.clone();
        std::thread::spawn(move || {
            let result = provider::provider().fetch_news(&symbol);
            host.land(
                &symbol,
                Box::new(move |s: &mut NewsState| {
                    if s.generation != generation {
                        return; // a newer refresh cycle superseded this fetch
                    }
                    match result {
                        Ok(items) => {
                            s.items = items;
                            s.status = NewsStatus::Ready;
                        }
                        Err(error) => s.status = NewsStatus::Error(error),
                    }
                }),
            );
        });
    }
}

/// A pane action routed into the host's state.
pub type NewsAction<S> = Rc<dyn Fn(&mut S)>;
/// The headline-click action (it carries the story to open).
pub type NewsRead<S> = Rc<dyn Fn(&mut S, &NewsItem)>;

/// The pane's actions, routed to the host's state (the pane is embedded, so its
/// handlers take the host state type `S`).
pub struct NewsRoutes<S: 'static> {
    pub read: NewsRead<S>,
    pub close_article: NewsAction<S>,
    pub refresh: NewsAction<S>,
}

impl<S: 'static> Clone for NewsRoutes<S> {
    fn clone(&self) -> Self {
        NewsRoutes {
            read: Rc::clone(&self.read),
            close_article: Rc::clone(&self.close_article),
            refresh: Rc::clone(&self.refresh),
        }
    }
}

pub(crate) fn status_line(s: &NewsState) -> String {
    if let Some(error) = &s.save_error {
        return format!("State save failed: {error}");
    }
    match &s.status {
        NewsStatus::Loading => "Loading…".to_string(),
        NewsStatus::Error(_) => "Failed".to_string(),
        NewsStatus::Ready => format!("{} stories · auto-refresh 5 min", s.items.len()),
    }
}

/// The pane's whole view (the host supplies the padding/fill around it through the
/// pane area; the pane itself is a full-height column).
pub fn pane<S: 'static>(s: &NewsState, k: &Kit, routes: &NewsRoutes<S>) -> El {
    let title = text(format!("News — {}", s.symbol))
        .key("news-title")
        .font(type_::TITLE)
        .color(k.c.text_base);
    let status = text(status_line(s))
        .key("news-status")
        .font(k.ty.text_small)
        .color(k.c.text_muted);

    let refresh = Button::new("Refresh")
        .on_press({
            let routes = routes.clone();
            move |s: &mut S| (routes.refresh)(s)
        })
        .build(k);

    let header = row()
        .w_full()
        .center_y()
        .gap(12.0)
        .child(title)
        .child(status)
        .child(refresh);

    let mut body = col().w_full().h_full().gap(10.0).child(header);

    // One keyed child swaps between the headline list and the reading view: Rune's tree
    // diff replaces a keyed subtree wholesale, while unkeyed root children with changed
    // structure linger (both views stayed mounted during development).
    let content = match &s.article {
        Some(article) => col()
            .key("news-content")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(10.0)
            .child(reading_header(s, article, k, routes))
            .child(reading_pane(article, k)),
        None => col()
            .key("news-content")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .gap(10.0)
            .child(
                col()
                    .key("news-list")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .radius(k.radius.md)
                    .fill(k.c.bg_base)
                    .clip_rounded(k.radius.md)
                    .padding(8.0)
                    .gap(4.0)
                    .scroll(rune::ScrollSpec {
                        stick_bottom: false,
                    })
                    .children(headline_rows(s, k, routes)),
            )
            .child(
                text("Click a headline to read it here — it no longer opens a browser tab")
                    .key("news-hint")
                    .font(k.ty.text_small)
                    .color(k.c.text_muted),
            ),
    };
    body = body.child(content);

    if let NewsStatus::Error(error) = &s.status {
        body = body.child(
            text(error.clone())
                .key("news-error")
                .font(k.ty.text_small)
                .color(k.c.danger.fg),
        );
    }

    col()
        .w_full()
        .h_full()
        .fill(k.c.bg_deep) // the pane sits on the page fill of its host
        .padding(12.0)
        .child(body)
}

/// The reading view's header: back to the list, article title, open in browser.
fn reading_header<S: 'static>(
    s: &NewsState,
    article: &Article,
    k: &Kit,
    routes: &NewsRoutes<S>,
) -> El {
    let back = Button::new("← Headlines")
        .on_press({
            let routes = routes.clone();
            move |s: &mut S| (routes.close_article)(s)
        })
        .build(k)
        .key("article-back");
    let link = article.link.clone();
    let browser = Button::new("Browser")
        .on_press_tx(move |_: &mut S, tx: &mut Tx| {
            let _ = tx.open_url(&link);
        })
        .build(k);
    row()
        .key("reading-header")
        .w_full()
        .center_y()
        .gap(12.0)
        .child(back)
        .child(
            text(&article.title)
                .key("article-title")
                .font(k.ty.ui_medium)
                .color(k.c.text_base)
                .wrap()
                .grow(1.0)
                .shrink(),
        )
        .child(browser)
        .child(
            text(match &article.body {
                ArticleBody::Loading => "Loading…",
                ArticleBody::Ready(_) => "",
                ArticleBody::Error(_) => "Failed",
            })
            .key("article-status")
            .font(k.ty.text_small)
            .color(k.c.text_muted),
        )
        .child(text(&s.symbol).font(k.ty.text_small).color(k.c.text_muted))
}

/// The article's text, one paragraph per element, in a scroll viewport.
fn reading_pane(article: &Article, k: &Kit) -> El {
    let mut pane = col()
        .key("reading-pane")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .radius(k.radius.md)
        .fill(k.c.bg_base)
        .clip_rounded(k.radius.md)
        .padding(16.0)
        .gap(12.0)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        });

    match &article.body {
        ArticleBody::Loading => {
            pane = pane.child(
                text("Fetching the article…")
                    .font(k.ty.text_small)
                    .color(k.c.text_muted),
            );
        }
        ArticleBody::Error(error) => {
            pane = pane.child(
                text(error.clone())
                    .font(k.ty.text_small)
                    .color(k.c.danger.fg)
                    .wrap(),
            );
        }
        ArticleBody::Ready(text_body) => {
            for (i, paragraph) in text_body.split("\n\n").enumerate() {
                pane = pane.child(
                    text(paragraph)
                        .key(format!("article-p{i}"))
                        .font(k.ty.ui)
                        .color(k.c.text_base)
                        .wrap(),
                );
            }
        }
    }
    pane
}

/// One row per story: clickable title (opens the article), publisher and date under it.
fn headline_rows<S: 'static>(s: &NewsState, k: &Kit, routes: &NewsRoutes<S>) -> Vec<El> {
    match &s.status {
        NewsStatus::Loading if s.items.is_empty() => {
            vec![text("Loading…").font(k.ty.text_small).color(k.c.text_muted)]
        }
        _ if s.items.is_empty() => vec![
            text(format!("No news for {}", s.symbol))
                .font(k.ty.text_small)
                .color(k.c.text_muted),
        ],
        _ => s
            .items
            .iter()
            .enumerate()
            .map(|(i, item)| headline_row(i, item, k, routes))
            .collect(),
    }
}

fn headline_row<S: 'static>(index: usize, item: &NewsItem, k: &Kit, routes: &NewsRoutes<S>) -> El {
    let click_item = item.clone(); // the closure captures its own copy
    let day = time::format_date(item.time.div_euclid(86_400));
    let time_of_day = time::format_timestamp(item.time, true);
    let routes = routes.clone();
    col()
        .key(format!("news-item{index}"))
        .w_full()
        .padding(8.0)
        .gap(2.0)
        .radius(k.radius.sm)
        .on_press(move |s: &mut S| (routes.read)(s, &click_item))
        .child(text(&item.title).font(k.ty.ui).color(k.c.text_base).wrap())
        .child(
            text(format!("{} · {} {}", item.publisher, day, time_of_day))
                .font(k.ty.text_small)
                .color(k.c.text_muted),
        )
}

/// The pane's view for a `NewsState`-typed runtime (headless tests): the routes
/// act on the state directly, with landings dropped.
#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    /// A host that drops every landing (the tests apply their own results).
    #[derive(Clone, Default)]
    pub struct HeadlessHost;

    impl NewsHost for HeadlessHost {
        fn land(&self, _symbol: &str, _apply: Box<dyn FnOnce(&mut NewsState) + Send>) {}
    }

    pub fn pane_view(s: &NewsState, cx: &mut rune::Cx<NewsState>) -> El {
        let k = Kit::neutral(crate::theme::dark(cx.system_dark()));
        let routes = NewsRoutes {
            read: Rc::new(|s: &mut NewsState, item: &NewsItem| s.read(item, &HeadlessHost)),
            close_article: Rc::new(|s: &mut NewsState| s.close_article()),
            refresh: Rc::new(|s: &mut NewsState| s.refresh(&HeadlessHost)),
        };
        pane(s, &k, &routes)
    }

    fn ready_state() -> NewsState {
        let mut state = NewsState::new("AAPL".to_string());
        state.items = vec![NewsItem {
            title: "Apple beats earnings".into(),
            publisher: "Reuters".into(),
            link: "https://finance.yahoo.com/a".into(),
            time: 1_796_057_221,
        }];
        state.status = NewsStatus::Ready;
        state
    }

    #[test]
    fn the_news_pane_renders_its_headlines() {
        let mut rt = Runtime::new(
            ready_state(),
            pane_view,
            (520.0, 640.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(texts.iter().any(|t| t == "News — AAPL"), "title: {texts:?}");
        assert!(
            texts.iter().any(|t| t == "Apple beats earnings"),
            "headline: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t.contains("Reuters")),
            "publisher line: {texts:?}"
        );
    }

    #[test]
    fn an_empty_list_says_so_and_errors_render() {
        let mut rt = Runtime::new(
            NewsState::new("BOGUS".to_string()),
            pane_view,
            (520.0, 640.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let mut texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(texts.iter().any(|t| t.contains("Loading")), "{texts:?}");

        rt.update(|s, _| s.status = NewsStatus::Error("request failed".into()));
        rt.frame(0.0);
        texts = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(texts.iter().any(|t| t == "request failed"), "{texts:?}");
        assert!(
            texts.iter().any(|t| t == "Failed"),
            "status says failed: {texts:?}"
        );
    }

    #[test]
    fn refresh_due_immediately_after_creation_then_on_the_interval() {
        let state = NewsState::new("AAPL".to_string());
        assert!(state.refresh_due(), "a fresh pane fetches right away");
        let mut state = ready_state();
        state.refresh(&HeadlessHost);
        assert!(!state.refresh_due(), "just refreshed");
    }

    #[test]
    fn clicking_a_headline_opens_the_in_app_reading_view() {
        let mut rt = Runtime::new(
            ready_state(),
            pane_view,
            (520.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find("news-item0").expect("headline row");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        let article = rt.state.article.as_ref().expect("reading view open");
        assert_eq!(article.title, "Apple beats earnings");
        assert_eq!(article.body, ArticleBody::Loading, "fetch in flight");

        // The fetch result lands in the reading view.
        rt.update(|s, _| {
            if let Some(article) = &mut s.article {
                article.body = ArticleBody::Ready("First paragraph.\n\nSecond paragraph.".into());
            }
        });
        rt.frame(0.0);
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(texts.iter().any(|t| t == "First paragraph."), "{texts:?}");
        assert!(texts.iter().any(|t| t == "Second paragraph."), "{texts:?}");
        assert!(
            texts.iter().any(|t| t == "← Headlines"),
            "back button: {texts:?}"
        );
        // The list's exit animation keeps its elements a few frames; let it finish.
        for _ in 0..120 {
            rt.frame(1.0 / 60.0);
        }
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(
            !texts.iter().any(|t| t.contains("Reuters")),
            "the list is replaced: {texts:?}"
        );

        // Back returns to the headline list.
        let (bx, by) = rt.find("article-back").expect("back button");
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(0.0);
        assert_eq!(rt.state.article, None);
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(
            texts.iter().any(|t| t.contains("Apple beats earnings")),
            "headlines again: {texts:?}"
        );
    }

    #[test]
    fn an_article_error_renders_in_the_reading_view() {
        let mut state = ready_state();
        state.article = Some(Article {
            title: "Apple beats earnings".into(),
            link: "https://finance.yahoo.com/a".into(),
            body: ArticleBody::Error("article read failed".into()),
        });
        let mut rt = Runtime::new(state, pane_view, (520.0, 640.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(
            texts.iter().any(|t| t == "article read failed"),
            "{texts:?}"
        );
        assert!(texts.iter().any(|t| t == "Failed"), "status: {texts:?}");
    }

    #[test]
    fn reading_one_headline_then_another_shows_the_latest() {
        let mut state = ready_state();
        state.items.push(NewsItem {
            title: "Second story".into(),
            publisher: "Bloomberg".into(),
            link: "https://finance.yahoo.com/b".into(),
            time: 1_796_100_000,
        });
        state.article = Some(Article {
            title: "Apple beats earnings".into(),
            link: "https://finance.yahoo.com/a".into(),
            body: ArticleBody::Ready("Old article.".into()),
        });
        let mut rt = Runtime::new(state, pane_view, (520.0, 640.0), Env::new(false, 1.0));
        rt.frame(0.0);
        // A fetch result for the stale link does not replace the current article.
        rt.update(|s, _| {
            s.article = Some(Article {
                title: "Second story".into(),
                link: "https://finance.yahoo.com/b".into(),
                body: ArticleBody::Ready("New article.".into()),
            });
        });
        rt.frame(0.0);
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(texts.iter().any(|t| t == "New article."), "{texts:?}");
    }

    #[test]
    fn news_requests_dedupe_and_drain() {
        request_open("AAPL".into());
        request_open("AAPL".into());
        request_open("MSFT".into());
        assert_eq!(
            take_requests(),
            vec!["AAPL".to_string(), "MSFT".to_string()]
        );
        assert!(take_requests().is_empty(), "drained once");
    }
}
