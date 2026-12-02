//! RustyTrade: a simple spreadsheet-style market quote viewer.
//!
//! A `rune_kit::Table` shows one row per watched symbol, refreshed from Yahoo Finance
//! every 30 seconds. Fetches run on background threads and land back on the UI thread
//! through `AppHandle::update`; a `Tx::wake_after` timer re-arms the next refresh.

#![forbid(unsafe_code)]

mod analysis;
mod chart;
mod config;
mod descriptor;
mod news;
mod persist;
mod provider;
mod quote;
mod sheet;
mod theme;
mod time;
mod yahoo;

use std::time::{Duration, Instant};

use rune::tok::type_;
use rune::{
    App, AppHandle, AppSpec, Cx, El, FileDialogOptions, KeyEvent, PointerPress, TextEdit, Tx,
    WindowGeometry, WindowHandle, WindowPlacement, col, row, text, text_input,
};
use rune_kit::{
    Button, ButtonVariant, Dialog, Kit, Menu, MenuItem, Placement, SortDir, TableState,
    context_menu, root,
};

use std::collections::HashMap;

/// How often the watchlist refreshes itself.
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);

/// Placement updates coalesce for this long before hitting the state file.
const PLACEMENT_DEBOUNCE: Duration = Duration::from_millis(500);

/// Symbols shown on first launch.
const DEFAULT_WATCHLIST: [&str; 8] = [
    "AAPL", "MSFT", "NVDA", "GOOGL", "AMZN", "TSLA", "^FCHI", "BTC-EUR",
];

/// The cell content of one watchlist row.
pub enum RowCell {
    /// Request in flight; the previous quote, if any, stays on screen.
    Loading,
    Ready(provider::Quote),
    Error(String),
}

/// The app's pull-down menus (Rune's native menu bar is macOS-only, so the menu bar is
/// drawn in-app with the kit's `Menu`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuBar {
    File,
    View,
}

impl MenuBar {
    fn label(self) -> &'static str {
        match self {
            MenuBar::File => "File",
            MenuBar::View => "View",
        }
    }

    fn key(self) -> &'static str {
        match self {
            MenuBar::File => "menu-file",
            MenuBar::View => "menu-view",
        }
    }

    const ALL: [MenuBar; 2] = [MenuBar::File, MenuBar::View];
}

/// One watchlist row: the symbol plus its latest fetch outcome.
pub struct Row {
    pub symbol: String,
    pub cell: RowCell,
}

pub struct State {
    rows: Vec<Row>,
    table: TableState,
    input: TextEdit,
    /// Outstanding fetches for the current generation.
    pending: usize,
    /// Bumped on every refresh so late answers from an older cycle are dropped.
    generation: u64,
    /// When the current refresh cycle started (`None` until the first one).
    last_refresh: Option<Instant>,
    /// Wall-clock time of the last completed refresh, formatted once (stable across
    /// view rebuilds: a clock-derived view text would trip Rune's live-only heuristic).
    last_update_text: Option<String>,
    /// Set by the Add/Refresh buttons; `poll` picks it up on the next frame.
    refresh_due: bool,
    /// Right-clicked row: `(symbol, pointer)` while the context menu is open.
    menu: Option<(String, PointerPress)>,
    /// Which pull-down menu of the in-app menu bar is open (`None`: none).
    open_menu: Option<MenuBar>,
    /// One chart window per symbol: `chart-{symbol}` → its window handle.
    pub charts: HashMap<String, WindowHandle>,
    /// One quote-sheet window per descriptor: `sheet-{path-or-id}` → its handle.
    sheets: HashMap<String, WindowHandle>,
    /// Quote-sheet windows restored from the state file, opened by the first `poll`.
    pending_sheets: Vec<(std::path::PathBuf, persist::WindowBox)>,
    /// Counter for unique untitled quote-sheet window keys.
    untitled_sheets: u64,
    /// The *New chart…* dialog: open, with its input and validation error.
    new_chart_open: bool,
    new_chart_input: TextEdit,
    new_chart_error: Option<String>,
    /// Symbols checked against Yahoo before their row is added.
    verifying: Vec<String>,
    /// Last symbol-check error, shown in the status line.
    add_error: Option<String>,
    /// Label-search suggestions awaiting a pick (`None`: no dialog).
    suggestions: Option<Vec<provider::SymbolMatch>>,
    /// The query the current suggestions answer (dialog title).
    suggestions_query: String,
    /// Bumped per label search so stale answers are dropped.
    suggestion_seq: u64,
    /// Chart windows restored from the state file, opened by the first `poll`.
    pending_charts: Vec<persist::SavedChart>,
    /// News windows restored from the state file, opened by the first `poll`.
    pending_news: Vec<(String, persist::WindowBox)>,
    /// A symbol was added or removed and the watchlist needs saving.
    watchlist_dirty: bool,
    /// The watchlist window's latest placement, awaiting the save debounce.
    window_box: Option<persist::WindowBox>,
    /// When the placement last changed (drives the save debounce).
    window_at: Option<Instant>,
    /// Last state-file error, shown in the status line.
    save_error: Option<String>,
    /// Last symbol a click asked to plot (test seam for the chart window forward).
    pub last_opened: Option<String>,
    /// `None` in headless tests; then `start_refresh` is a no-op.
    handle: Option<AppHandle<State>>,
}

impl State {
    fn new(handle: Option<AppHandle<State>>) -> State {
        let rows: Vec<Row> = DEFAULT_WATCHLIST
            .iter()
            .map(|symbol| Row {
                symbol: (*symbol).to_string(),
                cell: RowCell::Loading,
            })
            .collect();
        let mut table = TableState::new();
        table.set_sort("symbol", SortDir::Ascending);
        let mut state = State {
            rows,
            table,
            input: TextEdit::new(""),
            pending: 0,
            generation: 0,
            last_refresh: None,
            last_update_text: None,
            refresh_due: true, // the first poll starts the initial fetch
            menu: None,
            open_menu: None,
            charts: HashMap::new(),
            sheets: HashMap::new(),
            pending_sheets: Vec::new(),
            untitled_sheets: 0,
            verifying: Vec::new(),
            add_error: None,
            suggestions: None,
            suggestions_query: String::new(),
            suggestion_seq: 0,
            new_chart_open: false,
            new_chart_input: TextEdit::new(""),
            new_chart_error: None,
            pending_charts: Vec::new(),
            pending_news: Vec::new(),
            watchlist_dirty: false,
            window_box: None,
            window_at: None,
            save_error: None,
            last_opened: None,
            handle,
        };
        sort_rows(&mut state, "symbol", SortDir::Ascending);
        state
    }

