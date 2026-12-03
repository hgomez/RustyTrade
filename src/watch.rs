//! The Market Watch panel: one window with tabbed quote lists.
//!
//! The primary panel hosts the built-in watchlist (the workspace's first tab,
//! persisted in the state file) and is the app's main window. Secondary panels
//! (opened with the toolbar's `+`) host descriptor-backed and untitled lists of
//! their own and persist in the workspace as `quotes[]` entries. Every panel
//! shares the chart/news window registries, so a symbol has one chart window
//! across all panels.

//! The Market Watch panel: one window with tabbed quote lists.
//!
//! The primary panel hosts the built-in watchlist (the workspace's first tab,
//! persisted in the state file) and is the app's main window. Secondary panels
//! (opened with the toolbar's `+`) host descriptor-backed and untitled lists of
//! their own and persist in the workspace as `quotes[]` entries. Every panel
//! shares the chart/news window registries, so a symbol has one chart window
//! across all panels.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rune::tok::type_;
use rune::{
    App, AppHandle, AppSpec, Cx, El, FileDialogOptions, Key, KeyEvent, TextEdit, Tx,
    WindowGeometry, WindowHandle, WindowPlacement, col, row, text, text_input,
};
use rune_kit::{
    Button, ButtonVariant, Dialog, IconButton, IconButtonVariant, Kit, Menu, MenuItem, Placement,
    SortDir, TableState, Toolbar, glyphs, root,
    shell::{TabItem, TabOrientation, TabStrip},
};

use crate::icons::{MENU_ICON, REFRESH_ICON, SAVE_ICON};
use crate::lists::{List, slug, sort_row_list};
use crate::{DEFAULT_WATCHLIST, chart, descriptor, news, persist, provider, sheet, theme, time};

/// How often the quote lists refresh themselves.
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);

/// Placement updates coalesce for this long before hitting the state file.
const PLACEMENT_DEBOUNCE: Duration = Duration::from_millis(500);

/// The tab key of the built-in watchlist (the first, never-closable tab).
const WATCHLIST_KEY: &str = "watchlist";

/// Which Market Watch panel a window is: the primary one (the app's main window,
/// hosting the built-in watchlist) or a secondary one (by its stable id, persisted
/// in the workspace's `quotes[]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Panel {
    Primary,
    Secondary(String),
}

impl Panel {
    /// The open-window key of the panel's app.
    fn key(&self) -> String {
        match self {
            Panel::Primary => "watch-primary".to_string(),
            Panel::Secondary(id) => format!("watch-{id}"),
        }
    }
}

/// How a panel arranges its panes inside the pane area (D-031 step 3).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PaneLayout {
    /// A tab strip over one visible pane (one pane at a time).
    #[default]
    Tabs,
    /// Every pane visible at once in an even split tree.
    Tiled,
    /// Two columns of tab strips (two panes visible at once).
    Split,
}

impl PaneLayout {
    fn as_str(self) -> &'static str {
        match self {
            PaneLayout::Tabs => "tabs",
            PaneLayout::Tiled => "tiled",
            PaneLayout::Split => "split",
        }
    }

    fn parse(raw: &str) -> Option<PaneLayout> {
        match raw {
            "tabs" => Some(PaneLayout::Tabs),
            "tiled" => Some(PaneLayout::Tiled),
            "split" => Some(PaneLayout::Split),
            _ => None,
        }
    }
}

impl From<crate::config::Layout> for PaneLayout {
    fn from(layout: crate::config::Layout) -> PaneLayout {
        match layout {
            crate::config::Layout::Tabs => PaneLayout::Tabs,
            crate::config::Layout::Tiled => PaneLayout::Tiled,
            crate::config::Layout::Split => PaneLayout::Split,
        }
    }
}

/// The open Market Watch panels (their handles, so `+` can focus an open one and a
/// workspace switch can close the secondaries).
static PANELS: Mutex<Option<HashMap<String, WindowHandle>>> = Mutex::new(None);

fn with_panels<R>(f: impl FnOnce(&mut HashMap<String, WindowHandle>) -> R) -> R {
    let mut guard = PANELS.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(HashMap::new))
}

/// How many secondary panels are open.
pub fn secondary_count() -> usize {
    with_panels(|panels| panels.len())
}

/// Closes every open secondary panel (a workspace switch); returns how many.
pub fn close_secondaries() -> usize {
    let handles = with_panels(std::mem::take);
    for handle in handles.values() {
        handle.close();
    }
    handles.len()
}

/// Allocates the next free secondary-panel id (`watch-2`, `watch-3`, …).
fn next_panel_id() -> String {
    let next = with_panels(|panels| {
        panels
            .keys()
            .filter_map(|k| k.strip_prefix("watch-").and_then(|n| n.parse::<u64>().ok()))
            .max()
            .unwrap_or(1)
            + 1
    });
    format!("watch-{next}")
}

/// Opens a secondary Market Watch panel (an empty one with a fresh untitled list),
/// or brings an already-open one forward. The panel persists in the workspace.
pub fn open_secondary_panel(live: bool) {
    let id = next_panel_id();
    let key = Panel::Secondary(id.clone()).key();
    let spec = rune::WindowSpec::from_app(&key, app_for(Panel::Secondary(id.clone()), live));
    let handle = rune::open_window(spec);
    with_panels(|panels| panels.insert(id.clone(), handle));
    if live
        && let Err(error) =
            persist::upsert_quote_panel(&id, persist::WindowBox::default(), Vec::new())
    {
        eprintln!("rustytrade: {error}");
    }
}

pub struct State {
    /// One quote list per tab; `lists[0]` is the built-in watchlist.
    pub(crate) lists: Vec<List>,
    /// The active tab (shown in the table and targeted by the add-symbol input).
    pub(crate) active: usize,
    input: TextEdit,
    /// When the current refresh cycle started (`None` until the first one).
    last_refresh: Option<Instant>,
    /// Wall-clock time of the last completed refresh, formatted once (stable across
    /// view rebuilds: a clock-derived view text would trip Rune's live-only heuristic).
    last_update_text: Option<String>,
    /// Set by the Add button, the refresh icon or Ctrl+R; `poll` picks it up.
    refresh_due: bool,
    /// Symbols awaiting removal confirmation (Delete on selected/cursored rows).
    pending_removal: Option<Vec<String>>,
    /// Whether the app menu (the toolbar's trailing pull-down) is open.
    open_menu: bool,
    /// A tab rename in progress: `(list key, editor)`; committed on Enter.
    renaming: Option<(String, TextEdit)>,
    /// The table is focused on the first poll (keyboard-first: arrows and `g` work
    /// without a prior click).
    table_focus_pending: bool,
    /// Which Market Watch panel this window is (the primary hosts the watchlist).
    panel: Panel,
    /// Chart windows restored from the state file, opened by the first `poll`.
    pending_charts: Vec<persist::SavedChart>,
    /// Panes embedded in this panel's pane area (one per symbol: news, charts).
    panes: Vec<Pane>,
    /// A chart state receiving events for panes closed mid-interaction (the
    /// chart pane's routed handlers must always find a state to act on).
    detached_chart: chart::ChartState,
    /// The shown news pane (its symbol; `None`: the first pane).
    active_pane: Option<String>,
    /// The pane area's split ratio (table share), dragged by the divider.
    pane_split: f32,
    /// How this panel arranges its panes.
    layout: PaneLayout,
    /// The shown pane per column in the split layout (one slot per column).
    column_active: [Option<String>; 2],
    /// News symbols restored from the workspace, opened as panes by the first `poll`.
    pending_news: Vec<String>,
    /// Secondary Market Watch panels restored from the workspace, opened by the
    /// first `poll` (the primary drives their reopening).
    pending_panels: Vec<persist::SavedQuote>,
    /// Descriptor paths restored from the state file, opened as tabs by the first
    /// `poll` (the watchlist tab exists from the start).
    pending_lists: Vec<PathBuf>,
    /// Counter for unique untitled list tab keys.
    untitled_lists: u64,
    /// The workspace these panels belong to, and every saved name (the menu's list).
    workspace: String,
    workspaces: Vec<String>,
    /// A workspace switch in progress: the old name, its panel snapshot, and how many
    /// chart windows are still closing; `poll` finalizes when everything has closed.
    switching: Option<WorkspaceSwitch>,
    /// The *Save workspace as…* dialog: open, with its name input and error.
    workspace_save_open: bool,
    workspace_save_input: TextEdit,
    workspace_save_error: Option<String>,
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
    /// A list's membership or the open-tab set changed: the state file needs saving.
    lists_dirty: bool,
    /// The window's latest placement, awaiting the save debounce.
    window_box: Option<persist::WindowBox>,
    /// When the placement last changed (drives the save debounce).
    window_at: Option<Instant>,
    /// Last state-file error, shown in the status line.
    save_error: Option<String>,
    /// Last symbol a click asked to plot (test seam for the chart window forward).
    pub last_opened: Option<String>,
    /// Last symbol whose news window was asked for (test seam, like `last_opened`).
    pub last_news: Option<String>,
    /// Set by `on_quit` so a secondary panel's close hook keeps its entry (the app
    /// is quitting, so the panel should reopen on the next launch).
    quitting: bool,
    /// `None` in headless tests; then `start_refresh` is a no-op.
    handle: Option<AppHandle<State>>,
}

impl State {
    fn new(handle: Option<AppHandle<State>>) -> State {
        let mut table = TableState::new();
        table.set_sort("symbol", SortDir::Ascending);
        let mut state = State {
            lists: vec![List::watchlist(
                DEFAULT_WATCHLIST.iter().map(|s| s.to_string()).collect(),
            )],
            active: 0,
            input: TextEdit::new(""),
            last_refresh: None,
            last_update_text: None,
            refresh_due: true, // the first poll starts the initial fetch
            pending_removal: None,
            open_menu: false,
            renaming: None,
            table_focus_pending: true,
            panel: Panel::Primary,
            pending_charts: Vec::new(),
            panes: Vec::new(),
            detached_chart: chart::ChartState::new(None),
            active_pane: None,
            pane_split: 0.5,
            layout: PaneLayout::Tabs,
            column_active: [None, None],
            pending_news: Vec::new(),
            pending_panels: Vec::new(),
            pending_lists: Vec::new(),
            untitled_lists: 0,
            workspace: persist::DEFAULT_WORKSPACE.to_string(),
            workspaces: vec![persist::DEFAULT_WORKSPACE.to_string()],
            switching: None,
            workspace_save_open: false,
            workspace_save_input: TextEdit::new(""),
            workspace_save_error: None,
            new_chart_open: false,
            new_chart_input: TextEdit::new(""),
            new_chart_error: None,
            verifying: Vec::new(),
            add_error: None,
            suggestions: None,
            suggestions_query: String::new(),
            suggestion_seq: 0,
            lists_dirty: false,
            window_box: None,
            window_at: None,
            save_error: None,
            last_opened: None,
            last_news: None,
            quitting: false,
            handle,
        };
        state.lists[0].table.set_sort("symbol", SortDir::Ascending);
        state
    }

    /// The active list (the tab the table shows and the add-symbol input targets).
    pub fn active(&self) -> &List {
        &self.lists[self.active]
    }

    fn active_mut(&mut self) -> &mut List {
        let active = self.active;
        &mut self.lists[active]
    }

    fn active_key(&self) -> String {
        self.lists[self.active].key.clone()
    }

    fn list_index(&self, key: &str) -> Option<usize> {
        self.lists.iter().position(|l| l.key == key)
    }

    fn list_mut_by_key(&mut self, key: &str) -> Option<&mut List> {
        self.list_index(key).map(|i| &mut self.lists[i])
    }

    /// The total number of fetches still in flight across every list.
    fn pending_total(&self) -> usize {
        self.lists.iter().map(|l| l.pending).sum()
    }

    /// Restores a workspace's panels and queues its chart/news windows (opened by the
    /// first `poll`, once the app is running). `None`: no state file yet, so the
    /// default watchlist applies.
    fn from_workspace(
        handle: Option<AppHandle<State>>,
        panel: Panel,
        workspace: String,
        saved: Option<persist::Workspace>,
    ) -> State {
        let live = handle.is_some();
        let Some(saved) = saved else {
            let mut state = State::new(handle);
            state.workspace = workspace;
            state.panel = panel.clone();
            if live {
                state.layout = crate::config::load().layout.into();
            }
            if panel != Panel::Primary {
                // A secondary panel without saved state starts with one untitled list.
                state.untitled_lists += 1;
                state.lists.push(List::untitled(state.untitled_lists));
                state.active = 1;
            }
            return state;
        };
        let mut state = State::new(handle);
        state.workspace = workspace;
        state.panel = panel.clone();
        if panel == Panel::Primary {
            let watchlist_name = saved
                .watchlist_name
                .as_deref()
                .unwrap_or("Watchlist")
                .to_string();
            state.lists[0] = List::watchlist_named(&watchlist_name, saved.watchlist);
            if let Some(layout) = saved.layout.as_deref().and_then(PaneLayout::parse) {
                state.layout = layout;
            } else if live {
                state.layout = crate::config::load().layout.into();
            }
        } else {
            // Secondaries have no watchlist tab; they start with one untitled list
            // and their saved descriptor tabs are opened by the init closure.
            state.lists = Vec::new();
            state.untitled_lists += 1;
            state.lists.push(List::untitled(state.untitled_lists));
            state.active = 0;
            state.layout = crate::config::load().layout.into();
        }
        if panel == Panel::Primary {
            state.pending_charts = saved.charts.clone();
            state.pending_lists = saved
                .sheets
                .iter()
                .map(|sheet| PathBuf::from(&sheet.path))
                .collect();
            state.pending_news = saved.news.iter().map(|news| news.symbol.clone()).collect();
        }
        state
    }

