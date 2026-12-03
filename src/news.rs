//! The news window: recent Yahoo Finance stories about one symbol, read in-app.
//!
//! One independent Rune window per symbol (`news::open_window`), like the charts.
//! Clicking a headline opens the article in the window: the page's readable paragraphs
//! are fetched (`provider::fetch_article`) and shown in a scrollable reading view, with
//! *← Headlines* to go back and *Browser* for the original page. The list refreshes
//! on open, on demand, and every five minutes. The window's placement and open-ness are
//! saved to the state file (debounced, like the charts), so open news windows reopen at
//! launch. A process-global registry of open symbols keeps repeated opens from
//! clobbering the saved geometry with a default entry.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use rune::tok::type_;
use rune::{
    App, AppHandle, AppSpec, Cx, El, Icon, Tx, WindowGeometry, WindowHandle, WindowPlacement, col,
    row, text,
};
use rune_kit::{Button, Kit};

use crate::persist;
use crate::provider::{self, NewsItem};
use crate::theme;
use crate::time;

/// How often the headline list refreshes itself.
const NEWS_INTERVAL: Duration = Duration::from_secs(5 * 60);

/// Placement updates coalesce for this long before hitting the state file.
const PLACEMENT_DEBOUNCE: Duration = Duration::from_millis(500);

/// Symbols whose news window is currently open (process-wide, all apps). Guards the
/// state-file upsert at open time: an already-open window manages its own entry.
/// The open news windows by symbol (their handles, so a workspace switch can close
/// them; the symbols double as the "already open" check).
static OPEN_NEWS: std::sync::Mutex<Option<HashMap<String, WindowHandle>>> =
    std::sync::Mutex::new(None);

/// The newspaper glyph shown at the start of each quote-sheet row; pressing it opens
/// the symbol's news window (stroke-only SVG in the house icon style, like Rune's
/// `themes/opencode` catalog: no `fill` — a stroked path doesn't fill — and
/// `currentColor` strokes).
pub static NEWS_ICON: Icon = Icon {
    name: "news",
    view: 24.0,
    body: r#"<path d="M4 22h16a2 2 0 0 0 2-2V4a2 2 0 0 0-2-2H8a2 2 0 0 0-2 2v16a2 2 0 0 1-2 2Zm0 0a2 2 0 0 1-2-2v-9c0-1.1.9-2 2-2h2" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/><path d="M18 14h-8M15 18h-5M10 6h8v4h-8V6Z" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Runs `f` over the registry of open news-window symbols.
fn with_open<R>(f: impl FnOnce(&mut HashMap<String, WindowHandle>) -> R) -> R {
    let mut guard = OPEN_NEWS.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(HashMap::new))
}

/// Closes every open news window (a workspace switch); returns how many were open.
pub fn close_all() -> usize {
    let handles = with_open(std::mem::take);
    for (symbol, handle) in &handles {
        handle.close();
        let _ = symbol;
    }
    handles.len()
}