    /// Restores the state file's watchlist and queues its chart windows (opened by the
    /// first `poll`, once the app is running). `None`: no state file yet, so the
    /// default watchlist applies.
    fn from_saved(handle: Option<AppHandle<State>>, saved: Option<persist::SavedState>) -> State {
        let Some(saved) = saved else {
            return State::new(handle);
        };
        let mut state = State::new(handle);
        state.rows = saved
            .watchlist
            .iter()
            .map(|symbol| Row {
                symbol: symbol.clone(),
                cell: RowCell::Loading,
            })
            .collect();
        sort_rows(&mut state, "symbol", SortDir::Ascending);
        state.pending_charts = saved.charts.clone();
        state.pending_sheets = saved
            .sheets
            .iter()
            .map(|sheet| (std::path::PathBuf::from(&sheet.path), sheet.window))
            .collect();
        state.pending_news = saved
            .news
            .iter()
            .map(|news| (news.symbol.clone(), news.window))
            .collect();
        state
    }
}

/// Opens a chart window that is not tied to a watchlist row or quote-sheet table: its
/// own app tracks it, and the state file keeps it across launches (same as any chart).
pub fn open_solo_chart(symbol: String) {
    let key = format!("chart-{symbol}");
    let spec = rune::WindowSpec::from_app(&key, chart::app_for(&symbol, true, None));
    rune::open_window(spec);
    if let Err(error) = persist::upsert_chart(&symbol, Some(persist::WindowBox::default()), 0, None)
    {
        eprintln!("rustytrade: {error}");
    }
}

pub(crate) fn valid_symbol(symbol: &str) -> bool {
    !symbol.is_empty()
        && symbol.len() <= 16
        && symbol
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '^' | '-' | '.' | '=' | ':' | '_'))
}

/// The open-window key of a quote-sheet window.
fn sheet_key(path: &Option<std::path::PathBuf>) -> String {
    match path {
        Some(path) => format!("sheet-{}", path.display()),
        None => "sheet-untitled".to_string(),
    }
}

/// Opens a quote-sheet window for a descriptor. One window per descriptor path: opening
/// a path that is already open brings its window forward instead of duplicating it.
fn open_quote_window(
    s: &mut State,
    path: Option<std::path::PathBuf>,
    descriptor: descriptor::Descriptor,
    load_error: Option<String>,
    placement: Option<persist::WindowBox>,
) {
    let key = if path.is_some() {
        sheet_key(&path)
    } else {
        s.untitled_sheets += 1;
        format!("sheet-untitled-{}", s.untitled_sheets)
    };
    if let Some(window) = s.sheets.get(&key) {
        window.open();
        return;
    }
    let mut spec = rune::WindowSpec::from_app(
        &key,
        quote::app_for(path.clone(), descriptor, load_error, s.handle.is_some()),
    );
    if let Some(window) = placement
        && !window.is_unset()
    {
        if window.position.is_some() {
            spec = spec.window_placement(window.as_placement());
        } else {
            // Wayland: no position is observable, but size and maximized still restore.
            spec.options.physical_size = Some((window.size[0], window.size[1]));
            if window.maximized {
                spec = spec.maximized(true);
            }
        }
    }
    let handle = rune::open_window(spec);
    s.sheets.insert(key, handle);
    if let (Some(path), true, Some(window)) = (&path, s.handle.is_some(), placement) {
        s.save_error = persist::upsert_sheet(&path.to_string_lossy(), window).err();
    }
}

/// Loads a descriptor and opens its quote-sheet window, restoring the geometry saved in
/// the state file if any.
fn open_descriptor(s: &mut State, path: std::path::PathBuf) {
    let saved_window = persist::sheet_window(&path.to_string_lossy());
    match descriptor::load(&path) {
        Ok(descriptor) => {
            open_quote_window(s, Some(path), descriptor, None, saved_window);
        }
        Err(error) => {
            open_quote_window(
                s,
                Some(path),
                descriptor::Descriptor::default(),
                Some(error),
                saved_window,
            );
        }
    }
}

/// The *New chart…* dialog's action: validate the symbol and open its chart window
/// (the chart lives on its own; the watchlist table is untouched).
fn add_chart_from_dialog(s: &mut State) {
    let symbol = s.new_chart_input.text.trim().to_ascii_uppercase();
    if !valid_symbol(&symbol) {
        s.new_chart_error = Some("Enter a valid symbol (e.g. AAPL, ^FCHI, BTC-EUR)".into());
        return;
    }
    if s.handle.is_none() {
        // Headless tests: open immediately, no network verification.
        s.new_chart_open = false;
        s.new_chart_input = TextEdit::new("");
        s.new_chart_error = None;
        open_chart_with(s, symbol, None, None);
        return;
    }
    // Check the symbol first: a bogus code must not open an error window.
    s.new_chart_error = Some(format!("Checking {symbol}…"));
    let Some(handle) = s.handle.clone() else {
        return;
    };
    std::thread::spawn(move || {
        let result = provider::provider().fetch_quote(&symbol).map(|_| ());
        handle.update(move |s: &mut State, tx: &mut Tx| {
            match result {
                Ok(()) => {
                    s.new_chart_open = false;
                    s.new_chart_input = TextEdit::new("");
                    s.new_chart_error = None;
                    open_chart_with(s, symbol, None, None);
                }
                Err(error) => s.new_chart_error = Some(error),
            }
            tx.instant();
        });
    });
}

/// Adds the symbol from the input field and schedules a refresh.
fn add_symbol(s: &mut State) {
    let text = s.input.text.trim().to_string();
    if text.is_empty() {
        return;
    }
    let symbol = text.to_ascii_uppercase();
    if valid_symbol(&symbol) {
        if s.rows.iter().any(|r| r.symbol == symbol) {
            return;
        }
        s.input = TextEdit::new("");
        if s.handle.is_none() {
            // Headless tests: add immediately, no network verification.
            push_row(s, symbol.clone());
            s.refresh_due = true;
            s.watchlist_dirty = true;
            return;
        }
        verify_symbol(s, symbol);
    } else {
        // Not a symbol format (e.g. "Apple Inc"): look the label up.
        s.input = TextEdit::new("");
        if s.handle.is_none() {
            return; // headless tests never touch the network
        }
        search_label(s, text);
    }
}

/// Pushes a row and keeps the sort order.
fn push_row(s: &mut State, symbol: String) {
    s.rows.push(Row {
        symbol,
        cell: RowCell::Loading,
    });
    sort_rows(s, "symbol", SortDir::Ascending);
}

/// Checks a symbol against the data provider before it becomes a row: on success the
/// row is added, on failure the error surfaces in the status line and nothing is
/// added. Headless runs (handle `None`) skip the network.
fn verify_symbol(s: &mut State, symbol: String) {
    let Some(handle) = s.handle.clone() else {
        return;
    };
    if s.verifying.iter().any(|v| v == &symbol) {
        return; // already being checked
    }
    s.verifying.push(symbol.clone());
    s.add_error = None;
    std::thread::spawn(move || {
        match provider::provider().fetch_quote(&symbol) {
            Ok(_) => handle.update(move |s: &mut State, tx: &mut Tx| {
                land_verification(s, &symbol, Ok(()));
                tx.instant();
            }),
            Err(verify_error) => {
                // The code does not exist: look for close labels instead.
                let matches = provider::provider()
                    .search_symbols(&symbol)
                    .unwrap_or_default();
                handle.update(move |s: &mut State, tx: &mut Tx| {
                    land_failed_check(s, &symbol, verify_error, matches);
                    tx.instant();
                });
            }
        }
    });
}