    /// Whether this panel hosts the built-in watchlist (only the primary does; only
    /// it writes the watchlist symbols and the workspace's open-list set).
    fn is_primary(&self) -> bool {
        self.panel == Panel::Primary
    }
}

/// One pane of the pane area: a news pane or a chart pane, keyed by symbol.
/// Boxed: the chart state is much larger than the news one.
pub enum Pane {
    News(Box<news::NewsState>),
    Chart(Box<chart::ChartState>),
}

impl Pane {
    fn symbol(&self) -> &str {
        match self {
            Pane::News(pane) => &pane.symbol,
            Pane::Chart(pane) => &pane.symbol,
        }
    }

    fn key(&self) -> String {
        match self {
            Pane::News(_) => format!("news-{}", self.symbol()),
            Pane::Chart(_) => format!("chart-{}", self.symbol()),
        }
    }
}

impl State {
    /// The news pane for `symbol`, if open in this panel.
    fn news_pane_mut(&mut self, symbol: &str) -> Option<&mut news::NewsState> {
        self.panes.iter_mut().find_map(|pane| match pane {
            Pane::News(pane) if pane.symbol == symbol => Some(&mut **pane),
            _ => None,
        })
    }

    /// The chart pane for `symbol`, if open in this panel.
    fn chart_pane_mut(&mut self, symbol: &str) -> Option<&mut chart::ChartState> {
        self.panes.iter_mut().find_map(|pane| match pane {
            Pane::Chart(pane) if pane.symbol == symbol => Some(&mut **pane),
            _ => None,
        })
    }

    /// The key of the shown pane (`None` when there are none).
    fn active_pane_key(&self) -> Option<String> {
        match &self.active_pane {
            Some(key) if self.panes.iter().any(|p| p.key() == *key) => Some(key.clone()),
            _ => self.panes.last().map(|p| p.key()),
        }
    }
}

/// Opens (or activates) the news pane for `symbol` in this panel. The primary
/// panel persists its pane set in the workspace; secondaries are session-only.
pub fn open_news_pane(s: &mut State, symbol: String) {
    if !s.panes.iter().any(|p| p.symbol() == symbol) {
        let mut pane = news::NewsState::new(symbol.clone());
        pane.refresh(&WatchHost(s.handle.clone()));
        s.panes.push(Pane::News(Box::new(pane)));
        if s.is_primary()
            && s.handle.is_some()
            && let Err(error) = persist::upsert_news(&symbol, persist::WindowBox::default())
        {
            s.save_error = Some(error);
        }
    }
    s.active_pane = Some(format!("news-{symbol}"));
}

/// Closes the pane with key `key` (the shown one falls back to the last pane).
/// The primary panel persists the removal in the workspace.
fn close_pane(s: &mut State, key: &str) {
    let Some(pane) = s.panes.iter().find(|pane| pane.key() == key) else {
        return;
    };
    let (symbol, kind) = (pane.symbol().to_string(), pane.key());
    s.panes.retain(|pane| pane.key() != key);
    if s.active_pane.as_deref() == Some(key) {
        s.active_pane = s.panes.last().map(|pane| pane.key());
    }
    for slot in &mut s.column_active {
        if slot.as_deref() == Some(key) {
            *slot = s.panes.last().map(|pane| pane.key());
        }
    }
    if s.is_primary()
        && s.handle.is_some()
        && let Err(error) = match kind.as_str() {
            k if k.starts_with("news-") => persist::remove_news(&symbol),
            _ => persist::remove_chart(&symbol),
        }
    {
        s.save_error = Some(error);
    }
}

/// Switches the panel's pane layout; the open panes are kept and re-arranged.
/// The primary panel persists the layout in the workspace, a secondary in its
/// own entry.
fn set_layout(s: &mut State, layout: PaneLayout) {
    s.layout = layout;
    if s.handle.is_some() {
        let result = if s.is_primary() {
            persist::set_layout(layout.as_str())
        } else if let Panel::Secondary(id) = &s.panel {
            persist::set_quote_layout(id, layout.as_str())
        } else {
            Ok(())
        };
        s.save_error = result.err();
    }
}

/// The host seam that lands a news pane's fetch results into this window's state.
#[derive(Clone)]
struct WatchHost(Option<AppHandle<State>>);

impl news::NewsHost for WatchHost {
    fn land(&self, symbol: &str, apply: Box<dyn FnOnce(&mut news::NewsState) + Send>) {
        let Some(handle) = &self.0 else {
            return; // headless: landings are dropped (tests apply their own)
        };
        let symbol = symbol.to_string();
        handle.update(move |s: &mut State, tx: &mut Tx| {
            if let Some(pane) = s.news_pane_mut(&symbol) {
                apply(pane);
            }
            tx.instant();
        });
    }
}

/// The host seam that lands a chart pane's candle fetches into this window's state.
#[derive(Clone)]
struct WatchChartHost(Option<AppHandle<State>>);

impl chart::ChartHost for WatchChartHost {
    fn land(&self, symbol: &str, apply: Box<dyn FnOnce(&mut chart::ChartState) + Send>) {
        let Some(handle) = &self.0 else {
            return; // headless: landings are dropped (tests apply their own candles)
        };
        let symbol = symbol.to_string();
        handle.update(move |s: &mut State, tx: &mut Tx| {
            if let Some(pane) = s.chart_pane_mut(&symbol) {
                apply(pane);
            }
            tx.instant();
        });
    }
}

pub(crate) fn valid_symbol(symbol: &str) -> bool {
    !symbol.is_empty()
        && symbol.len() <= 16
        && symbol
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '^' | '-' | '.' | '=' | ':' | '_'))
}

/// Opens (or activates) the chart pane for a symbol. The primary panel persists
/// its pane set in the workspace; secondaries are session-only until the layout
/// step. Headless runs record the `last_opened` seam only.
pub fn open_chart(s: &mut State, symbol: String) {
    open_chart_pane(s, symbol, None);
}

/// The chart-pane opener with restored picker state (from the workspace).
fn open_chart_pane(s: &mut State, symbol: String, restored: Option<chart::Restored>) {
    s.last_opened = Some(symbol.clone());
    if s.chart_pane_mut(&symbol).is_none() {
        let mut pane = chart::ChartState::new(None);
        pane.symbol = symbol.clone();
        pane.host = Some(std::sync::Arc::new(WatchChartHost(s.handle.clone())));
        restore_view_pane(&mut pane, restored);
        pane.refresh();
        s.panes.push(Pane::Chart(Box::new(pane)));
        if s.is_primary()
            && s.handle.is_some()
            && let Err(error) = persist::upsert_chart(&symbol, None, 0, None, Default::default())
        {
            s.save_error = Some(error);
        }
    }
    activate_pane(s, format!("chart-{symbol}"));
}

/// Makes a pane the shown one, per the panel's layout: the tab strip's active in
/// Tabs, the emptier column's in Split (all panes show in Tiled).
fn activate_pane(s: &mut State, key: String) {
    match s.layout {
        PaneLayout::Tabs => s.active_pane = Some(key),
        PaneLayout::Tiled => {}
        PaneLayout::Split => {
            let counts: [usize; 2] = [
                s.panes
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| i % 2 == 0)
                    .count(),
                s.panes
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| i % 2 == 1)
                    .count(),
            ];
            let column = if counts[0] <= counts[1] { 0 } else { 1 };
            s.column_active[column] = Some(key);
        }
    }
}

/// Applies restored picker state to a fresh chart pane (same defaults as the
/// standalone window: 1D, no overlays).
fn restore_view_pane(pane: &mut chart::ChartState, restored: Option<chart::Restored>) {
    let config = crate::config::load();
    pane.y_axis = config.chart_y_axis;
    pane.chart_line = config.chart_line;
    if let Some(restored) = restored {
        chart::restore_view(pane, Some(restored));
    }
}

/// The *New chart…* dialog's action: validate the symbol and open its chart window
/// (the chart lives on its own; the quote lists are untouched).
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
        s.last_opened = Some(symbol.clone());
        open_chart_pane(s, symbol, None);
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
                    s.last_opened = Some(symbol.clone());
                    open_chart_pane(s, symbol, None);
                }
                Err(error) => s.new_chart_error = Some(error),
            }
            tx.instant();
        });
    });
}