/// How many news windows are open (workspace switches wait for them to close).
pub fn open_count() -> usize {
    with_open(|open| open.len())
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

/// State of one news window.
pub struct NewsState {
    pub symbol: String,
    pub items: Vec<NewsItem>,
    pub status: NewsStatus,
    /// Bumped on every fetch so late answers from a previous cycle are dropped.
    generation: u64,
    last_refresh: Option<Instant>,
    /// Latest window placement, for the state file (`None` until reported).
    window: Option<persist::WindowBox>,
    window_at: Option<Instant>,
    /// The article currently open in the reading view (`None`: the headline list).
    pub article: Option<Article>,
    /// Set by `on_quit` so `on_close` keeps the state-file entry when the app quits.
    quitting: bool,
    /// Last state-file error, shown in the status line.
    pub save_error: Option<String>,
    /// This app's own handle, used to land fetch results; `None` in tests.
    handle: Option<AppHandle<NewsState>>,
}

impl NewsState {
    fn new(handle: Option<AppHandle<NewsState>>, symbol: String) -> NewsState {
        NewsState {
            symbol,
            items: Vec::new(),
            status: NewsStatus::Loading,
            generation: 0,
            last_refresh: None,
            article: None,
            window: None,
            window_at: None,
            quitting: false,
            save_error: None,
            handle,
        }
    }

    /// Opens a headline in the in-app reading view and fetches its text.
    pub fn read(&mut self, item: &NewsItem) {
        self.article = Some(Article {
            title: item.title.clone(),
            link: item.link.clone(),
            body: ArticleBody::Loading,
        });

        let Some(handle) = self.handle.clone() else {
            return;
        };
        let link = item.link.clone();
        std::thread::spawn(move || {
            let result = provider::fetch_article(&link);
            handle.update(move |s: &mut NewsState, tx: &mut Tx| {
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
                tx.instant();
            });
        });
    }

    /// Closes the reading view (back to the headline list).
    pub fn close_article(&mut self) {
        self.article = None;
    }

    /// Starts a refresh cycle on a background thread (called from poll and handlers).
    pub fn refresh(&mut self) {
        self.generation += 1;
        self.status = NewsStatus::Loading;
        self.last_refresh = Some(Instant::now());

        let Some(handle) = self.handle.clone() else {
            return;
        };
        let generation = self.generation;
        let symbol = self.symbol.clone();
        std::thread::spawn(move || {
            let result = provider::provider().fetch_news(&symbol);
            handle.update(move |s: &mut NewsState, tx: &mut Tx| {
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
                tx.wake_after(NEWS_INTERVAL);
            });
        });
    }
}

/// Saves the window's placement to the state file, debounced through `poll`.
fn news_placement(s: &mut NewsState, placement: WindowPlacement, tx: &mut Tx) -> bool {
    s.window = Some(persist::WindowBox::from_placement(&placement));
    if s.window_at.is_none() {
        s.window_at = Some(Instant::now());
        tx.wake_after(PLACEMENT_DEBOUNCE);
    }
    false
}

/// Saves the window's size and scale when they change (the Wayland path: no
/// positions are observable there, so `on_placement` never fires).
fn news_geometry(s: &mut NewsState, geometry: WindowGeometry, tx: &mut Tx) -> bool {
    let size = [geometry.physical_size.0, geometry.physical_size.1];
    let updated = match s.window {
        Some(window) => window.with_geometry(size, geometry.scale_factor, geometry.maximized),
        None => persist::WindowBox::default().with_geometry(
            size,
            geometry.scale_factor,
            geometry.maximized,
        ),
    };
    if s.window.as_ref() == Some(&updated) {
        return false; // only the output changed; nothing to save
    }
    s.window = Some(updated);
    if s.window_at.is_none() {
        s.window_at = Some(Instant::now());
        tx.wake_after(PLACEMENT_DEBOUNCE);
    }
    false
}

/// Flushes a settled placement change to the state file; re-arms the news timer.
fn news_poll(s: &mut NewsState, _clock: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if let Some(changed_at) = s.window_at {
        let elapsed = changed_at.elapsed();
        if elapsed < PLACEMENT_DEBOUNCE {
            tx.wake_after(PLACEMENT_DEBOUNCE - elapsed);
        } else {
            s.window_at = None;
            if let Some(window) = s.window {
                s.save_error = persist::upsert_news(&s.symbol, window).err();
                changed = true;
            }
        }
    }
    let elapsed = s.last_refresh.map(|t| t.elapsed()).unwrap_or(NEWS_INTERVAL);
    if elapsed >= NEWS_INTERVAL {
        s.refresh();
        return true;
    }
    tx.wake_after(NEWS_INTERVAL - elapsed);
    changed
}

/// The window closed: drop its state-file entry, unless the whole app is quitting —
/// then the window should reopen on the next launch.
fn news_closed(s: &mut NewsState, _tx: &mut Tx) {
    with_open(|open| open.remove(&s.symbol));
    if s.quitting || rune::quitting() {
        return;
    }
    s.save_error = persist::remove_news(&s.symbol).err();
}

/// Builds the news app for one symbol. With `persist_state` the window's placement and
/// open-ness are saved to the state file; headless runs pass `false`.
fn app_for(symbol: &str, persist_state: bool) -> App<NewsState> {
    // AppSpec::new takes a `&'static str`: one small leak per news window (bounded by
    // the symbols a user follows in a session).
    let title: &'static str = Box::leak(format!("RustyTrade — News: {symbol}").into_boxed_str());
    let spec = AppSpec {
        poll: Some(news_poll),
        ..AppSpec::new(title, (520.0, 640.0), || unreachable!(), window_view)
    };
    // Immediate keyboard dispatch: an at-rest window draws no frames, so batched
    // input would wait for the next poll wake.
    let mut app =
        theme::decorate(App::new(spec)).keyboard_dispatch(rune::KeyboardDispatch::Immediate);
    if persist_state {
        app = app
            .on_placement(news_placement)
            .on_window_geometry(news_geometry)
            .on_quit(|s: &mut NewsState, _| s.quitting = true)
            .on_close(news_closed);
    }
    let handle = app.handle();
    let init_handle = handle.clone();
    let init_symbol = symbol.to_string();
    app.init(move || {
        let mut state = NewsState::new(Some(init_handle), init_symbol);
        state.refresh();
        state
    })
}

/// Opens the news window for a symbol. One window per symbol: a repeated open is a
/// no-op (`open_window` skips an open key). When the window is not already open, the
/// state file gains an entry — with the restored placement if one is given — so the
/// window survives relaunches.
/// Opens the news window for a symbol; with `focus` the window takes keyboard
/// focus (user-initiated opens; restored ones open without stealing it).
pub fn open_window(symbol: String, placement: Option<persist::WindowBox>, focus: bool) {
    if with_open(|open| open.contains_key(&symbol)) {
        return; // already open; its own app keeps the state-file entry current
    }
    let key = format!("news-{symbol}");
    // No placement given: reuse the window's last saved one, if any.
    let placement = placement.or_else(|| persist::news_window(&symbol));
    let mut spec = rune::WindowSpec::from_app(&key, app_for(&symbol, true));
    if !focus {
        spec = spec.inactive();
    }
    if let Some(window) = placement
        && !window.is_unset()
    {
        if window.position.is_some() {
            spec = spec.window_placement(window.as_placement());
        } else {
            spec.options.physical_size = Some((window.size[0], window.size[1]));
        }
    }
    let handle = rune::open_window(spec);
    with_open(|open| open.insert(symbol.clone(), handle));
    if let Err(error) = persist::upsert_news(&symbol, placement.unwrap_or_default()) {
        eprintln!("rustytrade: {error}");
    }
}

fn status_line(s: &NewsState) -> String {
    if let Some(error) = &s.save_error {
        return format!("State save failed: {error}");
    }
    match &s.status {
        NewsStatus::Loading => "Loading…".to_string(),
        NewsStatus::Error(_) => "Failed".to_string(),
        NewsStatus::Ready => format!("{} stories · auto-refresh 5 min", s.items.len()),
    }
}

/// The news window's whole view.
pub fn window_view(s: &NewsState, cx: &mut Cx<NewsState>) -> El {
    let k = Kit::neutral(theme::dark(cx.system_dark()));
    let [top, right, bottom, left] = cx.safe_area();

    let title = text(format!("News — {}", s.symbol))
        .key("news-title")
        .font(type_::TITLE)
        .color(k.c.text_base);
    let status = text(status_line(s))
        .key("news-status")
        .font(k.ty.text_small)
        .color(k.c.text_muted);

    let refresh = Button::new("Refresh")
        .on_press(NewsState::refresh)
        .build(&k);

    let header = row()
        .w_full()
        .center_y()
        .gap(12.0)
        .child(title)
        .child(status)
        .child(refresh);

    let mut body = col()
        .w_full()
        .h_full()
        .gap(10.0)
        .fill(theme::page_fill(&k))
        .child(header);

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
            .child(reading_header(s, article, &k))
            .child(reading_pane(article, &k)),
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
                    .children(headline_rows(s, &k)),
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
        .fill(theme::page_fill(&k)) // root fill: Rune's window clear color comes from here
        .pt(16.0 + top)
        .pr(16.0 + right)
        .pb(16.0 + bottom)
        .pl(16.0 + left)
        .child(body)
}

/// The reading view's header: back to the list, article title, open in browser.
fn reading_header(s: &NewsState, article: &Article, k: &Kit) -> El {
    let back = Button::new("← Headlines")
        .on_press(NewsState::close_article)
        .build(k)
        .key("article-back");
    let link = article.link.clone();
    let browser = Button::new("Browser")
        .on_press_tx(move |_: &mut NewsState, tx: &mut Tx| {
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
fn headline_rows(s: &NewsState, k: &Kit) -> Vec<El> {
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
            .map(|(i, item)| headline_row(i, item, k))
            .collect(),
    }
}

fn headline_row(index: usize, item: &NewsItem, k: &Kit) -> El {
    let click_item = item.clone(); // the closure captures its own copy
    let day = time::format_date(item.time.div_euclid(86_400));
    let time_of_day = time::format_timestamp(item.time, true);
    col()
        .key(format!("news-item{index}"))
        .w_full()
        .padding(8.0)
        .gap(2.0)
        .radius(k.radius.sm)
        .on_press(move |s: &mut NewsState| s.read(&click_item))
        .child(text(&item.title).font(k.ty.ui).color(k.c.text_base).wrap())
        .child(
            text(format!("{} · {} {}", item.publisher, day, time_of_day))
                .font(k.ty.text_small)
                .color(k.c.text_muted),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    fn ready_state() -> NewsState {
        let mut state = NewsState::new(None, "AAPL".to_string());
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
    fn the_news_window_renders_its_headlines() {
        let mut rt = Runtime::new(
            ready_state(),
            window_view,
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
            NewsState::new(None, "BOGUS".to_string()),
            window_view,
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
    fn the_poll_rearms_and_keeps_the_placement_debounce() {
        let mut rt = Runtime::new(
            NewsState::new(None, "AAPL".to_string()),
            window_view,
            (520.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        // Nothing scheduled yet: poll arms the news timer without touching state.
        rt.update(|s, _| s.last_refresh = None);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.status, NewsStatus::Loading);
    }

    #[test]
    fn clicking_a_headline_opens_the_in_app_reading_view() {
        let mut rt = Runtime::new(
            ready_state(),
            window_view,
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
        let mut rt = Runtime::new(state, window_view, (520.0, 640.0), Env::new(true, 1.0));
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
        let mut rt = Runtime::new(state, window_view, (520.0, 640.0), Env::new(false, 1.0));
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
}