/// Landing of a symbol check: adds the row on success, records the error otherwise.
fn land_verification(s: &mut State, symbol: &str, result: Result<(), String>) {
    s.verifying.retain(|v| v != symbol);
    match result {
        Ok(()) => {
            if !s.rows.iter().any(|r| r.symbol == symbol) {
                push_row(s, symbol.to_string());
                s.refresh_due = true;
                s.watchlist_dirty = true;
            }
        }
        Err(error) => s.add_error = Some(error),
    }
}

/// Landing of a failed check: suggestions when the label search found something,
/// the verification error otherwise.
fn land_failed_check(
    s: &mut State,
    symbol: &str,
    verify_error: String,
    matches: Vec<provider::SymbolMatch>,
) {
    s.verifying.retain(|v| v != symbol);
    if matches.is_empty() {
        s.add_error = Some(verify_error);
    } else {
        s.add_error = None;
        s.suggestions = Some(matches);
        s.suggestions_query = symbol.to_string();
    }
}

/// Searches symbols by label (a free-text query) and opens the suggestions.
fn search_label(s: &mut State, query: String) {
    let Some(handle) = s.handle.clone() else {
        return;
    };
    s.suggestion_seq += 1;
    let seq = s.suggestion_seq;
    std::thread::spawn(move || {
        let result = provider::provider().search_symbols(&query);
        handle.update(move |s: &mut State, tx: &mut Tx| {
            if s.suggestion_seq != seq {
                return; // a newer search superseded this one
            }
            match result {
                Ok(matches) if matches.is_empty() => {
                    s.add_error = Some(format!("No quote found for '{query}'"));
                }
                Ok(matches) => {
                    s.add_error = None;
                    s.suggestions = Some(matches);
                    s.suggestions_query = query;
                }
                Err(error) => s.add_error = Some(error),
            }
            tx.instant();
        });
    });
}

/// Adds a symbol picked from the suggestions.
fn pick_suggestion(s: &mut State, symbol: String) {
    s.suggestions = None;
    if s.rows.iter().any(|r| r.symbol == symbol) {
        return;
    }
    push_row(s, symbol);
    s.refresh_due = true;
    s.watchlist_dirty = true;
}

/// Removes a symbol from the watchlist.
fn remove_symbol(s: &mut State, symbol: &str) {
    s.rows.retain(|r| r.symbol != symbol);
    s.pending = s.pending.min(s.rows.len());
    s.refresh_due = true;
    s.watchlist_dirty = true;
}

/// Opens a dedicated chart window for a symbol. One window per symbol: clicking a symbol
/// whose window is already open brings it forward instead of duplicating it.
pub fn open_chart(s: &mut State, symbol: String) {
    open_chart_with(s, symbol, None, None);
}

/// `placement`: geometry restored from the state file (`None`: record a fresh entry so
/// the window is saved even before its placement arrives — Wayland never reports one).
/// `restored`: the picker state saved with the previous session (`None`: a fresh
/// window starts on 1D and resets any saved range).
fn open_chart_with(
    s: &mut State,
    symbol: String,
    placement: Option<persist::WindowBox>,
    restored: Option<(usize, Option<provider::Range>)>,
) {
    s.last_opened = Some(symbol.clone());
    let key = format!("chart-{symbol}");
    if let Some(window) = s.charts.get(&key) {
        window.open();
        return;
    }
    let mut spec = rune::WindowSpec::from_app(
        &key,
        chart::app_for(&symbol, s.handle.is_some(), restored.clone()),
    );
    if let Some(window) = placement
        && !window.is_unset()
    {
        if window.position.is_some() {
            spec = spec.window_placement(window.as_placement());
        } else {
            // Wayland: no position is observable, but size and maximized still restore.
            spec.options.physical_size = Some((window.size[0], window.size[1]));
            if window.maximized {
                spec = spec.maximized(true);
            }
        }
    }
    let handle = rune::open_window(spec);
    s.charts.insert(key, handle);
    if s.handle.is_some() {
        let record = placement.unwrap_or_default();
        let (index, custom) = restored.unwrap_or((0, None));
        s.save_error = persist::upsert_chart(&symbol, Some(record), index, custom).err();
    }
}

fn quote_of(row: &Row) -> Option<&provider::Quote> {
    match &row.cell {
        RowCell::Ready(quote) => Some(quote),
        _ => None,
    }
}

fn numeric(row: &Row, col: &str) -> Option<f64> {
    let quote = quote_of(row)?;
    match col {
        "price" => Some(quote.price),
        "change" => quote.change,
        "change_pct" => quote.change_pct,
        "low" => quote.day_low,
        "high" => quote.day_high,
        _ => None,
    }
}

fn text_of(row: &Row, col: &str) -> String {
    let quote = quote_of(row);
    match col {
        "symbol" => row.symbol.clone(),
        "name" => quote.map_or_else(String::new, |q| q.name.clone()),
        "currency" => quote.map_or_else(String::new, |q| q.currency.clone()),
        _ => String::new(),
    }
}

fn compare_floats(a: Option<f64>, b: Option<f64>) -> std::cmp::Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

/// Sorts a row list by a table column id (shared with the quote-sheet windows).
pub fn sort_row_list(rows: &mut [Row], col: &str, dir: SortDir) {
    let ord = |a: &Row, b: &Row| match col {
        "price" | "change" | "change_pct" | "low" | "high" => {
            compare_floats(numeric(a, col), numeric(b, col))
        }
        "symbol" | "name" | "currency" => rune_kit::natural_cmp(&text_of(a, col), &text_of(b, col)),
        _ => std::cmp::Ordering::Equal,
    };
    rows.sort_by(|a, b| dir.apply(ord(a, b)));
}

/// Sorts the rows by a table column id (`on_sort` handler and initial order).
pub fn sort_rows(s: &mut State, col: &str, dir: SortDir) {
    sort_row_list(&mut s.rows, col, dir);
}

/// Starts a refresh cycle: one background fetch per symbol, results via `handle.update`.
fn start_refresh(s: &mut State) {
    s.generation = s.generation.wrapping_add(1);
    s.last_refresh = Some(Instant::now());
    s.refresh_due = false;

    let Some(handle) = s.handle.clone() else {
        return;
    };
    if s.rows.is_empty() {
        return;
    }

    let generation = s.generation;
    s.pending = s.rows.len();
    let symbols: Vec<String> = s.rows.iter().map(|r| r.symbol.clone()).collect();
    for symbol in symbols {
        let handle = handle.clone();
        std::thread::spawn(move || {
            let result = provider::provider().fetch_quote(&symbol);
            handle.update(move |s: &mut State, tx: &mut Tx| {
                if s.generation != generation {
                    return; // a newer refresh cycle superseded this fetch
                }
                if let Some(row) = s.rows.iter_mut().find(|r| r.symbol == symbol) {
                    row.cell = match result {
                        Ok(quote) => RowCell::Ready(quote),
                        Err(error) => RowCell::Error(error),
                    };
                }
                s.pending = s.pending.saturating_sub(1);
                if s.pending == 0 {
                    s.last_refresh = Some(Instant::now());
                    s.last_update_text = Some(now_hhmm());
                    tx.wake_after(REFRESH_INTERVAL);
                }
            });
        });
    }
}