/// Adds the symbol from the input field to the active list and schedules a refresh.
fn add_symbol(s: &mut State) {
    let text = s.input.text.trim().to_string();
    if text.is_empty() {
        return;
    }
    let symbol = text.to_ascii_uppercase();
    if valid_symbol(&symbol) {
        if s.active().contains(&symbol) {
            return;
        }
        s.input = TextEdit::new("");
        if s.handle.is_none() {
            // Headless tests: add immediately, no network verification.
            push_symbol(s, symbol);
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

/// Pushes a symbol to the active list, schedules its fetch and marks the state dirty.
fn push_symbol(s: &mut State, symbol: String) {
    s.active_mut().push_row(symbol);
    s.refresh_due = true;
    s.lists_dirty = true;
}

/// Checks a symbol against the data provider before it becomes a row: on success the
/// row is added to the list that was active when the add started, on failure the error
/// surfaces in the status line and nothing is added. Headless runs (handle `None`)
/// skip the network.
fn verify_symbol(s: &mut State, symbol: String) {
    let Some(handle) = s.handle.clone() else {
        return;
    };
    if s.verifying.iter().any(|v| v == &symbol) {
        return; // already being checked
    }
    s.verifying.push(symbol.clone());
    s.add_error = None;
    let key = s.active_key();
    std::thread::spawn(move || {
        match provider::provider().fetch_quote(&symbol) {
            Ok(_) => handle.update(move |s: &mut State, tx: &mut Tx| {
                land_add(s, &key, &symbol, Ok(()));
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

/// Landing of a successful symbol check: adds the row to the target list.
fn land_add(s: &mut State, key: &str, symbol: &str, result: Result<(), String>) {
    s.verifying.retain(|v| v != symbol);
    let Some(list) = s.list_mut_by_key(key) else {
        return; // the target list was closed while the check ran
    };
    match result {
        Ok(()) => {
            if !list.contains(symbol) {
                list.push_row(symbol.to_string());
                s.refresh_due = true;
                s.lists_dirty = true;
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

/// Adds a symbol picked from the suggestions to the active list.
fn pick_suggestion(s: &mut State, symbol: String) {
    s.suggestions = None;
    if s.active().contains(&symbol) {
        return;
    }
    push_symbol(s, symbol);
}

/// Removes a symbol from the active list.
fn remove_symbol(s: &mut State, symbol: &str) {
    if s.active_mut().remove_symbol(symbol) {
        s.refresh_due = true;
        s.lists_dirty = true;
    }
}

/// Appends a fresh untitled list and makes it the active tab (session-only until it
/// is saved to a descriptor).
fn new_list(s: &mut State) {
    s.untitled_lists += 1;
    s.lists.push(List::untitled(s.untitled_lists));
    s.active = s.lists.len() - 1;
}

/// Opens a descriptor as a new tab (activating its tab when already open). A file
/// that cannot be read still opens, as an empty list showing the error.
fn open_descriptor(s: &mut State, path: PathBuf) {
    let key = path.to_string_lossy().into_owned();
    if let Some(index) = s.list_index(&key) {
        s.active = index;
        return;
    }
    let list = match descriptor::load(&path) {
        Ok(descriptor) => List::from_descriptor(path, descriptor, None),
        Err(error) => List::from_descriptor(path, descriptor::Descriptor::default(), Some(error)),
    };
    s.lists.push(list);
    s.active = s.lists.len() - 1;
    s.lists_dirty = true;
}

/// Closes a list's tab. The watchlist is permanent; an untitled list is simply
/// dropped (it lives only for the session). Adjusts the active tab when needed.
/// Starts renaming the list whose tab is `key`: the tab's title becomes an editor
/// prefilled with the current name (committed on Enter, cancelled by selecting
/// another tab).
fn start_rename(s: &mut State, key: &str) {
    if s.renaming.is_some() {
        return;
    }
    let Some(list) = s.list_index(key).map(|i| &s.lists[i]) else {
        return;
    };
    s.renaming = Some((key.to_string(), TextEdit::new(list.name.clone())));
}

/// Commits a tab rename: renames the list and persists it (descriptor-backed lists
/// save their file immediately, the built-in watchlist saves its name to the state
/// file, untitled lists are session-only).
fn commit_rename(s: &mut State) {
    let Some((key, edit)) = s.renaming.take() else {
        return;
    };
    let text = edit.text.clone();
    rename_list(s, &key, text);
}

/// The pure body of a rename (shared by the inline editor and tests).
fn rename_list(s: &mut State, key: &str, name: String) {
    let name = name.trim().to_string();
    if name.is_empty() {
        return; // an empty name cancels
    }
    let Some(index) = s.list_index(key) else {
        return;
    };
    s.lists[index].name = name.clone();
    let path = s.lists[index].path.clone();
    match path {
        Some(path) => save_list_to(s, index, &path),
        None if key == WATCHLIST_KEY => {
            if s.handle.is_some()
                && let Err(error) = persist::set_watchlist_name(&name)
            {
                s.save_error = Some(error);
            }
        }
        None => {} // untitled: session-only, nothing to persist
    }
}

fn close_list(s: &mut State, key: &str) {
    let Some(index) = s.list_index(key) else {
        return;
    };
    if s.lists[index].key == WATCHLIST_KEY {
        return;
    }
    s.lists.remove(index);
    if s.active >= s.lists.len() {
        s.active = s.lists.len().saturating_sub(1);
    }
    s.lists_dirty = true;
}

/// A workspace switch in progress: which workspace we leave, its panel snapshot, the
/// workspace we enter, and how many chart windows are still closing. Finalized by
/// `poll` once every old chart/news window has closed (their close hooks must not
/// touch the new workspace's state-file entries).
struct WorkspaceSwitch {
    old_name: String,
    snapshot: persist::Workspace,
    to: String,
    closing: usize,
}

/// Switches to workspace `name`: snapshots the current panels into the old slot and
/// closes every chart/news window (the panels reload through `poll`).
fn start_workspace_switch(s: &mut State, name: String) {
    let snapshot = persist::load_active()
        .map(|(_, workspace)| workspace)
        .unwrap_or_default();
    let target = persist::workspace(&name).unwrap_or_default();
    begin_workspace_switch(s, name, snapshot, target);
}

/// The pure body of [`start_workspace_switch`] (explicit snapshot and target, so
/// headless tests never touch the state file).
fn begin_workspace_switch(
    s: &mut State,
    name: String,
    snapshot: persist::Workspace,
    target: persist::Workspace,
) {
    if s.switching.is_some() || name == s.workspace {
        return;
    }
    let closing = close_secondaries();
    s.switching = Some(WorkspaceSwitch {
        old_name: s.workspace.clone(),
        snapshot,
        to: name,
        closing,
    });
    if s.is_primary() {
        s.lists[0] = List::watchlist(target.watchlist);
        s.active = 0;
        // The target workspace's news panes replace these ones.
        s.panes.clear();
        s.active_pane = None;
        s.pending_lists = target
            .sheets
            .iter()
            .map(|sheet| PathBuf::from(&sheet.path))
            .collect();
        s.pending_charts = target.charts;
        s.pending_news = target.news.iter().map(|news| news.symbol.clone()).collect();
        s.pending_panels = target.quotes;
    }
    // Add flows and dialogs target the lists being left behind: drop them.
    s.input = TextEdit::new("");
    s.verifying.clear();
    s.suggestions = None;
    s.pending_removal = None;
    s.refresh_due = true;
}

/// Completes a switch once every old chart/news window has closed: writes the old
/// workspace's snapshot back (the closing windows' hooks have been deleting from it)
/// and makes the target workspace active.
fn finish_workspace_switch(s: &mut State) {
    let Some(switch) = s.switching.take() else {
        return;
    };
    if s.handle.is_some() {
        let result = persist::upsert_workspace(&switch.old_name, switch.snapshot)
            .and_then(|()| persist::set_active_workspace(&switch.to));
        s.save_error = result.err();
        s.workspaces = persist::workspace_names();
    }
    s.workspace = switch.to;
}

/// The *Save workspace as…* dialog's action: copies the current panels to `name`.
fn save_workspace_named(s: &mut State) {
    let name = s.workspace_save_input.text.trim().to_string();
    if name.is_empty() {
        s.workspace_save_error = Some("Enter a workspace name".into());
        return;
    }
    if name == s.workspace {
        s.workspace_save_error = Some(format!("'{name}' is the current workspace"));
        return;
    }
    if s.handle.is_none() {
        // Headless tests: accept without touching the state file.
        s.workspace_save_open = false;
        s.workspace_save_input = TextEdit::new("");
        s.workspace_save_error = None;
        if !s.workspaces.contains(&name) {
            s.workspaces.push(name);
            s.workspaces.sort();
        }
        return;
    }
    let snapshot = persist::load_active()
        .map(|(_, workspace)| workspace)
        .unwrap_or_default();
    match persist::upsert_workspace(&name, snapshot) {
        Ok(()) => {
            s.workspace_save_open = false;
            s.workspace_save_input = TextEdit::new("");
            s.workspace_save_error = None;
            s.workspaces = persist::workspace_names();
        }
        Err(error) => s.workspace_save_error = Some(error),
    }
}

/// Saves the active list to its descriptor (an unsaved list asks where).
fn save_active(s: &mut State, tx: &mut Tx) {
    match s.active().path.clone() {
        Some(path) => save_list_to(s, s.active, &path),
        None => save_active_as(s, tx),
    }
}

/// Opens a Save dialog and writes the active list where the user points; the list
/// becomes descriptor-backed and persistent from then on.
fn save_active_as(s: &mut State, tx: &mut Tx) {
    let name = s.active().name.clone();
    let options = FileDialogOptions {
        title: "Save list".into(),
        directory: Some(descriptor::ensure_default_dir()),
        file_name: Some(format!(
            "{}.yaml",
            slug(&name).unwrap_or_else(|| "list".to_string())
        )),
        ..FileDialogOptions::default()
    };
    tx.save_file(
        options,
        |s: &mut State, result: rune::FileDialogResult, _| {
            if let Ok(Some(path)) = result {
                let index = s.active;
                let list = &mut s.lists[index];
                list.path = Some(path.clone());
                list.key = path.to_string_lossy().into_owned();
                save_list_to(s, index, &path);
                s.lists_dirty = true;
            }
        },
    );
}

/// Writes a list to its descriptor path; errors surface in the status line.
fn save_list_to(s: &mut State, index: usize, path: &std::path::Path) {
    if let Err(error) = s.lists[index].save_to(path) {
        s.save_error = Some(error);
    } else {
        s.save_error = None;
    }
}

/// Starts a refresh cycle: one background fetch per symbol of every list, results
/// landing through `handle.update`.
fn start_refresh(s: &mut State) {
    s.last_refresh = Some(Instant::now());
    s.refresh_due = false;

    let Some(handle) = s.handle.clone() else {
        return;
    };

    let generation_by_key: Vec<(String, u64)> = s
        .lists
        .iter()
        .map(|l| {
            let generation = l.generation.wrapping_add(1);
            (l.key.clone(), generation)
        })
        .collect();
    for (i, list) in s.lists.iter_mut().enumerate() {
        let (_, generation) = generation_by_key[i].clone();
        list.generation = generation;
        list.pending = list.rows.len();
    }

    let jobs: Vec<(String, u64, String)> = s
        .lists
        .iter()
        .flat_map(|l| {
            let key = l.key.clone();
            let generation = l.generation;
            l.rows
                .iter()
                .map(move |r| (key.clone(), generation, r.symbol.clone()))
        })
        .collect();
    for (key, generation, symbol) in jobs {
        let handle = handle.clone();
        std::thread::spawn(move || {
            let result = provider::provider().fetch_quote(&symbol);
            handle.update(move |s: &mut State, tx: &mut Tx| {
                if let Some(list) = s
                    .list_mut_by_key(&key)
                    .filter(|list| list.generation == generation)
                {
                    list.land(&symbol, result);
                    list.pending = list.pending.saturating_sub(1);
                }
                if s.pending_total() == 0 {
                    s.last_refresh = Some(Instant::now());
                    s.last_update_text = Some(now_hhmm());
                    tx.wake_after(REFRESH_INTERVAL);
                }
            });
        });
    }
}

/// Keeps a keyboard cursor on the active list: selects the first row when the
/// table has none, and re-seeds when the cursored symbol is gone (removed). This
/// is what makes `g` and Delete work without a prior click.
fn seed_cursor(s: &mut State) {
    let list = s.active_mut();
    if list.rows.is_empty() {
        return;
    }
    let stale = match list.table.cursor() {
        None => true,
        Some(cursor) => !list.contains(cursor),
    };
    if stale {
        let first = list.rows[0].symbol.clone();
        list.table.select(first);
    }
}

/// Runs at the start of every frame and on `wake_after` deadlines.
fn poll(s: &mut State, _clock: f64, tx: &mut Tx) -> bool {
    let mut changed = false;

    // A workspace switch finalizes once every old chart/news window has closed; the
    // new panels only open afterwards (they must write to the new active workspace).
    if let Some(switch) = &mut s.switching {
        // `closing` counts the windows we sent away; the registries drain as their
        // close hooks run, so the counts meet at zero when everything has closed.
        switch.closing = switch.closing.saturating_sub(secondary_count());
        if switch.closing == 0 {
            finish_workspace_switch(s);
            changed = true;
        }
    }
    // Secondary Market Watch panels restored from the workspace open once.
    if !s.pending_panels.is_empty() {
        let pending = std::mem::take(&mut s.pending_panels);
        for panel in pending {
            restore_panel(panel, s.handle.is_some());
        }
        changed = true;
    }
    // Chart panes restored from the workspace open once, after launch.
    if !s.pending_charts.is_empty() {
        let pending = std::mem::take(&mut s.pending_charts);
        for chart in pending {
            open_chart_pane(
                s,
                chart.symbol,
                Some(chart::Restored {
                    range_index: chart.range_index.unwrap_or(0),
                    custom: chart.custom,
                    analysis: chart.analysis,
                }),
            );
        }
        changed = true;
    }
    // Lists restored from the state file open as tabs once, after launch.
    if !s.pending_lists.is_empty() {
        let pending = std::mem::take(&mut s.pending_lists);
        for path in pending {
            open_descriptor(s, path);
        }
        changed = true;
    }
    // News panes restored from the workspace open once, after launch.
    if !s.pending_news.is_empty() {
        let pending = std::mem::take(&mut s.pending_news);
        for symbol in pending {
            if !s.panes.iter().any(|p| p.symbol() == symbol) {
                let mut pane = news::NewsState::new(symbol.clone());
                pane.refresh(&WatchHost(s.handle.clone()));
                s.panes.push(Pane::News(Box::new(pane)));
            }
        }
        changed = true;
    }
    // News panes asked for from outside the panel (chart windows' *News* button):
    // only the primary drains the queue, so one request opens one pane.
    if s.is_primary() {
        for symbol in news::take_requests() {
            open_news_pane(s, symbol);
        }
    }
    // Refresh the news panes whose headline list is due.
    for pane in &mut s.panes {
        if let Pane::News(pane) = pane
            && pane.refresh_due()
        {
            pane.refresh(&WatchHost(s.handle.clone()));
            changed = true;
        }
    }
    // Lists changed (membership or open set): save per panel.
    if s.lists_dirty {
        s.lists_dirty = false;
        if s.handle.is_some() {
            let paths: Vec<String> = s
                .lists
                .iter()
                .filter_map(|l| l.path.as_ref().map(|p| p.to_string_lossy().into_owned()))
                .collect();
            let result = if s.is_primary() {
                let symbols = s.lists[0].symbols();
                let paths: Vec<String> = paths[1..].to_vec();
                persist::set_watchlist(&symbols).and_then(|()| persist::set_open_lists(&paths))
            } else {
                let Panel::Secondary(id) = &s.panel else {
                    return changed;
                };
                persist::set_quote_lists(id, paths)
            };
            s.save_error = result.err();
        }
        changed = true;
    }
    // Keyboard-first: focus the table once (a click would otherwise be needed
    // before the arrows reach it), and keep a cursor on the active list so `g`
    // and Delete always have a row to act on.
    if s.table_focus_pending {
        s.table_focus_pending = false;
        tx.focus("table", false);
    }
    seed_cursor(s);
    // The window moved or resized: save its placement after a quiet period.
    if let Some(changed_at) = s.window_at {
        let elapsed = changed_at.elapsed();
        if elapsed < PLACEMENT_DEBOUNCE {
            tx.wake_after(PLACEMENT_DEBOUNCE - elapsed);
        } else {
            s.window_at = None;
            if let (true, Some(window)) = (s.handle.is_some(), s.window_box) {
                s.save_error = if s.is_primary() {
                    persist::set_watchlist_window(window).err()
                } else if let Panel::Secondary(id) = &s.panel {
                    let paths: Vec<String> = s
                        .lists
                        .iter()
                        .filter_map(|l| l.path.as_ref().map(|p| p.to_string_lossy().into_owned()))
                        .collect();
                    persist::upsert_quote_panel(id, window, paths).err()
                } else {
                    None
                };
                changed = true;
            }
        }
    }

    if s.pending_total() > 0 {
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

/// Saves the window's placement, debounced through `poll`.
fn app_placement(s: &mut State, placement: WindowPlacement, tx: &mut Tx) -> bool {
    s.window_box = Some(persist::WindowBox::from_placement(&placement));
    if s.window_at.is_none() {
        s.window_at = Some(Instant::now());
        tx.wake_after(PLACEMENT_DEBOUNCE);
    }
    false
}

/// The window closed: a secondary panel drops its workspace entry (a switch or the
/// app quitting keeps it, so the panel reopens); the primary closing quits the app.
fn panel_closed(s: &mut State, _tx: &mut Tx) {
    with_panels(|panels| {
        if let Panel::Secondary(id) = &s.panel {
            panels.remove(id);
        }
    });
    if s.quitting || rune::quitting() || s.switching.is_some() {
        return;
    }
    if let Panel::Secondary(id) = &s.panel {
        s.save_error = persist::remove_quote_panel(id).err();
    }
}

/// Saves the window's size and scale when they change (the Wayland path: no positions
/// are observable there, so `on_placement` never fires). The save is gated on the
/// handle in `poll`, like the placement's.
fn app_geometry(s: &mut State, geometry: WindowGeometry, tx: &mut Tx) -> bool {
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
/// Incremental saves keep it current meanwhile; this one is authoritative. The
/// primary panel owns the watchlist and open-list set; a secondary saves its own
/// entry and keeps it (so it reopens) by flagging `quitting` before this runs.
fn app_quit(s: &mut State, _tx: &mut Tx) {
    if s.handle.is_none() {
        return; // headless runs and tests never touch the state file
    }
    if !s.is_primary() {
        let Panel::Secondary(id) = &s.panel else {
            return;
        };
        let paths: Vec<String> = s
            .lists
            .iter()
            .filter_map(|l| l.path.as_ref().map(|p| p.to_string_lossy().into_owned()))
            .collect();
        s.save_error =
            persist::upsert_quote_panel(id, s.window_box.unwrap_or_default(), paths).err();
        return;
    }
    let symbols = s.lists[0].symbols();
    let paths: Vec<String> = s
        .lists
        .iter()
        .skip(1)
        .filter_map(|l| l.path.as_ref().map(|p| p.to_string_lossy().into_owned()))
        .collect();
    let watchlist_name = s.lists[0].name.clone();
    let result = persist::set_watchlist(&symbols)
        .and_then(|()| persist::set_open_lists(&paths))
        .and_then(|()| persist::set_watchlist_name(&watchlist_name))
        .and_then(|()| persist::set_layout(s.layout.as_str()))
        .and_then(|()| match s.window_box {
            Some(window) => persist::set_watchlist_window(window),
            None => Ok(()),
        });
    s.save_error = result.err();
}

/// One ghost icon button for the toolbar (keyed for tests and a11y lookups).
fn icon_button(k: &Kit, key: &str, icon: &'static rune::Icon, help: &str) -> El {
    IconButton::new(icon)
        .variant(IconButtonVariant::Ghost)
        .help(help)
        .build(k)
        .key(key.to_string())
}

/// Sorts the active list's rows by a table column id (`on_sort` handler).
pub fn sort_active_rows(s: &mut State, col: &str, dir: SortDir) {
    sort_row_list(&mut s.lists[s.active].rows, col, dir);
}

/// The toolbar: the window's icon bar, playing the role of the old menu bar. Its
/// trailing icon opens the app menu (a pull-down anchored to it, mounted in `layer`).
fn toolbar(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let leading = row()
        .gap(4.0)
        .child(
            icon_button(k, "tb-new-panel", &glyphs::PLUS, "New Market Watch panel")
                .on_press(|s: &mut State| open_secondary_panel(s.handle.is_some())),
        )
        .child(
            icon_button(
                k,
                "tb-open-descriptor",
                &glyphs::FOLDER_OPEN,
                "Open descriptor…",
            )
            .on_press_tx(|_s: &mut State, tx: &mut Tx| {
                let options = FileDialogOptions {
                    title: "Open descriptor".into(),
                    directory: Some(descriptor::ensure_default_dir()),
                    ..FileDialogOptions::default()
                }
                .filter("YAML descriptor", &["yaml", "yml"]);
                tx.open_file(options, |s: &mut State, result, _| match result {
                    Ok(Some(path)) => open_descriptor(s, path),
                    Ok(None) => {}
                    Err(error) => s.save_error = Some(error.to_string()),
                });
            }),
        )
        .child(
            icon_button(k, "tb-new-chart", &crate::chart::CHART_ICON, "New chart…").on_press(
                |s: &mut State| {
                    s.new_chart_open = true;
                    s.new_chart_error = None;
                },
            ),
        )
        .child(
            icon_button(k, "tb-save-list", &SAVE_ICON, "Save list (Ctrl+S)")
                .on_press_tx(save_active),
        )
        .child(
            icon_button(k, "tb-refresh", &REFRESH_ICON, "Refresh now (Ctrl+R)")
                .on_press(|s: &mut State| s.refresh_due = true),
        );

    Toolbar::new()
        .leading(leading)
        .trailing(app_menu(s, k, layer))
        .build(k)
}

/// The app menu: a pull-down with the actions that have no toolbar icon.
fn app_menu(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let open = s.open_menu;
    let trigger = IconButton::new(&MENU_ICON)
        .variant(IconButtonVariant::Ghost)
        .help("Menu")
        .expanded(open)
        .on_press(|s: &mut State| s.open_menu = !s.open_menu)
        .build(k)
        .key("menu-app-trigger");
    let mut menu = Menu::new("menu-app")
        .trigger(trigger)
        .placement(Placement::BottomEnd)
        .open(open)
        .on_close(|s: &mut State| s.open_menu = false)
        .item(
            MenuItem::new("Refresh now")
                .shortcut("Ctrl+R")
                .on_select(|s: &mut State| {
                    s.open_menu = false;
                    s.refresh_due = true;
                }),
        )
        .item(MenuItem::new("New list").on_select(|s: &mut State| {
            s.open_menu = false;
            new_list(s);
        }))
        .item(
            MenuItem::new("New Market Watch panel").on_select(|s: &mut State| {
                let live = s.handle.is_some();
                open_secondary_panel(live);
            }),
        )
        .item(MenuItem::new("Rename list").on_select(|s: &mut State| {
            s.open_menu = false;
            let key = s.active_key();
            start_rename(s, &key);
        }))
        .separator()
        .group_label("Pane layout")
        .item(
            MenuItem::new("Tabs")
                .checked(s.layout == PaneLayout::Tabs)
                .on_select(move |s: &mut State| {
                    s.open_menu = false;
                    set_layout(s, PaneLayout::Tabs);
                }),
        )
        .item(
            MenuItem::new("Tiled")
                .checked(s.layout == PaneLayout::Tiled)
                .on_select(move |s: &mut State| {
                    s.open_menu = false;
                    set_layout(s, PaneLayout::Tiled);
                }),
        )
        .item(
            MenuItem::new("Split")
                .checked(s.layout == PaneLayout::Split)
                .on_select(move |s: &mut State| {
                    s.open_menu = false;
                    set_layout(s, PaneLayout::Split);
                }),
        )
        .item(MenuItem::new("Save list").shortcut("Ctrl+S").on_select_tx(
            |s: &mut State, tx: &mut Tx| {
                s.open_menu = false;
                save_active(s, tx);
            },
        ))
        .item(
            MenuItem::new("Save list as…")
                .shortcut("Ctrl+Shift+S")
                .on_select_tx(|s: &mut State, tx: &mut Tx| {
                    s.open_menu = false;
                    save_active_as(s, tx);
                }),
        )
        .item(
            MenuItem::new("Close list")
                .shortcut("Ctrl+W")
                .on_select(|s: &mut State| {
                    s.open_menu = false;
                    let key = s.active_key();
                    close_list(s, &key);
                }),
        );
    // Workspaces: one item per other saved workspace, then save-as.
    for name in s.workspaces.clone() {
        if name != s.workspace {
            let open_name = name.clone();
            menu = menu.item(MenuItem::new(format!("Open workspace: {name}")).on_select(
                move |s: &mut State| {
                    s.open_menu = false;
                    start_workspace_switch(s, open_name.clone());
                },
            ));
            menu = menu.item(
                MenuItem::new(format!("Delete workspace: {name}")).on_select(
                    move |s: &mut State| {
                        s.open_menu = false;
                        if let Err(error) = persist::delete_workspace(&name) {
                            s.save_error = Some(error);
                        }
                        s.workspaces = persist::workspace_names();
                    },
                ),
            );
        }
    }
    menu = menu.item(
        MenuItem::new("Save workspace as…").on_select(|s: &mut State| {
            s.open_menu = false;
            s.workspace_save_open = true;
            s.workspace_save_input = TextEdit::new("");
            s.workspace_save_error = None;
        }),
    );
    menu = menu.separator().item(
        MenuItem::new("Quit RustyTrade")
            .shortcut("Ctrl+Q")
            .on_select_tx(|s: &mut State, tx: &mut Tx| {
                s.open_menu = false;
                tx.quit();
            }),
    );
    menu.build(k, layer)
}

/// Builds one Market Watch panel app. The primary panel is the app's main window
/// (its placement and the workspace's watchlist/lists persist); a secondary panel
/// closes like a document window (dropping its workspace entry) and starts from its
/// saved lists.
pub fn app_for(panel: Panel, live: bool) -> App<State> {
    // AppSpec::new takes a `&'static str`: one small leak per panel window (bounded
    // by the panels a session opens).
    let title: &'static str = Box::leak(
        match &panel {
            Panel::Primary => "RustyTrade".to_string(),
            Panel::Secondary(id) => format!("RustyTrade — Market Watch ({id})"),
        }
        .into_boxed_str(),
    );
    let spec = AppSpec {
        poll: Some(poll),
        on_key: Some(app_key),
        ..AppSpec::new(title, (1080.0, 640.0), || unreachable!(), view)
    };
    // Keyboard input must not wait for the next frame: Rune draws none while the
    // app is at rest (poll only wakes on the 30 s refresh), so the default batched
    // dispatch would leave keys dead for up to a refresh cycle after launch.
    let mut app =
        theme::decorate(App::new(spec)).keyboard_dispatch(rune::KeyboardDispatch::Immediate);
    if live {
        app = app
            .on_placement(app_placement)
            .on_window_geometry(app_geometry)
            .on_quit(|s: &mut State, _| s.quitting = true);
        match &panel {
            Panel::Primary => app = app.on_quit(app_quit),
            Panel::Secondary(_) => app = app.on_close(panel_closed),
        }
    }
    let handle = app.handle();
    let init_handle = handle.clone();
    let init_panel = panel.clone();
    let init_live = live;
    app.init(move || {
        let (workspace_name, saved) = if init_live {
            persist::load_active()
                .map(|(name, workspace)| (name, Some(workspace)))
                .unwrap_or_else(|| {
                    (
                        persist::DEFAULT_WORKSPACE.to_string(),
                        Some(persist::Workspace::default()),
                    )
                })
        } else {
            (persist::DEFAULT_WORKSPACE.to_string(), None)
        };
        let mut state = State::from_workspace(
            Some(init_handle),
            init_panel.clone(),
            workspace_name,
            saved.filter(|_| init_panel == Panel::Primary),
        );
        // A secondary panel reopens the descriptor tabs saved with its entry and
        // its pane layout (the config file sets the default when absent).
        if let (Panel::Secondary(id), true) = (&init_panel, init_live) {
            let entry = persist::quote_panel(id);
            if let Some(layout) = entry
                .as_ref()
                .and_then(|entry| entry.layout.as_deref())
                .and_then(PaneLayout::parse)
            {
                state.layout = layout;
            } else {
                state.layout = crate::config::load().layout.into();
            }
            if let Some(entry) = entry {
                for path in entry.lists {
                    open_descriptor(&mut state, PathBuf::from(path));
                }
            }
        }
        state
    })
}

/// Opens a secondary panel restored from the workspace (geometry and saved lists).
fn restore_panel(quote: persist::SavedQuote, live: bool) {
    let key = Panel::Secondary(quote.id.clone()).key();
    let mut spec =
        rune::WindowSpec::from_app(&key, app_for(Panel::Secondary(quote.id.clone()), live));
    if !quote.window.is_unset() {
        if quote.window.position.is_some() {
            spec = spec.window_placement(quote.window.as_placement());
        } else {
            spec.options.physical_size = Some((quote.window.size[0], quote.window.size[1]));
            if quote.window.maximized {
                spec = spec.maximized(true);
            }
        }
    }
    let handle = rune::open_window(spec);
    with_panels(|panels| panels.insert(quote.id, handle));
}

/// App-level shortcuts: Ctrl+Q quits, Ctrl+R refreshes, Ctrl+S saves the active list,
/// Ctrl+W closes it (`is_command` matches Cmd on macOS and Ctrl elsewhere).
fn app_key(s: &mut State, event: &KeyEvent, tx: &mut Tx) -> bool {
    if event.is_command('q') {
        tx.quit();
        return true;
    }
    if event.is_command('r') {
        s.refresh_due = true;
        return true;
    }
    if event.is_command('s') {
        if event.mods.shift {
            save_active_as(s, tx);
        } else {
            save_active(s, tx);
        }
        return true;
    }
    if event.is_command('w') {
        let key = s.active_key();
        close_list(s, &key);
        return true;
    }
    if event.key == Key::Delete {
        request_removal(s);
        return true;
    }
    // `n` opens the cursored (or first selected) row's news window.
    if event.key == Key::Text("n".into()) {
        request_news(s);
        return true;
    }
    // `g` plots the cursored (or first selected) row's chart.
    if event.key == Key::Text("g".into()) {
        request_chart(s);
        return true;
    }
    false
}

/// `g` on the table: opens the chart of the keyboard cursor's row (the first
/// selected row otherwise). No-op while a dialog or the tab rename editor holds
/// the focus.
/// `g` on the table: opens the chart of the keyboard cursor's row (the first
/// selected row otherwise) without taking the focus — the keyboard flow stays in
/// the panel.
fn request_chart(s: &mut State) {
    if s.pending_removal.is_some()
        || s.new_chart_open
        || s.workspace_save_open
        || s.renaming.is_some()
    {
        return;
    }
    let list = s.active();
    let symbol = list
        .table
        .cursor()
        .or_else(|| list.table.selected().next())
        .map(str::to_string);
    let Some(symbol) = symbol else {
        return;
    };
    if list.contains(&symbol) {
        open_chart_pane(s, symbol, None);
    }
}

/// `n` on the table: opens the news window of the keyboard cursor's row (the
/// first selected row otherwise) without taking the focus — the keyboard flow
/// stays in the panel. Same guards as `g`; headless runs only record the seam.
fn request_news(s: &mut State) {
    if s.pending_removal.is_some()
        || s.new_chart_open
        || s.workspace_save_open
        || s.renaming.is_some()
    {
        return;
    }
    let list = s.active();
    let symbol = list
        .table
        .cursor()
        .or_else(|| list.table.selected().next())
        .map(str::to_string);
    let Some(symbol) = symbol else {
        return;
    };
    if !list.contains(&symbol) {
        return;
    }
    s.last_news = Some(symbol.clone());
    open_news_pane(s, symbol);
}

/// Delete on the table: asks to remove the selected rows (or the keyboard
/// cursor's row when nothing is selected) from the active list, after a
/// confirmation. No-op while a dialog or the tab rename editor holds the focus.
fn request_removal(s: &mut State) {
    if s.pending_removal.is_some()
        || s.new_chart_open
        || s.workspace_save_open
        || s.renaming.is_some()
    {
        return;
    }
    let list = s.active();
    let mut symbols: Vec<String> = s.active().table.selected().map(str::to_string).collect();
    if symbols.is_empty() {
        symbols = list
            .table
            .cursor()
            .map(str::to_string)
            .into_iter()
            .collect();
    }
    // Keep the ones actually in the list, in row order.
    symbols.retain(|symbol| list.contains(symbol));
    if symbols.is_empty() {
        return;
    }
    s.pending_removal = Some(symbols);
}

/// The confirmation dialog's action: removes the pending symbols.
fn confirm_removal(s: &mut State) {
    let Some(symbols) = s.pending_removal.take() else {
        return;
    };
    for symbol in &symbols {
        remove_symbol(s, symbol);
    }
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
    let list = s.active();
    if let Some(error) = &list.load_error {
        return format!("Open failed: {error}");
    }
    if let Some((first, rest)) = s.verifying.split_first() {
        return match rest.first() {
            Some(_) => format!("Checking {} and {} more…", first, rest.len()),
            None => format!("Checking {first}…"),
        };
    }
    if list.pending > 0 {
        return format!(
            "Fetching {} of {}…",
            list.rows.len() - list.pending,
            list.rows.len()
        );
    }
    let unsaved = if list.dirty { " · unsaved" } else { "" };
    match &s.last_update_text {
        Some(at) => format!("{} symbols · updated {} UTC{unsaved}", list.rows.len(), at),
        None => format!("{} symbols{unsaved}", list.rows.len()),
    }
}

/// The tab strip: one tab per quote list, the watchlist first and permanent.
fn list_tabs(s: &State, k: &Kit) -> El {
    let tabs: Vec<TabItem<State>> = s
        .lists
        .iter()
        .map(|list| {
            let dirty = if list.dirty { " •" } else { "" };
            let mut tab = TabItem::new(list.key.clone(), format!("{}{dirty}", list.name))
                .icon(&crate::icons::LIST_ICON)
                .closable(list.key != WATCHLIST_KEY);
            // A rename in progress swaps the title for an inline editor.
            if let Some((key, edit)) = &s.renaming
                && *key == list.key
            {
                tab = tab.editor(
                    text_input(edit, k.ty.body)
                        .key("tab-rename")
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .on_edit(|s: &mut State| &mut s.renaming.as_mut().expect("renaming").1)
                        .on_submit(|s: &mut State, _| commit_rename(s)),
                );
            }
            tab
        })
        .collect();
    let active_key = s.lists[s.active].key.clone();
    TabStrip::new("list-tabs", TabOrientation::Horizontal)
        .tabs(tabs)
        .active(Some(&active_key))
        .on_select(|s: &mut State, id, _| {
            s.renaming = None; // clicking another tab cancels a pending rename
            if let Some(index) = s.list_index(id) {
                s.active = index;
            }
        })
        .on_double_click(|s: &mut State, id, _| start_rename(s, id))
        .on_close(|s: &mut State, id, _| close_list(s, id))
        .build(k)
        // The strip grows to fill its column otherwise: hold it to one row of tabs.
        .grow(0.0)
        .h(36.0)
}

/// The pane area, arranged by the panel's layout: a tab strip over the shown
/// pane (Tabs), an even split tree of every pane (Tiled), or two columns of tab
/// strips (Split).
fn pane_area(s: &State, k: &Kit, dark: bool, layer: &mut Vec<El>) -> El {
    if s.panes.is_empty() {
        return col().key("pane-area").w_full().h_full();
    }
    match s.layout {
        PaneLayout::Tabs => {
            let Some(active) = s.active_pane_key() else {
                return col().key("pane-area").w_full().h_full();
            };
            let strip = pane_tab_strip(
                s,
                k,
                "pane-tabs",
                s.panes.iter().map(|p| p.key()).collect(),
                |s, id| s.active_pane = Some(id.to_string()),
            );
            let content = shown_pane(s, &active, k, dark, layer);
            col()
                .key("pane-area")
                .w_full()
                .h_full()
                .min_w(0.0)
                .gap(8.0)
                .child(strip)
                .child(content.grow(1.0).min_h(0.0))
        }
        PaneLayout::Tiled => {
            let panes: Vec<El> = s
                .panes
                .iter()
                .map(|pane| pane_content(s, pane, k, dark, layer))
                .collect();
            col()
                .key("pane-area")
                .w_full()
                .h_full()
                .min_w(0.0)
                .child(tile_panes(panes, 0, k))
        }
        PaneLayout::Split => {
            // Panes are dealt round-robin into two columns; each column keeps its
            // own shown pane.
            let columns: [Vec<&Pane>; 2] = [
                s.panes
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| i % 2 == 0)
                    .map(|(_, p)| p)
                    .collect(),
                s.panes
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| i % 2 == 1)
                    .map(|(_, p)| p)
                    .collect(),
            ];
            let mut area = col().key("pane-area").w_full().h_full().min_w(0.0);
            let left = pane_column(s, k, dark, layer, 0, &columns[0]);
            let right = pane_column(s, k, dark, layer, 1, &columns[1]);
            if columns[1].is_empty() {
                area = area.child(left);
            } else if columns[0].is_empty() {
                area = area.child(right);
            } else {
                area = area.child(
                    rune_kit::shell::SplitPane::horizontal(0.5, left, right)
                        .key("pane-columns")
                        .build(k),
                );
            }
            area
        }
    }
}

/// One split-layout column: a tab strip over its panes and its shown pane.
fn pane_column(
    s: &State,
    k: &Kit,
    dark: bool,
    layer: &mut Vec<El>,
    column: usize,
    panes: &[&Pane],
) -> El {
    if panes.is_empty() {
        return col().key(format!("pane-column{column}")).w_full().h_full();
    }
    let shown = s.column_active[column]
        .clone()
        .filter(|key| panes.iter().any(|p| p.key() == *key))
        .unwrap_or_else(|| panes[0].key());
    let strip = pane_tab_strip(
        s,
        k,
        format!("pane-tabs-{column}"),
        panes.iter().map(|p| p.key()).collect(),
        move |s: &mut State, id: &str| {
            s.column_active[column] = Some(id.to_string());
        },
    );
    let content = panes
        .iter()
        .find(|pane| pane.key() == shown)
        .map(|pane| pane_content(s, pane, k, dark, layer))
        .unwrap_or_else(col);
    col()
        .key(format!("pane-column{column}"))
        .w_full()
        .h_full()
        .min_w(0.0)
        .gap(8.0)
        .child(strip)
        .child(content.grow(1.0).min_h(0.0))
}

/// A pane-area tab strip over the given pane keys (select switches, close closes).
fn pane_tab_strip(
    s: &State,
    k: &Kit,
    key: impl Into<String>,
    pane_keys: Vec<String>,
    on_select: impl Fn(&mut State, &str) + 'static,
) -> El {
    let tabs: Vec<TabItem<State>> = pane_keys
        .iter()
        .filter_map(|key| {
            let pane = s.panes.iter().find(|pane| pane.key() == *key)?;
            let (title, icon) = match pane {
                Pane::News(_) => (format!("News — {}", pane.symbol()), &news::NEWS_ICON),
                Pane::Chart(_) => (format!("Chart — {}", pane.symbol()), &chart::CHART_ICON),
            };
            Some(TabItem::new(key.clone(), title).icon(icon))
        })
        .collect();
    let active = pane_keys.first().cloned();
    TabStrip::new(key, TabOrientation::Horizontal)
        .tabs(tabs)
        .active(active.as_deref())
        .on_select(move |s: &mut State, id, _| on_select(s, id))
        .on_close(|s: &mut State, id, _| close_pane(s, id))
        .build(k)
        // The strip grows to fill its column otherwise: hold it to one row of tabs.
        .grow(0.0)
        .h(32.0)
}

/// One pane's content element (routed into the host state).
fn pane_content(s: &State, pane: &Pane, k: &Kit, dark: bool, layer: &mut Vec<El>) -> El {
    match pane {
        Pane::News(pane) => {
            let routes = news_routes(&pane.symbol, s.handle.clone());
            news::pane(pane, k, &routes)
        }
        Pane::Chart(pane) => {
            let project: chart::ChartProject<State> = {
                let symbol = pane.symbol.clone();
                Rc::new(move |s: &mut State| {
                    let found = s.chart_pane_mut(&symbol).is_some();
                    if found {
                        s.chart_pane_mut(&symbol).unwrap()
                    } else {
                        &mut s.detached_chart
                    }
                })
            };
            chart::chart_pane(pane, &project, k, dark, layer)
        }
    }
}

/// The shown pane in the Tabs layout (its routed content).
fn shown_pane(s: &State, key: &str, k: &Kit, dark: bool, layer: &mut Vec<El>) -> El {
    s.panes
        .iter()
        .find(|pane| pane.key() == key)
        .map(|pane| pane_content(s, pane, k, dark, layer))
        .unwrap_or_else(|| col().key("pane-empty").w_full().h_full())
}

/// Lays panes out in an even binary split tree, alternating the axis by depth.
fn tile_panes(panes: Vec<El>, depth: usize, k: &Kit) -> El {
    let mut panes = panes;
    if panes.len() == 1 {
        return panes.remove(0).grow(1.0).min_w(0.0).min_h(0.0);
    }
    let mid = panes.len() / 2;
    let second = panes.split_off(mid);
    let axis = if depth.is_multiple_of(2) {
        rune_kit::shell::SplitAxis::Horizontal
    } else {
        rune_kit::shell::SplitAxis::Vertical
    };
    rune_kit::shell::SplitPane::new(
        axis,
        0.5,
        tile_panes(panes, depth + 1, k),
        tile_panes(second, depth + 1, k),
    )
    .min_sizes(240.0, 180.0)
    .build(k)
    .grow(1.0)
    .min_w(0.0)
    .min_h(0.0)
}

/// The pane's routed actions: each closure finds its pane in the host's state.
fn news_routes(symbol: &str, handle: Option<AppHandle<State>>) -> news::NewsRoutes<State> {
    let symbol = symbol.to_string();
    let host = WatchHost(handle);
    news::NewsRoutes {
        read: {
            let (symbol, host) = (symbol.clone(), host.clone());
            Rc::new(move |s: &mut State, item: &provider::NewsItem| {
                if let Some(pane) = s.news_pane_mut(&symbol) {
                    pane.read(item, &host);
                }
            })
        },
        close_article: {
            let symbol = symbol.clone();
            Rc::new(move |s: &mut State| {
                if let Some(pane) = s.news_pane_mut(&symbol) {
                    pane.close_article();
                }
            })
        },
        refresh: Rc::new(move |s: &mut State| {
            if let Some(pane) = s.news_pane_mut(&symbol) {
                pane.refresh(&host);
            }
        }),
    }
}

fn view(s: &State, cx: &mut Cx<State>) -> El {
    let dark = theme::dark(cx.system_dark());
    let k = Kit::neutral(dark);
    let mut layer = Vec::new();
    let [top, right, bottom, left] = cx.safe_area();
    let padded = |el: El| {
        col()
            .w_full()
            .h_full()
            .fill(theme::page_fill(&k)) // root fill: Rune's window clear color comes from here
            .pt(8.0 + top)
            .pr(20.0 + right)
            .pb(20.0 + bottom)
            .pl(20.0 + left)
            .child(el)
    };

    let dirty_mark = if s.active().dirty { " •" } else { "" };
    let title = text(format!("{}{dirty_mark}", s.active().name))
        .key("list-title")
        .font(type_::TITLE)
        .color(k.c.text_base);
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

    let bar = toolbar(s, &k, &mut layer);

    let market = col()
        .key("market")
        .w_full()
        .h_full()
        .min_w(0.0)
        .gap(12.0)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(12.0)
                .child(title)
                .child(status),
        )
        .child(row().w_full().gap(8.0).child(field).child(add))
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

    // With panes open the window splits: the list on the left, the pane area
    // (tab strip + shown pane) on the right. Without panes the list spans it all.
    let body_content = if s.panes.is_empty() {
        market
    } else {
        rune_kit::shell::SplitPane::horizontal(
            s.pane_split,
            market,
            pane_area(s, &k, dark, &mut layer),
        )
        .key("pane-split")
        .min_sizes(360.0, 280.0)
        .on_change(|s: &mut State, ratio| {
            s.pane_split = ratio;
        })
        .build(&k)
    };

    let body = col()
        .w_full()
        .h_full()
        .gap(12.0)
        .fill(theme::page_fill(&k))
        .child(bar)
        .child(list_tabs(s, &k))
        .child(body_content);

    let body = padded(body);

    if let Some(symbols) = &s.pending_removal {
        let list_name = s.active().name.clone();
        let what = match symbols.len() {
            1 => symbols[0].clone(),
            n => format!("{n} symbols"),
        };
        let confirm = Button::new(format!("Remove {what}"))
            .variant(ButtonVariant::Danger)
            .on_press(confirm_removal)
            .build(&k)
            .key("remove-confirm-remove");
        Dialog::new("remove-confirm", format!("Remove from {}?", list_name))
            .description(format!(
                "{} will be removed from {}. This cannot be undone.",
                what, list_name
            ))
            .fit()
            .open(true)
            .on_close(|s: &mut State| s.pending_removal = None)
            .child(confirm.padding(16.0))
            .build(&k, &mut layer);
    }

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
            .description("Plot a symbol without adding it to a list")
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

    if s.workspace_save_open {
        let field = text_input(&s.workspace_save_input, k.ty.body)
            .key("workspace-save-input")
            .label("Name")
            .placeholder("Workspace name (e.g. Swing)", k.c.text_faint)
            .color(k.c.text_base)
            .grow(1.0)
            .h(36.0)
            .padding(10.0)
            .radius(k.radius.md)
            .fill(k.c.bg_base)
            .on_edit(|s: &mut State| &mut s.workspace_save_input)
            .on_submit(|s: &mut State, _| save_workspace_named(s));
        let save = Button::new("Save workspace")
            .variant(ButtonVariant::Submit)
            .on_press(save_workspace_named)
            .build(&k)
            .key("workspace-save-add");
        let mut form = row().w_full().gap(8.0).child(field).child(save);
        if let Some(error) = &s.workspace_save_error {
            form = form.child(
                text(error.clone())
                    .font(k.ty.text_small)
                    .color(k.c.danger.fg),
            );
        }
        Dialog::new("workspace-save", "Save workspace as")
            .description("Copy the current panels to a named workspace")
            .fit()
            .open(true)
            .on_close(|s: &mut State| s.workspace_save_open = false)
            .child(form.padding(16.0))
            .build(&k, &mut layer);
    }

    root(body, layer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::Descriptor;
    use crate::lists::{Row, RowCell};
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
    fn the_default_watchlist_is_sorted_by_symbol() {
        let state = State::new(None);
        let symbols: Vec<String> = state.lists[0].symbols();
        let mut sorted = symbols.clone();
        sorted.sort_by(|a, b| rune_kit::natural_cmp(a, b));
        assert_eq!(symbols, sorted);
        assert_eq!(symbols.len(), DEFAULT_WATCHLIST.len());
        assert_eq!(state.lists.len(), 1, "only the watchlist tab at launch");
    }

    #[test]
    fn add_symbol_uppercases_rejects_garbage_and_dedupes() {
        let mut state = State::new(None);
        state.refresh_due = false; // the initial fetch is not part of this test

        state.input = TextEdit::new("aapl");
        add_symbol(&mut state);
        assert!(!state.refresh_due, "an existing symbol schedules nothing");
        assert_eq!(
            state.lists[0]
                .rows
                .iter()
                .filter(|r| r.symbol == "AAPL")
                .count(),
            1,
            "no duplicate row"
        );

        state.input = TextEdit::new("  itm ");
        add_symbol(&mut state);
        assert!(state.lists[0].contains("ITM"), "added (sorted into place)");

        state.input = TextEdit::new("bad symbol!");
        add_symbol(&mut state);
        assert!(!state.lists[0].contains("BAD SYMBOL!"), "rejected");

        state.input = TextEdit::new("itm");
        add_symbol(&mut state);
        assert_eq!(
            state.lists[0]
                .rows
                .iter()
                .filter(|r| r.symbol == "ITM")
                .count(),
            1,
            "deduped"
        );
    }

    #[test]
    fn sort_active_rows_orders_numeric_and_text_columns() {
        let mut state = State::new(None);
        state.lists[0].rows = vec![
            Row {
                symbol: "AAA".into(),
                cell: ready("AAA", 100.0, 1.0),
            },
            Row {
                symbol: "BBB".into(),
                cell: ready("BBB", 300.0, -1.0),
            },
            Row {
                symbol: "CCC".into(),
                cell: ready("CCC", 200.0, 0.0),
            },
        ];

        sort_active_rows(&mut state, "price", SortDir::Descending);
        let prices: Vec<f64> = state.lists[0]
            .rows
            .iter()
            .map(|r| match &r.cell {
                RowCell::Ready(q) => q.price,
                _ => f64::NAN,
            })
            .collect();
        assert_eq!(prices, vec![300.0, 200.0, 100.0]);

        sort_active_rows(&mut state, "change", SortDir::Ascending);
        let symbols: Vec<&str> = state.lists[0]
            .rows
            .iter()
            .map(|r| r.symbol.as_str())
            .collect();
        assert_eq!(symbols, vec!["BBB", "CCC", "AAA"]);

        sort_active_rows(&mut state, "symbol", SortDir::Descending);
        let symbols: Vec<&str> = state.lists[0]
            .rows
            .iter()
            .map(|r| r.symbol.as_str())
            .collect();
        assert_eq!(symbols, vec!["CCC", "BBB", "AAA"]);
    }

    #[test]
    fn remove_symbol_drops_the_row() {
        let mut state = State::new(None);
        let before = state.lists[0].rows.len();
        remove_symbol(&mut state, "AAPL");
        assert_eq!(state.lists[0].rows.len(), before - 1);
        assert!(!state.lists[0].contains("AAPL"));
    }

    #[test]
    fn add_and_remove_mark_the_lists_for_saving() {
        let mut state = State::new(None);
        state.lists_dirty = false;

        state.input = TextEdit::new("itm");
        add_symbol(&mut state);
        assert!(state.lists_dirty, "an added symbol is saved");

        state.lists_dirty = false;
        remove_symbol(&mut state, "ITM");
        assert!(state.lists_dirty, "a removed symbol is saved");
    }

    #[test]
    fn a_new_list_opens_an_untitled_tab_and_targets_it() {
        let mut state = State::new(None);
        new_list(&mut state);
        assert_eq!(state.lists.len(), 2);
        assert_eq!(state.active, 1, "the new tab becomes active");
        assert_eq!(state.lists[1].name, "Untitled");
        assert!(state.lists[1].path.is_none(), "session-only until saved");

        // Symbols land in the active (new) list, not the watchlist.
        state.input = TextEdit::new("itm");
        add_symbol(&mut state);
        assert!(state.lists[1].contains("ITM"));
        assert!(!state.lists[0].contains("ITM"));
    }

    #[test]
    fn a_saved_descriptor_opens_as_a_tab_and_reactivates() {
        let path =
            std::env::temp_dir().join(format!("rustytrade-open-{}.yaml", std::process::id()));
        let _ = std::fs::remove_file(&path);
        descriptor::save(
            &path,
            &Descriptor {
                name: "Crypto".into(),
                symbols: vec!["BTC-EUR".into()],
            },
        )
        .expect("write the descriptor");

        let mut state = State::new(None);
        open_descriptor(&mut state, path.clone());
        assert_eq!(state.lists.len(), 2);
        assert_eq!(state.active, 1);
        assert_eq!(state.lists[1].name, "Crypto");
        assert!(state.lists[1].contains("BTC-EUR"));
        assert!(state.lists_dirty, "the open set changed");

        // Opening it again just activates the existing tab.
        state.lists_dirty = false;
        open_descriptor(&mut state, path.clone());
        assert_eq!(state.lists.len(), 2, "no duplicate tab");
        assert_eq!(state.active, 1);
        assert!(!state.lists_dirty, "nothing changed");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn an_unreadable_descriptor_still_opens_and_reports_the_error() {
        let path = std::env::temp_dir().join(format!(
            "rustytrade-open-broken-{}.yaml",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, "\tnot: [valid").expect("write junk");

        let mut state = State::new(None);
        open_descriptor(&mut state, path.clone());
        assert_eq!(state.lists.len(), 2, "the tab still opens");
        assert!(state.lists[1].load_error.is_some());
        assert!(
            status_line(&state).contains("Open failed"),
            "the error shows: {}",
            status_line(&state)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn closing_a_descriptor_tab_drops_it_and_marks_the_lists_dirty() {
        let mut state = State::new(None);
        new_list(&mut state); // active: untitled-1
        let untitled_key = state.lists[1].key.clone();
        close_list(&mut state, &untitled_key);
        assert_eq!(state.lists.len(), 1, "the untitled tab is dropped");
        assert_eq!(state.active, 0, "the watchlist becomes active again");
        assert!(state.lists_dirty);

        // An out-of-range active tab is pulled back into range by a real close.
        state.lists.push(List::untitled(2));
        state.active = 5;
        close_list(&mut state, "untitled-2");
        assert_eq!(state.active, 0, "clamped back into range");
    }

    #[test]
    fn the_watchlist_tab_cannot_close() {
        let mut state = State::new(None);
        new_list(&mut state);
        state.lists_dirty = false;
        close_list(&mut state, WATCHLIST_KEY);
        assert_eq!(state.lists.len(), 2, "the watchlist stays");
        assert!(!state.lists_dirty, "nothing changed");
    }

    #[test]
    fn from_workspace_restores_the_watchlist_lists_and_queues_charts() {
        let saved = persist::Workspace {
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
                    analysis: None,
                },
                persist::SavedChart {
                    symbol: "NVDA".into(),
                    window: persist::WindowBox::default(),
                    range_index: None,
                    custom: None,
                    analysis: None,
                },
            ],
            sheets: vec![persist::SavedSheet {
                path: "/tmp/crypto.yaml".into(),
            }],
            ..persist::Workspace::default()
        };
        let state = State::from_workspace(None, Panel::Primary, "Default".into(), Some(saved));
        let symbols: Vec<String> = state.lists[0].symbols();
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
        assert_eq!(state.pending_charts[0].range_index, Some(2));
        assert_eq!(
            state
                .pending_lists
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            vec!["/tmp/crypto.yaml"],
            "the saved open list reopens as a tab"
        );
    }

    #[test]
    fn from_workspace_keeps_an_emptied_watchlist_empty() {
        let state = State::from_workspace(
            None,
            Panel::Primary,
            "Default".into(),
            Some(persist::Workspace::default()),
        );
        assert!(
            state.lists[0].rows.is_empty(),
            "no fallback to the defaults"
        );
        assert!(state.pending_charts.is_empty());
        assert!(state.pending_lists.is_empty());
    }

    #[test]
    fn from_workspace_without_a_file_uses_the_default_watchlist() {
        let state = State::from_workspace(None, Panel::Primary, "Default".into(), None);
        assert_eq!(state.lists[0].rows.len(), DEFAULT_WATCHLIST.len());
        assert!(state.pending_charts.is_empty());
    }

    #[test]
    fn quitting_without_a_handle_never_touches_the_state_file() {
        let mut state = State::new(None);
        app_quit(&mut state, &mut Tx::default());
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
    fn the_refresh_icon_schedules_a_refresh() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt.update(|s, _| s.refresh_due = false);
        rt.frame(0.0);
        let (x, y) = rt.find("tb-refresh").expect("the refresh icon");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert!(rt.state.refresh_due, "the icon scheduled a refresh");
    }

    #[test]
    fn the_new_panel_icon_opens_a_secondary_panel() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find("tb-new-panel").expect("the new-panel icon");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(secondary_count(), 1, "a secondary panel opened");
    }
    #[test]
    fn the_new_chart_icon_opens_the_dialog_and_it_opens_a_solo_chart() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find("tb-new-chart").expect("the new-chart icon");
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
            "the chart window opened without a list row"
        );
        assert!(
            !rt.state.lists.iter().any(|l| l.contains("ITM")),
            "the lists are untouched"
        );
    }

    #[test]
    fn the_app_menu_opens_lists_its_actions_and_closes_on_a_second_click() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find("menu-app-trigger").expect("the app menu trigger");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert!(rt.state.open_menu);
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        for expected in [
            "Refresh now",
            "Save list",
            "Save list as\u{2026}",
            "Quit RustyTrade",
        ] {
            assert!(texts.iter().any(|t| t == expected), "{expected}: {texts:?}");
        }
        assert!(texts.iter().any(|t| t == "Ctrl+Q"), "shortcut shown");

        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert!(!rt.state.open_menu, "the trigger toggles it closed");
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
    fn ctrl_w_closes_the_active_tab_but_never_the_watchlist() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.on_key = Some(app_key);
        rt.frame(0.0);
        rt.update(|s, _| new_list(s));
        rt.frame(0.0);
        assert_eq!(rt.state.lists.len(), 2);
        rt.key(KeyEvent {
            key: Key::Command('w'),
            mods: Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(rt.state.lists.len(), 1, "the active tab closed");

        rt.key(KeyEvent {
            key: Key::Command('w'),
            mods: Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(rt.state.lists.len(), 1, "the watchlist never closes");
    }

    #[test]
    fn a_failed_symbol_check_adds_nothing_and_reports_the_error() {
        let mut state = State::new(None);
        state.verifying.push("SGO".to_string());

        land_add(
            &mut state,
            WATCHLIST_KEY,
            "SGO",
            Err("no data for SGO".into()),
        );
        assert!(
            !state.lists[0].contains("SGO"),
            "a bogus symbol never becomes a row"
        );
        assert!(!state.lists_dirty, "nothing changed");
        assert_eq!(state.add_error.as_deref(), Some("no data for SGO"));
        assert!(state.verifying.is_empty(), "the check is settled");
        assert!(
            status_line(&state).contains("no data for SGO"),
            "the error shows: {}",
            status_line(&state)
        );
    }

    #[test]
    fn a_successful_symbol_check_adds_the_row_to_its_target_list() {
        let mut state = State::new(None);
        new_list(&mut state);
        let key = state.lists[1].key.clone();
        state.refresh_due = false;
        state.verifying.push("ITM".to_string());

        land_add(&mut state, &key, "ITM", Ok(()));
        assert!(state.lists[1].contains("ITM"));
        assert!(
            !state.lists[0].contains("ITM"),
            "only the target list grows"
        );
        assert!(state.refresh_due, "the new row is fetched");
        assert!(state.lists_dirty, "the change is saved");
        assert_eq!(state.add_error, None);
        assert!(state.verifying.is_empty());
    }

    #[test]
    fn a_check_for_a_closed_list_is_dropped() {
        let mut state = State::new(None);
        new_list(&mut state);
        let key = state.lists[1].key.clone();
        state.verifying.push("ITM".to_string());
        close_list(&mut state, &key);

        land_add(&mut state, &key, "ITM", Ok(()));
        assert!(
            !state.lists.iter().any(|l| l.contains("ITM")),
            "no list resurrects"
        );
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
        assert!(state.lists[0].contains("SGO.PA"));
        assert!(state.refresh_due);
        assert!(state.lists_dirty);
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
    fn a_row_click_no_longer_opens_the_chart() {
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
            rt.state.last_opened, None,
            "the click selects; only `g` (or the glyph) plots"
        );
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("status")),
            "the quote window stays on screen"
        );
    }
}

#[cfg(test)]
mod workspace_tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn a_workspace_switch_replaces_the_panels_and_finalizes() {
        let mut state = State::new(None);
        state.input = TextEdit::new("aapl");
        let snapshot = persist::Workspace {
            watchlist: vec!["MSFT".into()],
            ..persist::Workspace::default()
        };
        let target = persist::Workspace {
            watchlist: vec!["TSLA".into()],
            charts: vec![persist::SavedChart {
                symbol: "NVDA".into(),
                window: persist::WindowBox::default(),
                range_index: Some(3),
                custom: None,
                analysis: None,
            }],
            sheets: vec![persist::SavedSheet {
                path: "/tmp/crypto.yaml".into(),
            }],
            ..persist::Workspace::default()
        };

        begin_workspace_switch(&mut state, "Swing".into(), snapshot, target);
        assert_eq!(state.workspace, "Default", "the switch finalizes later");
        assert_eq!(state.lists[0].symbols(), vec!["TSLA"]);
        assert_eq!(state.active, 0);
        assert_eq!(
            state
                .pending_charts
                .iter()
                .map(|c| c.symbol.as_str())
                .collect::<Vec<_>>(),
            vec!["NVDA"]
        );
        assert_eq!(
            state
                .pending_lists
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            vec!["/tmp/crypto.yaml"]
        );
        assert!(state.refresh_due, "the new watchlist is fetched");
        assert!(state.input.text.is_empty(), "the add flow was dropped");
        assert!(state.switching.is_some());
        // Nothing was sent away in this headless run: the switch can finalize even
        // if a parallel test holds registry entries.
        state.switching.as_mut().expect("switching").closing = 0;

        // The next poll finalizes.
        poll(&mut state, 0.0, &mut Tx::default());
        assert_eq!(state.workspace, "Swing");
        assert!(state.switching.is_none(), "finalized");
        assert!(state.save_error.is_none(), "headless runs never write");
    }

    #[test]
    fn a_switch_to_the_current_workspace_is_a_no_op() {
        let mut state = State::new(None);
        state.refresh_due = false;
        begin_workspace_switch(
            &mut state,
            "Default".into(),
            persist::Workspace::default(),
            persist::Workspace::default(),
        );
        assert!(state.switching.is_none());
        assert!(!state.refresh_due);
    }

    #[test]
    fn save_workspace_as_validates_and_updates_the_listing() {
        let mut state = State::new(None);
        state.workspace_save_open = true;

        state.workspace_save_input = TextEdit::new("  ");
        save_workspace_named(&mut state);
        assert!(state.workspace_save_error.is_some(), "empty name rejected");
        assert!(state.workspace_save_open, "the dialog stays");

        state.workspace_save_input = TextEdit::new("Default");
        save_workspace_named(&mut state);
        assert!(
            state.workspace_save_error.is_some(),
            "the current workspace is rejected"
        );

        state.workspace_save_input = TextEdit::new("Swing");
        save_workspace_named(&mut state);
        assert!(!state.workspace_save_open, "accepted");
        assert_eq!(state.workspace_save_error, None);
        assert_eq!(state.workspaces, vec!["Default", "Swing"], "listed sorted");
    }

    #[test]
    fn the_app_menu_lists_the_workspace_actions() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt.update(|s, _| {
            s.workspaces = vec!["Default".into(), "Swing".into()];
            s.open_menu = true;
        });
        rt.frame(0.0);
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        for expected in [
            "Open workspace: Swing",
            "Delete workspace: Swing",
            "Save workspace as\u{2026}",
        ] {
            assert!(texts.iter().any(|t| t == expected), "{expected}: {texts:?}");
        }
    }

    #[test]
    fn the_workspace_save_dialog_opens_from_the_menu_and_saves() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find("menu-app-trigger").expect("the app menu trigger");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        // Click by text: the items' index keys shift whenever the menu changes.
        let elements = rt.elements();
        let item = elements
            .iter()
            .find(|e| e.text.as_deref() == Some("Save workspace as\u{2026}"))
            .expect("the Save workspace as… item");
        let (x, y) = (
            item.rect[0] + item.rect[2] / 2.0,
            item.rect[1] + item.rect[3] / 2.0,
        );
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.state.workspace_save_open, "the dialog opened");
        assert!(!rt.state.open_menu, "the menu closed");
    }
}

#[cfg(test)]
mod rename_tests {
    use super::*;
    use crate::descriptor::Descriptor;
    use rune::{Env, Runtime};

    #[test]
    fn renaming_a_descriptor_list_saves_its_file() {
        let path =
            std::env::temp_dir().join(format!("rustytrade-rename-{}.yaml", std::process::id()));
        let _ = std::fs::remove_file(&path);
        descriptor::save(
            &path,
            &Descriptor {
                name: "Crypto".into(),
                symbols: vec!["BTC-EUR".into()],
            },
        )
        .expect("write the descriptor");

        let mut state = State::new(None);
        open_descriptor(&mut state, path.clone());
        let key = state.lists[1].key.clone();

        rename_list(&mut state, &key, "  Altcoins  ".into());
        assert_eq!(state.lists[1].name, "Altcoins", "trimmed");
        let saved = descriptor::load(&path).expect("the file exists");
        assert_eq!(
            saved.name, "Altcoins",
            "the descriptor file carries the name"
        );
        assert!(!state.lists[1].dirty, "the rename was saved, not staged");
        assert_eq!(state.save_error, None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn renaming_the_watchlist_updates_its_tab_and_nothing_else_writes_headless() {
        let mut state = State::new(None);
        rename_list(&mut state, WATCHLIST_KEY, "Long-term".into());
        assert_eq!(state.lists[0].name, "Long-term");
        assert_eq!(state.save_error, None, "headless runs never write");
        // The table's sheet title follows the list name.
        assert_eq!(state.active().name, "Long-term");
    }

    #[test]
    fn an_empty_rename_is_a_cancel_and_unknown_keys_are_ignored() {
        let mut state = State::new(None);
        rename_list(&mut state, WATCHLIST_KEY, "   ".into());
        assert_eq!(state.lists[0].name, "Watchlist", "empty: cancelled");
        rename_list(&mut state, "missing", "Nope".into());
        assert_eq!(state.lists.len(), 1, "no list was created");
    }

    #[test]
    fn renaming_an_untitled_list_stays_session_only() {
        let mut state = State::new(None);
        new_list(&mut state);
        let key = state.lists[1].key.clone();
        state.lists_dirty = false;
        rename_list(&mut state, &key, "Scratch".into());
        assert_eq!(state.lists[1].name, "Scratch");
        assert!(
            !state.lists_dirty,
            "nothing to persist for an untitled list"
        );
    }

    #[test]
    fn the_double_click_starts_an_inline_rename() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find("t-watchlist").expect("the watchlist tab");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.05);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        let Some((key, edit)) = &rt.state.renaming else {
            panic!("no rename started");
        };
        assert_eq!(key, WATCHLIST_KEY);
        assert_eq!(edit.text, "Watchlist", "the editor is prefilled");

        // The tab renders an editor instead of its title while renaming.
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("tab-rename")),
            "the inline editor is mounted"
        );
    }

    #[test]
    fn the_menu_starts_renaming_the_active_list() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find("menu-app-trigger").expect("the app menu trigger");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        eprintln!(
            "DBG texts: {:?}",
            rt.elements()
                .iter()
                .filter_map(|e| e.text.clone())
                .collect::<Vec<_>>()
        );
        // Menu items are keyed by index (fragile across menu edits): click by text.
        let elements = rt.elements();
        let item = elements
            .iter()
            .find(|e| e.text.as_deref() == Some("Rename list"))
            .expect("the Rename list item");
        let (x, y) = (
            item.rect[0] + item.rect[2] / 2.0,
            item.rect[1] + item.rect[3] / 2.0,
        );
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        assert!(
            rt.state.renaming.is_some(),
            "the active list's rename started"
        );
        assert!(!rt.state.open_menu, "the menu closed");
    }
}

#[cfg(test)]
mod removal_tests {
    use super::*;
    use rune::{Env, Key, Mods, Runtime};

    #[test]
    fn delete_requests_removal_of_selected_rows_then_the_cursor_row() {
        let mut state = State::new(None);
        // The selection wins.
        state.lists[0].table.select("AAPL");
        request_removal(&mut state);
        assert_eq!(
            state.pending_removal,
            Some(vec!["AAPL".to_string()]),
            "the selected row is requested"
        );

        // `select` also puts the cursor on the row, so a cursor-only request is
        // covered by clearing the selection first.
        let mut state = State::new(None);
        state.lists[0].table.select("TSLA");
        state.lists[0].table.clear_selection();
        assert_eq!(state.lists[0].table.cursor(), Some("TSLA"));
        request_removal(&mut state);
        assert_eq!(
            state.pending_removal,
            Some(vec!["TSLA".to_string()]),
            "no selection: the cursor's row is requested"
        );

        // Symbols not in the list are dropped; nothing in the table: no dialog.
        let mut state = State::new(None);
        state.lists[0].table.select("MISSING");
        request_removal(&mut state);
        assert_eq!(state.pending_removal, None, "nothing to remove");
    }

    #[test]
    fn delete_while_a_dialog_or_rename_is_open_does_nothing() {
        let mut state = State::new(None);
        state.lists[0].table.select("AAPL");
        state.pending_removal = Some(vec!["AAPL".into()]);
        request_removal(&mut state);
        assert_eq!(
            state.pending_removal.as_ref().map(|v| v.len()),
            Some(1),
            "the pending confirmation is kept"
        );

        let mut state = State::new(None);
        state.lists[0].table.select("AAPL");
        state.renaming = Some((WATCHLIST_KEY.to_string(), TextEdit::new("x")));
        request_removal(&mut state);
        assert_eq!(
            state.pending_removal, None,
            "the rename editor owns the key"
        );
    }

    #[test]
    fn confirm_removal_removes_every_pending_symbol_and_schedules_a_refresh() {
        let mut state = State::new(None);
        state.refresh_due = false;
        state.lists_dirty = false;
        state.pending_removal = Some(vec!["AAPL".into(), "TSLA".into()]);

        confirm_removal(&mut state);
        assert!(!state.lists[0].contains("AAPL"));
        assert!(!state.lists[0].contains("TSLA"));
        assert_eq!(state.lists[0].rows.len(), DEFAULT_WATCHLIST.len() - 2);
        assert!(state.refresh_due, "the removals are fetched");
        assert!(state.lists_dirty, "the change is saved");
        assert_eq!(state.pending_removal, None, "the dialog closed");
    }

    #[test]
    fn delete_opens_the_confirmation_and_its_button_removes_the_row() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.on_key = Some(app_key);
        rt.frame(0.0);
        // Select the row (the table's selection; a click both selects and opens a
        // chart, the selection side is the table's own concern).
        rt.update(|s, _| s.lists[0].table.select("AAPL"));
        rt.frame(0.0);

        rt.key(KeyEvent {
            key: Key::Delete,
            mods: Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(
            rt.state.pending_removal,
            Some(vec!["AAPL".to_string()]),
            "Delete asks for confirmation"
        );
        assert!(
            rt.elements()
                .iter()
                .any(|e| e.key.as_deref() == Some("remove-confirm-remove")),
            "the confirmation dialog is mounted"
        );

        // Confirming removes the row and closes the dialog.
        let (x, y) = rt.find("remove-confirm-remove").expect("the Remove button");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert!(!rt.state.lists[0].contains("AAPL"), "the row was removed");
        assert_eq!(rt.state.pending_removal, None, "the dialog closed");
    }
}

#[cfg(test)]
mod chart_key_tests {
    use super::*;
    use rune::{Env, Key, Mods, Runtime};

    #[test]
    fn g_plots_the_cursored_row_but_nothing_without_a_cursor() {
        let mut state = State::new(None);
        request_chart(&mut state);
        assert_eq!(state.last_opened, None, "no cursor: nothing to plot");

        state.lists[0].table.select("TSLA");
        request_chart(&mut state);
        assert_eq!(state.last_opened.as_deref(), Some("TSLA"));

        // A symbol not in the list is ignored.
        let mut state = State::new(None);
        state.lists[0].table.select("MISSING");
        request_chart(&mut state);
        assert_eq!(state.last_opened, None);
    }

    #[test]
    fn g_while_a_dialog_or_rename_is_open_does_nothing() {
        let mut state = State::new(None);
        state.lists[0].table.select("AAPL");
        state.new_chart_open = true;
        request_chart(&mut state);
        assert_eq!(state.last_opened, None, "the dialog owns the keys");

        let mut state = State::new(None);
        state.lists[0].table.select("AAPL");
        state.renaming = Some((WATCHLIST_KEY.to_string(), TextEdit::new("x")));
        request_chart(&mut state);
        assert_eq!(state.last_opened, None, "the rename editor owns the keys");
    }

    #[test]
    fn the_g_key_opens_the_selected_rows_chart_through_the_app_key_handler() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.on_key = Some(app_key);
        rt.frame(0.0);
        rt.update(|s, _| s.lists[0].table.select("AAPL"));
        rt.frame(0.0);
        rt.key(KeyEvent {
            key: Key::Text("g".into()),
            mods: Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(
            rt.state.last_opened.as_deref(),
            Some("AAPL"),
            "g plotted the selected row"
        );
    }
}

#[cfg(test)]
mod cursor_tests {
    use super::*;
    use rune::{Env, Key, Mods, Runtime};

    #[test]
    fn seed_cursor_selects_the_first_row_and_repairs_a_stale_cursor() {
        let mut state = State::new(None);
        seed_cursor(&mut state);
        assert_eq!(
            state.lists[0].table.cursor(),
            Some("^FCHI"),
            "the first row gains the cursor"
        );

        // An existing cursor is left alone.
        state.lists[0].table.select("TSLA");
        seed_cursor(&mut state);
        assert_eq!(state.lists[0].table.cursor(), Some("TSLA"));

        // A cursored symbol that was removed re-seeds on the first row.
        state.lists[0].remove_symbol("TSLA");
        seed_cursor(&mut state);
        assert_eq!(
            state.lists[0].table.cursor(),
            Some("^FCHI"),
            "the stale cursor is repaired"
        );

        // An empty list never gains a cursor.
        let mut state = State::new(None);
        state.lists[0].rows.clear();
        seed_cursor(&mut state);
        assert_eq!(state.lists[0].table.cursor(), None);
    }

    #[test]
    fn the_first_poll_focuses_the_table_and_seeds_the_cursor() {
        let mut state = State::new(None);
        state.handle = None;
        state.refresh_due = false; // keep the poll's fetch side out of this
        state.refresh_due = false;
        poll(&mut state, 0.0, &mut Tx::default());
        assert!(
            !state.table_focus_pending,
            "the table focus request was made once"
        );
        assert_eq!(
            state.lists[0].table.cursor(),
            Some("^FCHI"),
            "g and Delete have a row immediately"
        );
    }

    #[test]
    fn a_headless_window_renders_with_a_cursored_row_and_keys_reach_the_app() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.poll = Some(poll);
        rt.on_key = Some(app_key);
        rt.frame(0.0);
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        // No click happened: the cursor is already on the first row.
        let cursor = rt.state.lists[0]
            .table
            .cursor()
            .expect("a cursor without a click")
            .to_string();
        // g on it opens the chart through the app-level key handler.
        rt.key(KeyEvent {
            key: Key::Text("g".into()),
            mods: Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(
            rt.state.last_opened.as_deref(),
            Some(cursor.as_str()),
            "g works without a prior click"
        );
    }
}

#[cfg(test)]
mod news_key_tests {
    use super::*;
    use rune::{Env, Key, Mods, Runtime};

    #[test]
    fn n_opens_the_cursored_row_but_nothing_without_a_cursor() {
        let mut state = State::new(None);
        request_news(&mut state);
        assert_eq!(state.last_news, None, "no cursor: nothing to open");

        state.lists[0].table.select("TSLA");
        request_news(&mut state);
        assert_eq!(state.last_news.as_deref(), Some("TSLA"));

        // A symbol not in the list is ignored.
        let mut state = State::new(None);
        state.lists[0].table.select("MISSING");
        request_news(&mut state);
        assert_eq!(state.last_news, None);
    }

    #[test]
    fn n_while_a_dialog_or_rename_is_open_does_nothing() {
        let mut state = State::new(None);
        state.lists[0].table.select("AAPL");
        state.pending_removal = Some(vec!["AAPL".into()]);
        request_news(&mut state);
        assert_eq!(state.last_news, None, "the dialog owns the keys");

        let mut state = State::new(None);
        state.lists[0].table.select("AAPL");
        state.renaming = Some((WATCHLIST_KEY.to_string(), TextEdit::new("x")));
        request_news(&mut state);
        assert_eq!(state.last_news, None, "the rename editor owns the keys");
    }

    #[test]
    fn the_n_key_opens_the_selected_rows_news_through_the_app_key_handler() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.poll = Some(poll);
        rt.on_key = Some(app_key);
        rt.frame(0.0);
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        rt.key(KeyEvent {
            key: Key::Text("n".into()),
            mods: Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(
            rt.state.last_news.as_deref(),
            Some("^FCHI"),
            "n opened the cursored row's news"
        );
    }
}

#[cfg(test)]
mod pane_tests {
    use super::*;
    use rune::{Env, Key, Mods, Runtime};

    #[test]
    fn opening_a_news_pane_creates_activates_and_dedupes() {
        let mut state = State::new(None);
        state.refresh_due = false;

        open_news_pane(&mut state, "AAPL".into());
        assert_eq!(state.panes.len(), 1);
        assert_eq!(state.active_pane.as_deref(), Some("news-AAPL"));

        // Opening it again only activates it.
        open_news_pane(&mut state, "AAPL".into());
        assert_eq!(state.panes.len(), 1);
        assert_eq!(state.active_pane.as_deref(), Some("news-AAPL"));

        // A second symbol is added and becomes the shown pane.
        open_news_pane(&mut state, "MSFT".into());
        assert_eq!(state.panes.len(), 2);
        assert_eq!(state.active_pane.as_deref(), Some("news-MSFT"));

        // Closing it falls back to the remaining pane.
        close_pane(&mut state, "news-MSFT");
        assert_eq!(state.panes.len(), 1);
        assert_eq!(state.active_pane.as_deref(), Some("news-AAPL"));

        // Headless runs never touch the state file.
        assert_eq!(state.save_error, None);
    }

    #[test]
    fn the_n_key_opens_a_rendered_news_pane() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.poll = Some(poll);
        rt.on_key = Some(app_key);
        rt.frame(0.0);
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        rt.update(|s, _| s.lists[0].table.select("AAPL"));
        rt.frame(0.0);
        rt.key(KeyEvent {
            key: Key::Text("n".into()),
            mods: Mods::default(),
        });
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.panes.len(), 1, "the pane opened");
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(
            texts.iter().any(|t| t == "News — AAPL"),
            "the pane is rendered: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "Click a headline to read it here — it no longer opens a browser tab"),
            "the headline list is mounted: {texts:?}"
        );
    }

    #[test]
    fn a_news_request_from_a_chart_opens_the_pane_in_the_primary() {
        let mut state = State::new(None);
        state.refresh_due = false;
        news::request_open("MSFT".into());
        // The request rides until the panel's poll drains it.
        poll(&mut state, 0.0, &mut Tx::default());
        assert_eq!(
            state.panes.iter().map(|p| p.symbol()).collect::<Vec<_>>(),
            vec!["MSFT"],
            "the queued request opened the pane"
        );
        assert!(news::take_requests().is_empty(), "drained");
    }

    #[test]
    fn a_workspace_switch_replaces_the_news_panes() {
        let mut state = State::new(None);
        open_news_pane(&mut state, "AAPL".into());
        let target = persist::Workspace {
            news: vec![persist::SavedNews {
                symbol: "MSFT".into(),
                window: persist::WindowBox::default(),
                range_index: None,
                custom: None,
                analysis: None,
            }],
            ..persist::Workspace::default()
        };
        begin_workspace_switch(
            &mut state,
            "Swing".into(),
            persist::Workspace::default(),
            target,
        );
        state.switching.as_mut().expect("switching").closing = 0;
        poll(&mut state, 0.0, &mut Tx::default());
        assert_eq!(state.workspace, "Swing");
        assert_eq!(
            state.panes.iter().map(|p| p.symbol()).collect::<Vec<_>>(),
            vec!["MSFT"],
            "the target workspace's news panes replaced the old ones"
        );
    }
}

#[cfg(test)]
mod chart_pane_tests {
    use super::*;
    use rune::{Env, Key, Mods, Runtime};

    #[test]
    fn the_g_key_opens_a_rendered_chart_pane() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.poll = Some(poll);
        rt.on_key = Some(app_key);
        rt.frame(0.0);
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        rt.update(|s, _| s.lists[0].table.select("AAPL"));
        rt.frame(0.0);
        rt.key(KeyEvent {
            key: Key::Text("g".into()),
            mods: Mods::default(),
        });
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.state.panes.len(), 1, "the chart pane opened");
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(
            texts.iter().any(|t| t == "AAPL"),
            "the chart is rendered: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "Analysis"),
            "the analysis menu trigger is mounted: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "Refresh"),
            "the chart header is mounted: {texts:?}"
        );
    }

    #[test]
    fn opening_a_chart_twice_activates_its_pane() {
        let mut state = State::new(None);
        open_chart(&mut state, "AAPL".into());
        open_chart(&mut state, "MSFT".into());
        assert_eq!(state.panes.len(), 2);
        assert_eq!(state.active_pane.as_deref(), Some("chart-MSFT"));

        // Opening an already-plotted symbol brings its pane forward.
        open_chart(&mut state, "AAPL".into());
        assert_eq!(state.panes.len(), 2, "no duplicate pane");
        assert_eq!(state.active_pane.as_deref(), Some("chart-AAPL"));
        assert_eq!(state.last_opened.as_deref(), Some("AAPL"));
        assert_eq!(state.save_error, None, "headless runs never persist");
    }

    #[test]
    fn a_workspace_switch_replaces_the_chart_panes() {
        let mut state = State::new(None);
        open_chart(&mut state, "AAPL".into());
        let target = persist::Workspace {
            charts: vec![persist::SavedChart {
                symbol: "NVDA".into(),
                window: persist::WindowBox::default(),
                range_index: Some(2),
                custom: None,
                analysis: None,
            }],
            ..persist::Workspace::default()
        };
        begin_workspace_switch(
            &mut state,
            "Swing".into(),
            persist::Workspace::default(),
            target,
        );
        state.switching.as_mut().expect("switching").closing = 0;
        poll(&mut state, 0.0, &mut Tx::default());
        assert_eq!(state.workspace, "Swing");
        assert_eq!(
            state.panes.iter().map(|p| p.symbol()).collect::<Vec<_>>(),
            vec!["NVDA"],
            "the target workspace's chart panes replaced the old ones"
        );
        let Some(Pane::Chart(chart)) = state.panes.first() else {
            panic!("a chart pane was restored");
        };
        assert_eq!(chart.range_index, 2, "the saved range rides along");
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use rune::{Env, Runtime};

    fn two_panes(state: &mut State) {
        open_news_pane(state, "AAPL".into());
        open_chart(state, "MSFT".into());
    }

    #[test]
    fn tabs_shows_only_the_active_pane() {
        let mut state = State::new(None);
        two_panes(&mut state);
        set_layout(&mut state, PaneLayout::Tabs);
        state.active_pane = Some("news-AAPL".into());
        let mut rt = Runtime::new(state, view, (1080.0, 640.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(
            texts.iter().any(|t| t == "News — AAPL"),
            "the active pane shows: {texts:?}"
        );
        assert!(
            !texts.iter().any(|t| t == "Analysis"),
            "the other pane's content is hidden (strip titles remain): {texts:?}"
        );
    }

    #[test]
    fn tiled_shows_every_pane_at_once() {
        let mut state = State::new(None);
        two_panes(&mut state);
        set_layout(&mut state, PaneLayout::Tiled);
        let mut rt = Runtime::new(state, view, (1080.0, 640.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(
            texts.iter().any(|t| t == "News — AAPL") && texts.iter().any(|t| t == "Analysis"),
            "both panes show (the chart by its Analysis menu): {texts:?}"
        );
    }

    #[test]
    fn split_shows_one_pane_per_column() {
        let mut state = State::new(None);
        two_panes(&mut state);
        set_layout(&mut state, PaneLayout::Split);
        let mut rt = Runtime::new(state, view, (1080.0, 640.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(
            texts.iter().any(|t| t == "News — AAPL") && texts.iter().any(|t| t == "Chart — MSFT"),
            "both columns show their pane: {texts:?}"
        );
    }

    #[test]
    fn the_menu_switches_the_layout_and_persists_it() {
        let mut rt = Runtime::new(
            State::new(None),
            view,
            (1080.0, 640.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find("menu-app-trigger").expect("the app menu trigger");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        // Click by text: the items' index keys shift whenever the menu changes.
        let elements = rt.elements();
        let item = elements
            .iter()
            .find(|e| e.text.as_deref() == Some("Tiled"))
            .expect("the Tiled layout item");
        let (x, y) = (
            item.rect[0] + item.rect[2] / 2.0,
            item.rect[1] + item.rect[3] / 2.0,
        );
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.layout, PaneLayout::Tiled, "the layout switched");
        assert!(!rt.state.open_menu, "the menu closed");
        assert_eq!(rt.state.save_error, None, "headless runs never persist");
    }

    #[test]
    fn switching_layout_keeps_the_panes() {
        let mut state = State::new(None);
        two_panes(&mut state);
        set_layout(&mut state, PaneLayout::Tiled);
        set_layout(&mut state, PaneLayout::Split);
        assert_eq!(state.panes.len(), 2, "no pane was closed");
    }
}