/// Runs at the start of every frame and on `wake_after` deadlines.
fn poll(s: &mut State, _clock: f64, tx: &mut Tx) -> bool {
    let mut changed = false;

    // Chart windows restored from the state file open once, after launch.
    if !s.pending_charts.is_empty() {
        let pending = std::mem::take(&mut s.pending_charts);
        for chart in pending {
            open_chart_with(
                s,
                chart.symbol,
                Some(chart.window),
                Some((chart.range_index.unwrap_or(0), chart.custom)),
            );
        }
        changed = true;
    }
    // Quote-sheet windows restored from the state file open once, after launch; their
    // saved geometry is re-read from the state file by open_descriptor.
    if !s.pending_sheets.is_empty() {
        let pending = std::mem::take(&mut s.pending_sheets);
        for (path, _) in pending {
            open_descriptor(s, path);
        }
        changed = true;
    }
    // News windows restored from the state file open once, after launch; open_window
    // re-records their saved geometry in the state file.
    if !s.pending_news.is_empty() {
        let pending = std::mem::take(&mut s.pending_news);
        for (symbol, window) in pending {
            news::open_window(symbol, Some(window));
        }
        changed = true;
    }
    // Chart windows closed by the user drop their stale handles from here.
    for symbol in persist::take_closed_charts() {
        s.charts.remove(&format!("chart-{symbol}"));
        changed = true;
    }
    // Quote-sheet windows closed by the user drop their stale handles from here.
    for path in persist::take_closed_sheets() {
        s.sheets.remove(&format!("sheet-{path}"));
        changed = true;
    }
    // Watchlist membership changed: save it.
    if s.watchlist_dirty {
        s.watchlist_dirty = false;
        if s.handle.is_some() {
            let symbols: Vec<String> = s.rows.iter().map(|r| r.symbol.clone()).collect();
            s.save_error = persist::set_watchlist(&symbols).err();
        }
        changed = true;
    }
    // The window moved or resized: save its placement after a quiet period.
    if let Some(changed_at) = s.window_at {
        let elapsed = changed_at.elapsed();
        if elapsed < PLACEMENT_DEBOUNCE {
            tx.wake_after(PLACEMENT_DEBOUNCE - elapsed);
        } else {
            s.window_at = None;
            if let (true, Some(window)) = (s.handle.is_some(), s.window_box) {
                s.save_error = persist::set_watchlist_window(window).err();
                changed = true;
            }
        }
    }

    if s.pending > 0 {
        return changed;
    }
    let elapsed = s
        .last_refresh
        .map(|t| t.elapsed())
        .unwrap_or(REFRESH_INTERVAL);
    if s.refresh_due || elapsed >= REFRESH_INTERVAL {
        start_refresh(s);
        tx.wake_after(REFRESH_INTERVAL);
        return true;
    }
    tx.wake_after(REFRESH_INTERVAL - elapsed);
    changed
}

/// Saves the watchlist window's placement, debounced through `poll`.
fn watchlist_placement(s: &mut State, placement: WindowPlacement, tx: &mut Tx) -> bool {
    s.window_box = Some(persist::WindowBox::from_placement(&placement));
    if s.window_at.is_none() {
        s.window_at = Some(Instant::now());
        tx.wake_after(PLACEMENT_DEBOUNCE);
    }
    false
}

/// Saves the watchlist window's size and scale when they change (the Wayland path:
/// no positions are observable there, so `on_placement` never fires). The save is
/// gated on the handle in `poll`, like the placement's.
fn watchlist_geometry(s: &mut State, geometry: WindowGeometry, tx: &mut Tx) -> bool {
    let size = [geometry.physical_size.0, geometry.physical_size.1];
    let updated = match s.window_box {
        Some(window) => window.with_geometry(size, geometry.scale_factor, geometry.maximized),
        None => persist::WindowBox::default().with_geometry(
            size,
            geometry.scale_factor,
            geometry.maximized,
        ),
    };
    if s.window_box.as_ref() == Some(&updated) {
        return false; // only the output changed; nothing to save
    }
    s.window_box = Some(updated);
    if s.window_at.is_none() {
        s.window_at = Some(Instant::now());
        tx.wake_after(PLACEMENT_DEBOUNCE);
    }
    false
}

/// Writes the final session state when the app quits, so the file always reflects the
/// last session even if nothing changed during it (first launch, no adds/removes).
/// Incremental saves keep it current meanwhile; this one is authoritative.
fn watchlist_quit(s: &mut State, _tx: &mut Tx) {
    if s.handle.is_none() {
        return; // headless runs and tests never touch the state file
    }
    let symbols: Vec<String> = s.rows.iter().map(|r| r.symbol.clone()).collect();
    let result = persist::set_watchlist(&symbols).and_then(|()| match s.window_box {
        Some(window) => persist::set_watchlist_window(window),
        None => Ok(()),
    });
    s.save_error = result.err();
}

/// The in-app menu bar: one pull-down menu per entry, above the title.
fn menu_bar_row(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let mut bar = row().w_full().gap(2.0);
    for which in MenuBar::ALL {
        bar = bar.child(pull_down_menu(s, k, layer, which));
    }
    bar
}

/// One pull-down menu of the menu bar: a trigger button plus the anchored menu.
fn pull_down_menu(s: &State, k: &Kit, layer: &mut Vec<El>, which: MenuBar) -> El {
    let open = s.open_menu == Some(which);
    let trigger = Button::new(which.label())
        .variant(ButtonVariant::Ghost)
        .expanded(open)
        .on_press(move |st: &mut State| {
            st.open_menu = if st.open_menu == Some(which) {
                None
            } else {
                Some(which)
            };
        })
        .build(k);
    let menu = Menu::new(which.key())
        .trigger(trigger)
        .placement(Placement::BottomStart)
        .open(open)
        .on_close(|st: &mut State| st.open_menu = None);
    match which {
        MenuBar::File => menu
            .item(MenuItem::new("New chart…").on_select(|st: &mut State| {
                st.open_menu = None;
                st.new_chart_open = true;
                st.new_chart_error = None;
            }))
            .item(
                MenuItem::new("New quote sheet").on_select(|st: &mut State| {
                    st.open_menu = None;
                    open_quote_window(st, None, descriptor::Descriptor::default(), None, None);
                }),
            )
            .item(
                MenuItem::new("Open descriptor…").on_select_tx(|st: &mut State, tx: &mut Tx| {
                    st.open_menu = None;
                    let options = FileDialogOptions {
                        title: "Open descriptor".into(),
                        directory: Some(descriptor::ensure_default_dir()),
                        ..FileDialogOptions::default()
                    }
                    .filter("YAML descriptor", &["yaml", "yml"]);
                    tx.open_file(options, |st: &mut State, result, _| match result {
                        Ok(Some(path)) => open_descriptor(st, path),
                        Ok(None) => {}
                        Err(error) => st.save_error = Some(error.to_string()),
                    });
                }),
            )
            .separator()
            .item(
                MenuItem::new("Quit RustyTrade")
                    .shortcut("Ctrl+Q")
                    .on_select_tx(|st: &mut State, tx: &mut Tx| {
                        st.open_menu = None;
                        tx.quit();
                    }),
            )
            .build(k, layer),
        MenuBar::View => {
            menu.item(MenuItem::new("Refresh now").shortcut("Ctrl+R").on_select(
                |st: &mut State| {
                    st.open_menu = None;
                    st.refresh_due = true;
                },
            ))
            .build(k, layer)
        }
    }
}

/// App-level shortcuts: Ctrl+Q quits, Ctrl+R refreshes (`is_command` matches Cmd on
/// macOS and Ctrl elsewhere).
fn app_key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if event.is_command('q') {
        tx.quit();
        return true;
    }
    if event.is_command('r') {
        s.refresh_due = true;
        return true;
    }
    false
}

/// Wall-clock `HH:MM` for the status line (UTC, no date crate).
fn now_hhmm() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    time::format_timestamp(secs, true)
}

fn status_line(s: &State) -> String {
    if let Some(error) = &s.save_error {
        return format!("State save failed: {error}");
    }
    if let Some(error) = &s.add_error {
        return error.clone();
    }
    if let Some((first, rest)) = s.verifying.split_first() {
        return match rest.first() {
            Some(_) => format!("Checking {} and {} more…", first, rest.len()),
            None => format!("Checking {first}…"),
        };
    }
    if s.pending > 0 {
        return format!("Fetching {} of {}…", s.rows.len() - s.pending, s.rows.len());
    }
    match &s.last_update_text {
        Some(at) => format!("{} symbols · updated {} UTC", s.rows.len(), at),
        None => format!("{} symbols", s.rows.len()),
    }
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    let k = Kit::neutral(theme::dark(cx.system_dark()));
    let mut layer = Vec::new();
    let [top, right, bottom, left] = cx.safe_area();
    let padded = |el: El| {
        col()
            .w_full()
            .h_full()
            .fill(theme::page_fill(&k)) // root fill: Rune's window clear color comes from here
            .pt(20.0 + top)
            .pr(20.0 + right)
            .pb(20.0 + bottom)
            .pl(20.0 + left)
            .child(el)
    };

    // The chart lives in its own window; the watchlist always shows here.
    let title = text("RustyTrade").font(type_::TITLE).color(k.c.text_base);
    let status = text(status_line(s))
        .key("status")
        .font(k.ty.text_small)
        .color(k.c.text_muted);

    let field = text_input(&s.input, k.ty.body)
        .key("symbol-input")
        .label("Symbol")
        .placeholder("Add a symbol (e.g. AAPL)", k.c.text_faint)
        .color(k.c.text_base)
        .grow(1.0)
        .h(36.0)
        .padding(10.0)
        .radius(k.radius.md)
        .fill(k.c.bg_base)
        .on_edit(|s: &mut State| &mut s.input)
        .on_submit(|s: &mut State, _| add_symbol(s));

    let add = Button::new("Add")
        .variant(ButtonVariant::Submit)
        .on_press(add_symbol)
        .build(&k);
    let refresh = Button::new("Refresh")
        .on_press(|s: &mut State| s.refresh_due = true)
        .build(&k);

    let body = col()
        .w_full()
        .h_full()
        .gap(12.0)
        .fill(theme::page_fill(&k))
        .child(menu_bar_row(s, &k, &mut layer))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(12.0)
                .child(title)
                .child(status),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(field)
                .child(add)
                .child(refresh),
        )
        .child(
            col()
                .key("sheet")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .radius(k.radius.md)
                .border(1.0, k.c.border_muted)
                .fill(k.c.bg_base)
                .clip_rounded(k.radius.md)
                .child(sheet::table(s, &k)),
        );

    let body = padded(body);

    let body = if let Some((symbol, point)) = s.menu.as_ref() {
        let remove = symbol.clone();
        let news_symbol = symbol.clone();
        context_menu("row-menu", body, Some(*point))
            .item(MenuItem::new(format!("News for {news_symbol}")).on_select(
                move |s: &mut State| {
                    news::open_window(news_symbol.clone(), None);
                    s.menu = None;
                },
            ))
            .item(
                MenuItem::new(format!("Remove {remove}")).on_select(move |s: &mut State| {
                    remove_symbol(s, &remove);
                    s.menu = None;
                }),
            )
            .on_close(|s: &mut State| s.menu = None)
            .build(&k, &mut layer)
    } else {
        body
    };

    if s.new_chart_open {
        let field = text_input(&s.new_chart_input, k.ty.body)
            .key("new-chart-input")
            .label("Symbol")
            .placeholder("Symbol (e.g. AAPL, ^FCHI, BTC-EUR)", k.c.text_faint)
            .color(k.c.text_base)
            .grow(1.0)
            .h(36.0)
            .padding(10.0)
            .radius(k.radius.md)
            .fill(k.c.bg_base)
            .on_edit(|s: &mut State| &mut s.new_chart_input)
            .on_submit(|s: &mut State, _| add_chart_from_dialog(s));
        let add = Button::new("Open chart")
            .variant(ButtonVariant::Submit)
            .on_press(add_chart_from_dialog)
            .build(&k)
            .key("new-chart-add");
        let mut form = row().w_full().gap(8.0).child(field).child(add);
        if let Some(error) = &s.new_chart_error {
            form = form.child(
                text(error.clone())
                    .font(k.ty.text_small)
                    .color(k.c.danger.fg),
            );
        }
        Dialog::new("new-chart", "New chart")
            .description("Plot a symbol without adding it to the watchlist")
            .fit()
            .open(true)
            .on_close(|s: &mut State| s.new_chart_open = false)
            .child(form.padding(16.0))
            .build(&k, &mut layer);
    }

    if let Some(matches) = &s.suggestions {
        let mut dialog = Dialog::new(
            "suggestions",
            format!("No quote for '{}' — did you mean:", s.suggestions_query),
        )
        .fit()
        .open(true)
        .on_close(|s: &mut State| s.suggestions = None);
        for (i, suggestion) in matches.iter().enumerate() {
            let symbol = suggestion.symbol.clone();
            dialog = dialog.child(
                row()
                    .key(format!("suggestion{i}"))
                    .w_full()
                    .padding(8.0)
                    .gap(12.0)
                    .radius(k.radius.sm)
                    .on_press(move |s: &mut State| pick_suggestion(s, symbol.clone()))
                    .child(
                        text(&suggestion.symbol)
                            .font(k.ty.ui_medium)
                            .color(k.c.text_base),
                    )
                    .child(
                        text(&suggestion.name)
                            .font(k.ty.text_small)
                            .color(k.c.text_muted)
                            .wrap()
                            .grow(1.0)
                            .shrink(),
                    )
                    .child(
                        text(&suggestion.exchange)
                            .font(k.ty.text_small)
                            .color(k.c.text_muted),
                    ),
            );
        }
        dialog.build(&k, &mut layer);
    }

    root(body, layer)
}

fn is_headless(args: &[String]) -> bool {
    args.iter().any(|a| a.starts_with("--"))
}

/// Applies the configured windowing backend before the event loop is built. Wayland
/// cannot observe (or set) window positions — the protocol exposes no global
/// coordinates to clients — so `backend: x11` re-execs the app under XWayland
/// (winit picks X11 when `WAYLAND_DISPLAY` is unset and `DISPLAY` is set), where
/// placements are reportable and session persistence works fully. The guard flag
/// keeps the re-exec single-shot; headless runs open no windows and skip it.
fn apply_backend(args: &[String]) {
    if is_headless(args) {
        return; // headless flags: no window opens, the backend does not matter
    }
    if std::env::var_os("RUSTYTRADE_BACKEND_FORCED").is_some() {
        return; // already re-execed once
    }
    if config::load().backend != config::Backend::X11 {
        return;
    }
    force_x11(args);
}

/// Replaces the process image with the same app under a Wayland-scrubbed
/// environment, so winit falls back to X11 (XWayland). Never returns on success.
#[cfg(unix)]
fn force_x11(args: &[String]) {
    use std::os::unix::process::CommandExt;

    let Ok(exe) = std::env::current_exe() else {
        eprintln!("rustytrade: cannot resolve the executable for the x11 backend");
        return;
    };
    // `exec` only returns when it failed; on success the process image is replaced.
    // The resolved appearance rides along in the environment: the child re-runs
    // `main` with these (theme-free) arguments, and the CLI flag it came from is
    // gone by then.
    let error = std::process::Command::new(exe)
        .args(args)
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env("RUSTYTRADE_BACKEND_FORCED", "1")
        .env(theme::ENV_VAR, theme::settings().appearance.as_str())
        .exec();
    eprintln!("rustytrade: x11 re-exec failed, staying on Wayland: {error}");
}

/// No x11 forcing off Unix (macOS/Windows report placements natively anyway).
#[cfg(not(unix))]
fn force_x11(_args: &[String]) {}

fn main() {
    // `-theme`/`--theme` overrides the config file's appearance and is stripped
    // from the arguments (so Rune's own flag parsing and the windowed/headless
    // detection never see it); the process-wide appearance is installed before
    // any window opens.
    let (theme_override, args) =
        theme::parse_override(&std::env::args().skip(1).collect::<Vec<_>>());
    // Precedence: command line, then the x11 re-exec's environment variable, then
    // the config file.
    theme::init(
        config::load().theme.into(),
        theme_override.or_else(theme::env_override),
    );

    // `--chart SYMBOL` runs the chart window standalone (headless snapshots, debugging).
    if let Some(pos) = args.iter().position(|a| a == "--chart") {
        let symbol = args
            .get(pos + 1)
            .cloned()
            .unwrap_or_else(|| "AAPL".to_string());
        let rest: Vec<String> = args
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != pos && *i != pos + 1)
            .map(|(_, a)| a.clone())
            .collect();
        apply_backend(&rest);
        chart::app_for(&symbol, false, None).args(rest).run();
        return;
    }
    apply_backend(&args);

    // Watchlist window: one app with its own state and poll-driven refresh. Chart
    // windows are opened on demand, one per symbol, through `rune::open_window`.
    if !is_headless(&args) {
        config::ensure_default_file();
    }
    let saved = persist::load();
    let mut spec = AppSpec::new("RustyTrade", (1080.0, 640.0), || unreachable!(), view);
    spec.poll = Some(poll);
    spec.on_key = Some(app_key);
    let mut watchlist_app = theme::decorate(
        App::new(spec)
            .on_placement(watchlist_placement)
            .on_window_geometry(watchlist_geometry)
            .on_quit(watchlist_quit),
    );
    if let Some(window) = saved.as_ref().and_then(|saved| saved.watchlist_window)
        && !window.is_unset()
    {
        watchlist_app = watchlist_app.window_placement(window.as_placement());
    }
    let own_handle = watchlist_app.handle();
    let init_own = own_handle.clone();
    watchlist_app
        .init(move || State::from_saved(Some(init_own), saved))
        .run();
    let _ = own_handle;
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Key, Mods, Runtime};

    #[test]
    fn every_watchlist_row_leads_with_chart_and_news_icons() {
        let mut rt = Runtime::new(State::new(None), view, (1080.0, 640.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let icons: Vec<_> = rt
            .elements()
            .into_iter()
            .filter(|e| e.role == "icon")
            .collect();
        for key in ["chart-AAPL", "news-AAPL"] {
            assert!(
                icons.iter().any(|e| e.key.as_deref() == Some(key)),
                "watchlist row {key} icon: {icons:?}"
            );
        }
    }

    fn row(symbol: &str, cell: RowCell) -> Row {
        Row {
            symbol: symbol.to_string(),
            cell,
        }
    }

    fn ready(symbol: &str, price: f64, change: f64) -> RowCell {
        RowCell::Ready(provider::Quote {
            symbol: symbol.to_string(),
            name: format!("{symbol} Inc."),
            currency: "USD".into(),
            exchange: "Test".into(),
            price,
            previous_close: Some(price - change),
            change: Some(change),
            change_pct: Some(change / (price - change) * 100.0),
            day_low: None,
            day_high: None,
        })
    }

    #[test]
    fn default_watchlist_is_sorted_by_symbol() {
        let state = State::new(None);
        let symbols: Vec<&str> = state.rows.iter().map(|r| r.symbol.as_str()).collect();
        let mut sorted = symbols.clone();
        sorted.sort_by(|a, b| rune_kit::natural_cmp(a, b));
        assert_eq!(symbols, sorted);
        assert_eq!(symbols.len(), DEFAULT_WATCHLIST.len());
    }

    #[test]
    fn add_symbol_uppercases_rejects_garbage_and_dedupes() {
        let mut state = State::new(None);
        state.refresh_due = false; // the initial fetch is not part of this test

        state.input = TextEdit::new("aapl");
        add_symbol(&mut state);
        assert!(!state.refresh_due, "an existing symbol schedules nothing");
        assert_eq!(
            state.rows.iter().filter(|r| r.symbol == "AAPL").count(),
            1,
            "no duplicate row"
        );

        state.input = TextEdit::new("  itm ");
        add_symbol(&mut state);
        assert!(
            state.rows.iter().any(|r| r.symbol == "ITM"),
            "added (sorted into place)"
        );

        state.input = TextEdit::new("bad symbol!");
        add_symbol(&mut state);
        assert!(
            !state.rows.iter().any(|r| r.symbol == "BAD SYMBOL!"),
            "rejected"
        );

        state.input = TextEdit::new("itm");
        add_symbol(&mut state);
        assert_eq!(
            state.rows.iter().filter(|r| r.symbol == "ITM").count(),
            1,
            "deduped"
        );
    }

    #[test]
    fn sort_rows_orders_numeric_and_text_columns() {
        let mut state = State::new(None);
        state.rows = vec![
            row("AAA", ready("AAA", 100.0, 1.0)),
            row("BBB", ready("BBB", 300.0, -1.0)),
            row("CCC", ready("CCC", 200.0, 0.0)),
        ];

        sort_rows(&mut state, "price", SortDir::Descending);
        let prices: Vec<f64> = state
            .rows
            .iter()
            .map(|r| match &r.cell {
                RowCell::Ready(q) => q.price,
                _ => f64::NAN,
            })
            .collect();
        assert_eq!(prices, vec![300.0, 200.0, 100.0]);

        sort_rows(&mut state, "change", SortDir::Ascending);
        let symbols: Vec<&str> = state.rows.iter().map(|r| r.symbol.as_str()).collect();
        assert_eq!(symbols, vec!["BBB", "CCC", "AAA"]);

        sort_rows(&mut state, "symbol", SortDir::Descending);
        let symbols: Vec<&str> = state.rows.iter().map(|r| r.symbol.as_str()).collect();
        assert_eq!(symbols, vec!["CCC", "BBB", "AAA"]);
    }

    #[test]
    fn remove_symbol_drops_the_row() {
        let mut state = State::new(None);
        let before = state.rows.len();
        remove_symbol(&mut state, "AAPL");
        assert_eq!(state.rows.len(), before - 1);
        assert!(!state.rows.iter().any(|r| r.symbol == "AAPL"));
    }

    #[test]
    fn add_and_remove_mark_the_watchlist_for_saving() {
        let mut state = State::new(None);
        state.watchlist_dirty = false;

        state.input = TextEdit::new("itm");
        add_symbol(&mut state);
        assert!(state.watchlist_dirty, "an added symbol is saved");

        state.watchlist_dirty = false;
        remove_symbol(&mut state, "ITM");
        assert!(state.watchlist_dirty, "a removed symbol is saved");
    }

    #[test]
    fn from_saved_restores_the_watchlist_and_queues_charts() {
        let saved = persist::SavedState {
            watchlist: vec!["TSLA".into(), "AAPL".into()],
            charts: vec![
                persist::SavedChart {
                    symbol: "MSFT".into(),
                    window: persist::WindowBox {
                        position: Some([100, 200]),
                        size: [960, 600],
                        scale: 1.0,
                        maximized: false,
                    },
                    range_index: Some(2),
                    custom: None,
                },
                persist::SavedChart {
                    symbol: "NVDA".into(),
                    window: persist::WindowBox::default(),
                    range_index: None,
                    custom: None,
                },
            ],
            ..persist::SavedState::default()
        };
        let state = State::from_saved(None, Some(saved));
        let symbols: Vec<&str> = state.rows.iter().map(|r| r.symbol.as_str()).collect();
        assert_eq!(symbols, vec!["AAPL", "TSLA"], "restored and sorted");
        assert!(state.refresh_due, "the initial fetch still runs");
        assert_eq!(
            state
                .pending_charts
                .iter()
                .map(|c| c.symbol.as_str())
                .collect::<Vec<_>>(),
            vec!["MSFT", "NVDA"]
        );
        assert_eq!(
            state.pending_charts[0].range_index,
            Some(2),
            "the saved range rides along"
        );
        assert!(state.charts.is_empty(), "windows open on the first poll");
    }

    #[test]
    fn from_saved_keeps_an_emptied_watchlist_empty() {
        let state = State::from_saved(None, Some(persist::SavedState::default()));
        assert!(state.rows.is_empty(), "no fallback to the defaults");
        assert!(state.pending_charts.is_empty());
    }

    #[test]
    fn from_saved_without_a_file_uses_the_default_watchlist() {
        let state = State::from_saved(None, None);
        assert_eq!(state.rows.len(), DEFAULT_WATCHLIST.len());
        assert!(state.pending_charts.is_empty());
    }

    #[test]
    fn quitting_without_a_handle_never_touches_the_state_file() {
        let mut state = State::new(None);
        watchlist_quit(&mut state, &mut Tx::default());
        assert_eq!(state.save_error, None, "the save was skipped, not failed");
    }

    #[test]
    fn open_chart_without_a_handle_does_not_touch_the_state_file() {
        // Headless tests build states with `handle: None`; persistence is skipped so
        // tests never write the user's real state file.
        let mut state = State::new(None);
        open_chart(&mut state, "AAPL".to_string());
        assert_eq!(state.save_error, None);
        assert!(state.pending_charts.is_empty());
        assert_eq!(state.last_opened.as_deref(), Some("AAPL"));
    }

    #[test]
    fn open_chart_forwards_to_the_chart_window() {
        let mut state = State::new(None);
        open_chart(&mut state, "AAPL".to_string());
        assert_eq!(state.last_opened.as_deref(), Some("AAPL"));

        open_chart(&mut state, "MSFT".to_string());
        assert_eq!(state.last_opened.as_deref(), Some("MSFT"));
    }

    #[test]
    fn the_file_menu_opens_shows_quit_and_closes_on_a_second_click() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find("menu-file-trigger").expect("the File menu trigger");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.open_menu, Some(MenuBar::File));
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(
            texts.iter().any(|t| t == "Quit RustyTrade"),
            "quit item mounted: {texts:?}"
        );
        assert!(texts.iter().any(|t| t == "Ctrl+Q"), "shortcut shown");

        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.open_menu, None, "the trigger toggles it closed");
    }

    #[test]
    fn clicking_another_menu_first_closes_then_opens() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let (fx, fy) = rt.find("menu-file-trigger").expect("File trigger");
        rt.pointer_down(fx, fy);
        rt.pointer_up(fx, fy);
        rt.frame(0.0);
        assert_eq!(rt.state.open_menu, Some(MenuBar::File));

        // While the File menu is open, its modal layer takes the first click on the
        // View trigger: the menu closes; the second click opens View.
        let (vx, vy) = rt.find("menu-view-trigger").expect("View trigger");
        rt.pointer_down(vx, vy);
        rt.pointer_up(vx, vy);
        rt.frame(0.0);
        assert_eq!(rt.state.open_menu, None, "the first click only closes");
        rt.pointer_down(vx, vy);
        rt.pointer_up(vx, vy);
        rt.frame(0.0);
        assert_eq!(rt.state.open_menu, Some(MenuBar::View));
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(texts.iter().any(|t| t == "Refresh now"), "{texts:?}");
    }

    #[test]
    fn ctrl_r_refreshes_through_the_app_key_handler() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.on_key = Some(app_key);
        rt.frame(0.0);
        rt.update(|s, _| s.refresh_due = false);
        rt.frame(0.0);
        assert!(!rt.state.refresh_due);
        rt.key(KeyEvent {
            key: Key::Command('r'),
            mods: Mods::default(),
        });
        rt.frame(0.0);
        assert!(rt.state.refresh_due, "Ctrl+R schedules a refresh");
    }

    #[test]
    fn the_file_menu_lists_the_new_entries() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find("menu-file-trigger").expect("File trigger");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        for expected in ["New chart…", "New quote sheet", "Open descriptor…"] {
            assert!(texts.iter().any(|t| t == expected), "{expected}: {texts:?}");
        }
    }

    #[test]
    fn the_new_chart_dialog_opens_a_solo_chart() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let (mx, my) = rt.find("menu-file-trigger").expect("File trigger");
        rt.pointer_down(mx, my);
        rt.pointer_up(mx, my);
        rt.frame(0.0);
        let (x, y) = rt.find("menu-file-item0").expect("New chart item");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.state.new_chart_open, "the dialog is open");
        assert_eq!(rt.state.last_opened, None);

        // An invalid symbol keeps the dialog open with an error.
        rt.update(|s, _| s.new_chart_input = TextEdit::new("bad symbol!"));
        let (bx, by) = rt
            .find("new-chart-add")
            .expect("the dialog's Open chart button");
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(0.0);
        assert!(rt.state.new_chart_open, "invalid symbol: dialog stays");
        assert!(rt.state.new_chart_error.is_some());

        rt.update(|s, _| s.new_chart_input = TextEdit::new("itm"));
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(0.0);
        assert!(!rt.state.new_chart_open, "valid symbol: dialog closes");
        assert_eq!(
            rt.state.last_opened.as_deref(),
            Some("ITM"),
            "the chart window opened without a watchlist row"
        );
        assert!(
            !rt.state.rows.iter().any(|r| r.symbol == "ITM"),
            "the watchlist is untouched"
        );
    }

    #[test]
    fn a_new_quote_sheet_opens_its_window() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let (mx, my) = rt.find("menu-file-trigger").expect("File trigger");
        rt.pointer_down(mx, my);
        rt.pointer_up(mx, my);
        rt.frame(0.0);
        let (x, y) = rt.find("menu-file-item1").expect("New quote sheet item");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.sheets.len(), 1, "the sheet window is tracked");
    }

    #[test]
    fn a_failed_symbol_check_adds_nothing_and_reports_the_error() {
        let mut state = State::new(None);
        state.verifying.push("SGO".to_string());

        land_verification(&mut state, "SGO", Err("no data for SGO".into()));
        assert!(
            !state.rows.iter().any(|r| r.symbol == "SGO"),
            "a bogus symbol never becomes a row"
        );
        assert!(!state.watchlist_dirty, "nothing changed");
        assert_eq!(state.add_error.as_deref(), Some("no data for SGO"));
        assert!(state.verifying.is_empty(), "the check is settled");
        assert!(
            status_line(&state).contains("no data for SGO"),
            "the error shows: {}",
            status_line(&state)
        );
    }

    #[test]
    fn a_successful_symbol_check_adds_the_row_and_marks_the_watchlist() {
        let mut state = State::new(None);
        state.refresh_due = false;
        state.verifying.push("ITM".to_string());

        land_verification(&mut state, "ITM", Ok(()));
        assert!(state.rows.iter().any(|r| r.symbol == "ITM"));
        assert!(state.refresh_due, "the new row is fetched");
        assert!(state.watchlist_dirty, "the watchlist is saved");
        assert_eq!(state.add_error, None);
        assert!(state.verifying.is_empty());
    }

    #[test]
    fn the_status_line_shows_pending_checks() {
        let mut state = State::new(None);
        state.verifying = vec!["SGO".to_string()];
        assert!(
            status_line(&state).contains("Checking SGO"),
            "{}",
            status_line(&state)
        );
        state.verifying = vec!["SGO".to_string(), "XYZ".to_string()];
        assert!(
            status_line(&state).contains("Checking SGO and 1 more"),
            "{}",
            status_line(&state)
        );
    }

    #[test]
    fn a_failed_check_with_matches_opens_the_suggestions() {
        let mut state = State::new(None);
        state.verifying.push("SGO".to_string());

        land_failed_check(
            &mut state,
            "SGO",
            "no data for SGO".into(),
            vec![provider::SymbolMatch {
                symbol: "SGO.PA".into(),
                name: "Somogyi".into(),
                exchange: "PAR".into(),
            }],
        );
        assert!(state.add_error.is_none());
        assert_eq!(state.suggestions_query, "SGO");
        assert_eq!(state.suggestions.as_ref().map(|s| s.len()), Some(1));

        // Picking a suggestion adds the row (symbol as returned by Yahoo).
        pick_suggestion(&mut state, "SGO.PA".to_string());
        assert!(state.rows.iter().any(|r| r.symbol == "SGO.PA"));
        assert!(state.refresh_due);
        assert!(state.watchlist_dirty);
        assert_eq!(state.suggestions, None, "the dialog closed");
    }

    #[test]
    fn a_failed_check_without_matches_keeps_the_error() {
        let mut state = State::new(None);
        state.verifying.push("SGO".to_string());

        land_failed_check(&mut state, "SGO", "no data for SGO".into(), Vec::new());
        assert_eq!(state.suggestions, None);
        assert_eq!(state.add_error.as_deref(), Some("no data for SGO"));
    }

    #[test]
    fn a_row_press_opens_the_chart_window() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find("AAPL").expect("the AAPL row");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(
            rt.state.last_opened.as_deref(),
            Some("AAPL"),
            "the click asks for the chart window"
        );
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("status")),
            "the watchlist stays on screen"
        );
    }

    #[test]
    fn a_secondary_press_opens_the_remove_menu_and_its_item_removes_the_row() {
        use rune::el;

        fn menu_view(s: &State, cx: &mut Cx<State>) -> El {
            let k = Kit::neutral(cx.system_dark());
            let mut layer = Vec::new();
            let trigger = el()
                .size(400.0, 200.0)
                .on_secondary_press(|s: &mut State, point, _| {
                    s.menu = Some((s.rows[0].symbol.clone(), point));
                });
            let body = context_menu("row-menu", trigger, s.menu.as_ref().map(|(_, p)| *p))
                .item(MenuItem::new("Remove").on_select(|s: &mut State| {
                    let symbol = s
                        .menu
                        .as_ref()
                        .map(|(sym, _)| sym.clone())
                        .unwrap_or_default();
                    remove_symbol(s, &symbol);
                    s.menu = None;
                }))
                .on_close(|s: &mut State| s.menu = None)
                .build(&k, &mut layer);
            root(body, layer)
        }

        let mut rt = Runtime::new(
            State::new(None),
            menu_view,
            (400.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.secondary_down(200.0, 100.0);
        rt.secondary_up(200.0, 100.0);
        rt.frame(0.0);
        for _ in 0..60 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.state.menu.is_some(), "the menu state is set");
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("row-menu-menu")),
            "the menu is mounted"
        );

        let before = rt.state.rows.len();
        let (x, y) = rt.find("row-menu-item0").expect("menu item");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.rows.len(), before - 1, "the row was removed");
        assert!(rt.state.menu.is_none(), "the menu closed");
    }
}
