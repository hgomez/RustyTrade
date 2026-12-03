//! Persistence of the quote window's lists and open chart windows to a YAML state
//! file.
//!
//! The file lives at `$XDG_CONFIG_HOME/rustytrade/state.yaml` (or
//! `$HOME/.config/rustytrade/state.yaml`), overridable with `RUSTYTRADE_STATE`. It is
//! written whenever the watchlist membership changes, when a chart window reports its
//! placement (debounced; Wayland never reports one), and when a chart window closes.
//! At launch [`load`] restores the watchlist, the watchlist window geometry and the
//! chart windows that were open when the app last quit.
//!
//! On Wayland compositors own window positions, so Rune never reports a placement
//! there: chart entries are still saved (which windows were open) but without a
//! position, and they reopen at Rune's default placement.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rune::WindowPlacement;
use serde::{Deserialize, Serialize};

/// A saved window geometry: physical pixels plus the scale they were measured at.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowBox {
    /// Frame top-left in physical pixels (`None`: the compositor or the default decides).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<[i32; 2]>,
    /// Content size in physical pixels (`[0, 0]`: unset, keep the app's default size).
    #[serde(default)]
    pub size: [u32; 2],
    /// Physical pixels per point on the window's display when saved.
    #[serde(default = "default_scale")]
    pub scale: f64,
    #[serde(default)]
    pub maximized: bool,
}

fn default_scale() -> f64 {
    1.0
}

impl Default for WindowBox {
    fn default() -> Self {
        WindowBox {
            position: None,
            size: [0, 0],
            scale: 1.0,
            maximized: false,
        }
    }
}

impl WindowBox {
    /// Captures what Rune reports on moves, resizes and state changes.
    pub fn from_placement(placement: &WindowPlacement) -> WindowBox {
        WindowBox {
            position: Some([placement.position.0, placement.position.1]),
            size: [placement.content_size.0, placement.content_size.1],
            scale: placement.scale,
            maximized: placement.maximized,
        }
    }

    /// The saved geometry as a Rune placement, for `WindowSpec::window_placement`.
    pub fn as_placement(&self) -> WindowPlacement {
        let [x, y] = self.position.unwrap_or([0, 0]);
        let [w, h] = self.size;
        WindowPlacement {
            position: (x, y),
            content_position: (x, y),
            content_size: (w, h),
            scale: if self.scale > 0.0 && self.scale.is_finite() {
                self.scale
            } else {
                1.0
            },
            maximized: self.maximized,
            minimized: false,
            full_screen: false,
            restore: None,
            display: None,
            work_area: None,
        }
    }

    /// True when nothing was ever reported for this window: restoring it means keeping
    /// Rune's default placement and size.
    pub fn is_unset(&self) -> bool {
        self.position.is_none() && self.size == [0, 0]
    }

    /// Merges a native geometry sample (size, scale, maximized) into the box, keeping
    /// any position. Wayland compositors never expose positions (the protocol has no
    /// global coordinates for clients), so under Wayland `App::on_placement` never
    /// fires and sizes arrive through `App::on_window_geometry` instead.
    pub fn with_geometry(mut self, size: [u32; 2], scale: f64, maximized: bool) -> WindowBox {
        self.size = size;
        self.scale = scale;
        self.maximized = maximized;
        self
    }
}

/// One open chart window: its symbol, saved geometry and picker state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedChart {
    pub symbol: String,
    #[serde(flatten)]
    pub window: WindowBox,
    /// The range-picker index last shown in the window (absent in older files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_index: Option<usize>,
    /// The applied custom window (only set when the picker sits on *Custom*).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<crate::provider::Range>,
    /// The price-action analyses the window showed (absent in older files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<crate::chart::AnalysisToggles>,
}

/// One open news window: its symbol and saved geometry (same shape as a chart entry).
pub type SavedNews = SavedChart;

/// One open quote list: its descriptor file (the watchlist is persisted separately).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedSheet {
    pub path: String,
}

/// One secondary Market Watch panel: its stable id, geometry and open lists (the
/// primary panel is not persisted here: its watchlist and open lists are the
/// workspace's own `watchlist` and `sheets` fields).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedQuote {
    pub id: String,
    #[serde(flatten)]
    pub window: WindowBox,
    /// The panel's open lists (descriptor paths, in tab order).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lists: Vec<String>,
    /// The panel's pane-area ratios (absent: defaults; secondaries only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_ratios: Option<[f32; 2]>,
}

/// One workspace: the panels and context a named layout remembers. The fields are
/// the old flat state-file shape (kept for migration, D-027/W2).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    /// Watched symbols, in saved order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watchlist: Vec<String>,
    /// The quote window's geometry, once the platform reported a placement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watchlist_window: Option<WindowBox>,
    /// Chart windows that were open.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub charts: Vec<SavedChart>,
    /// Open quote lists (descriptor files); the watchlist is always the first tab.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sheets: Vec<SavedSheet>,
    /// News windows that were open.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub news: Vec<SavedNews>,
    /// Secondary Market Watch panels.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quotes: Vec<SavedQuote>,
    /// The built-in watchlist's display name (absent: "Watchlist").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watchlist_name: Option<String>,
    /// The primary panel's pane-area ratios: the quote list's share of the window
    /// width, then the charts zone's share of the panes side (absent: defaults).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_ratios: Option<[f32; 2]>,
}

/// The name of the workspace pre-existing state files migrate into.
pub const DEFAULT_WORKSPACE: &str = "Default";

/// The whole persisted application state: named workspaces plus the active one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedState {
    /// Which workspace the panels belong to (the one the app shows).
    #[serde(default = "default_workspace")]
    pub active: String,
    /// The workspaces by name (sorted, so menu listings are stable).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub workspaces: BTreeMap<String, Workspace>,
}

fn default_workspace() -> String {
    DEFAULT_WORKSPACE.to_string()
}

impl Default for SavedState {
    fn default() -> Self {
        SavedState {
            active: DEFAULT_WORKSPACE.to_string(),
            workspaces: BTreeMap::from([(DEFAULT_WORKSPACE.to_string(), Workspace::default())]),
        }
    }
}

impl SavedState {
    /// The active workspace's panels (or an empty workspace when absent).
    pub fn active_workspace(&self) -> &Workspace {
        self.workspaces.get(&self.active).unwrap_or(&EMPTY)
    }
}

static EMPTY: Workspace = Workspace::empty();

impl Workspace {
    pub const fn empty() -> Workspace {
        Workspace {
            watchlist: Vec::new(),
            watchlist_window: None,
            charts: Vec::new(),
            sheets: Vec::new(),
            news: Vec::new(),
            quotes: Vec::new(),
            watchlist_name: None,
            pane_ratios: None,
        }
    }
}

/// The state file's path (`RUSTYTRADE_STATE` overrides the default config location).
fn path() -> PathBuf {
    if let Some(override_path) = std::env::var_os("RUSTYTRADE_STATE") {
        return PathBuf::from(override_path);
    }
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    config_dir.join("rustytrade").join("state.yaml")
}

/// Guards the load-modify-write cycles of every save (each save rewrites the whole
/// file, so two concurrent writers could otherwise lose one another's entry).
static SAVE_LOCK: Mutex<()> = Mutex::new(());

/// Chart windows that closed on their own (user close, not app quit); the watchlist
/// drains the queue to drop their stale `WindowHandle`s. Cross-app by design: the
/// chart window's close hook cannot reach the watchlist's state directly.
/// Reads a state file. `None` when it does not exist yet (first launch); a file that
/// exists but cannot be read or parsed falls back to an empty state with the reason on
/// stderr, so a corrupt file never blocks the app from starting. Pre-workspace files
/// (a flat document) migrate into a single [`DEFAULT_WORKSPACE`] workspace.
fn load_at(path: &Path) -> Option<SavedState> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let state = match serde_yaml::from_str::<serde_yaml::Value>(&text) {
                Ok(value) if value.get("workspaces").is_some() => {
                    serde_yaml::from_value::<SavedState>(value).unwrap_or_else(|error| {
                        eprintln!(
                            "rustytrade: ignoring unreadable state file {}: {error}",
                            path.display()
                        );
                        SavedState::default()
                    })
                }
                Ok(legacy) => {
                    // A pre-workspace file: the flat fields become the Default workspace.
                    match serde_yaml::from_value::<Workspace>(legacy) {
                        Ok(workspace) => SavedState {
                            active: DEFAULT_WORKSPACE.to_string(),
                            workspaces: BTreeMap::from([(
                                DEFAULT_WORKSPACE.to_string(),
                                workspace,
                            )]),
                        },
                        Err(error) => {
                            eprintln!(
                                "rustytrade: ignoring unreadable state file {}: {error}",
                                path.display()
                            );
                            SavedState::default()
                        }
                    }
                }
                Err(error) => {
                    eprintln!(
                        "rustytrade: ignoring unreadable state file {}: {error}",
                        path.display()
                    );
                    SavedState::default()
                }
            };
            Some(state)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            eprintln!(
                "rustytrade: ignoring unreadable state file {}: {error}",
                path.display()
            );
            Some(SavedState::default())
        }
    }
}

/// Reads the state file. `None` when it does not exist yet.
pub fn load() -> Option<SavedState> {
    load_at(&path())
}

/// Rewrites a state file with `state`.
fn save_to(path: &Path, state: &SavedState) -> Result<(), String> {
    let text = serde_yaml::to_string(state).map_err(|e| format!("serialize state: {e}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    std::fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Loads, mutates and rewrites the **active workspace** of a state file under the
/// save lock (each save rewrites the whole file).
fn modify_on(path: &Path, f: impl FnOnce(&mut Workspace)) -> Result<(), String> {
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = load_at(path).unwrap_or_default();
    let active = state.active.clone();
    let workspace = state.workspaces.entry(active).or_default();
    f(workspace);
    save_to(path, &state)
}

/// Reads the state file as `(active name, its panels)`. `None` when no file exists.
pub fn load_active() -> Option<(String, Workspace)> {
    load_active_at(&path())
}

/// The load-only body of [`load_active`], split out for unit tests.
fn load_active_at(path: &Path) -> Option<(String, Workspace)> {
    load_at(path).map(|state| {
        let active = state.active.clone();
        (active, state.active_workspace().clone())
    })
}

/// The saved workspace names, sorted (for the app menu's listing).
pub fn workspace_names() -> Vec<String> {
    workspace_names_at(&path())
}

/// The load-only body of [`workspace_names`], split out for unit tests.
fn workspace_names_at(path: &Path) -> Vec<String> {
    load_at(path)
        .map(|state| state.workspaces.into_keys().collect())
        .unwrap_or_default()
}

/// Reads one workspace's panels by name (the active one is not required).
pub fn workspace(name: &str) -> Option<Workspace> {
    load().and_then(|state| state.workspaces.get(name).cloned())
}

/// Inserts or replaces a workspace's panels.
pub fn upsert_workspace(name: &str, workspace: Workspace) -> Result<(), String> {
    upsert_workspace_at(&path(), name, workspace)
}

/// The load-modify-write body of [`upsert_workspace`], split out for unit tests.
fn upsert_workspace_at(path: &Path, name: &str, workspace: Workspace) -> Result<(), String> {
    modify_state_on(path, |state| {
        state.workspaces.insert(name.to_string(), workspace);
    })
}

/// Makes `name` the active workspace.
pub fn set_active_workspace(name: &str) -> Result<(), String> {
    set_active_workspace_at(&path(), name)
}

/// The load-modify-write body of [`set_active_workspace`], split out for unit tests.
fn set_active_workspace_at(path: &Path, name: &str) -> Result<(), String> {
    modify_state_on(path, |state| state.active = name.to_string())
}

/// Removes a workspace (never the active one).
pub fn delete_workspace(name: &str) -> Result<(), String> {
    delete_workspace_at(&path(), name)
}

/// The load-modify-write body of [`delete_workspace`], split out for unit tests.
fn delete_workspace_at(path: &Path, name: &str) -> Result<(), String> {
    modify_state_on(path, |state| {
        if state.active != name {
            state.workspaces.remove(name);
        }
    })
}

/// Loads, mutates and rewrites a whole state file under the save lock (workspace
/// management, as opposed to [`modify_on`]'s active-workspace panel edits).
fn modify_state_on(path: &Path, f: impl FnOnce(&mut SavedState)) -> Result<(), String> {
    let _guard = SAVE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = load_at(path).unwrap_or_default();
    f(&mut state);
    save_to(path, &state)
}

/// Replaces the saved watchlist.
pub fn set_watchlist(symbols: &[String]) -> Result<(), String> {
    modify_on(&path(), |state| state.watchlist = symbols.to_vec())
}

/// Saves the watchlist window's geometry.
pub fn set_watchlist_window(window: WindowBox) -> Result<(), String> {
    modify_on(&path(), |state| state.watchlist_window = Some(window))
}

/// Inserts or updates a chart window's entry: `window` (`None` keeps the saved
/// geometry, e.g. for a range-only change), the picker index, custom window and the
/// overlaid analyses.
pub fn upsert_chart(
    symbol: &str,
    window: Option<WindowBox>,
    range_index: usize,
    custom: Option<crate::provider::Range>,
    analysis: crate::chart::AnalysisToggles,
) -> Result<(), String> {
    modify_on(&path(), |state| {
        upsert_chart_on(state, symbol, window, range_index, custom, analysis);
    })
}

/// The load-modify-write body of [`upsert_chart`], split out for unit tests.
fn upsert_chart_on(
    state: &mut Workspace,
    symbol: &str,
    window: Option<WindowBox>,
    range_index: usize,
    custom: Option<crate::provider::Range>,
    analysis: crate::chart::AnalysisToggles,
) {
    match state.charts.iter_mut().find(|chart| chart.symbol == symbol) {
        Some(chart) => {
            if let Some(window) = window {
                chart.window = window;
            }
            chart.range_index = Some(range_index);
            chart.custom = custom;
            chart.analysis = Some(analysis);
        }
        None => state.charts.push(SavedChart {
            symbol: symbol.to_string(),
            window: window.unwrap_or_default(),
            range_index: Some(range_index),
            custom,
            analysis: Some(analysis),
        }),
    }
}

/// Removes a chart window's entry (the window was closed by the user).
pub fn remove_chart(symbol: &str) -> Result<(), String> {
    modify_on(&path(), |state| {
        state.charts.retain(|chart| chart.symbol != symbol)
    })
}

/// Replaces the saved open-list set (descriptor paths, in tab order).
pub fn set_open_lists(paths: &[String]) -> Result<(), String> {
    set_open_lists_at(&path(), paths)
}

/// Saves a secondary panel's pane-area ratios.
pub fn set_quote_pane_ratios(id: &str, ratios: [f32; 2]) -> Result<(), String> {
    modify_on(&path(), |workspace| {
        if let Some(panel) = workspace.quotes.iter_mut().find(|panel| panel.id == id) {
            panel.pane_ratios = Some(ratios);
        }
    })
}

/// Saves the primary panel's pane-area ratios.
pub fn set_pane_ratios(ratios: [f32; 2]) -> Result<(), String> {
    set_pane_ratios_at(&path(), ratios)
}

/// The load-modify-write body of [`set_pane_ratios`], split out for unit tests.
fn set_pane_ratios_at(path: &Path, ratios: [f32; 2]) -> Result<(), String> {
    modify_on(path, |workspace| {
        workspace.pane_ratios = Some(ratios);
    })
}

/// Saves the built-in watchlist's display name.
pub fn set_watchlist_name(name: &str) -> Result<(), String> {
    set_watchlist_name_at(&path(), name)
}

/// The load-modify-write body of [`set_watchlist_name`], split out for unit tests.
fn set_watchlist_name_at(path: &Path, name: &str) -> Result<(), String> {
    modify_on(path, |workspace| {
        workspace.watchlist_name = Some(name.to_string());
    })
}

/// The load-modify-write body of [`set_open_lists`], split out for unit tests.
fn set_open_lists_at(path: &Path, paths: &[String]) -> Result<(), String> {
    modify_on(path, |state| {
        state.sheets = paths
            .iter()
            .map(|path| SavedSheet { path: path.clone() })
            .collect();
    })
}

/// Inserts or updates one secondary Market Watch panel's entry (by panel id).
pub fn upsert_quote_panel(id: &str, window: WindowBox, lists: Vec<String>) -> Result<(), String> {
    modify_on(&path(), |workspace| {
        match workspace.quotes.iter_mut().find(|panel| panel.id == id) {
            Some(panel) => {
                if !window.is_unset() {
                    panel.window = window;
                }
                panel.lists = lists;
            }
            None => workspace.quotes.push(SavedQuote {
                id: id.to_string(),
                window,
                lists,
                pane_ratios: None,
            }),
        }
    })
}

/// Replaces one secondary panel's open-list set (its geometry is untouched).
pub fn set_quote_lists(id: &str, lists: Vec<String>) -> Result<(), String> {
    modify_on(&path(), |workspace| {
        if let Some(panel) = workspace.quotes.iter_mut().find(|panel| panel.id == id) {
            panel.lists = lists;
        }
    })
}

/// Removes a secondary panel's entry (its window was closed).
pub fn remove_quote_panel(id: &str) -> Result<(), String> {
    modify_on(&path(), |workspace| {
        workspace.quotes.retain(|panel| panel.id != id);
    })
}

/// Reads one secondary panel's saved entry.
pub fn quote_panel(id: &str) -> Option<SavedQuote> {
    load_active().and_then(|(_, workspace)| {
        workspace
            .quotes
            .iter()
            .find(|panel| panel.id == id)
            .cloned()
    })
}

/// Inserts or updates a news window's entry.
pub fn upsert_news(symbol: &str, window: WindowBox) -> Result<(), String> {
    modify_on(&path(), |state| {
        match state.news.iter_mut().find(|news| news.symbol == symbol) {
            Some(news) => news.window = window,
            None => state.news.push(SavedNews {
                symbol: symbol.to_string(),
                window,
                range_index: None,
                custom: None,
                analysis: None,
            }),
        }
    })
}

/// Removes a news window's entry (the window was closed by the user).
pub fn remove_news(symbol: &str) -> Result<(), String> {
    modify_on(&path(), |state| {
        state.news.retain(|news| news.symbol != symbol)
    })
}

#[cfg(test)]
#[cfg(test)]
mod tests {
    use super::*;

    /// A unique temp file per call (tests may run in parallel; each gets its own path).
    fn temp_path(name: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "rustytrade-test-{}-{n}-{name}.yaml",
            std::process::id()
        ))
    }

    fn box_at(x: i32, y: i32) -> WindowBox {
        WindowBox {
            position: Some([x, y]),
            size: [960, 600],
            scale: 2.0,
            maximized: false,
        }
    }

    #[test]
    fn missing_file_loads_as_none() {
        assert_eq!(load_at(&temp_path("missing")), None);
    }

    #[test]
    fn round_trips_through_yaml() {
        let path = temp_path("round-trip");
        let state = SavedState {
            active: "Swing".into(),
            workspaces: BTreeMap::from([(
                "Swing".into(),
                Workspace {
                    watchlist: vec!["AAPL".into(), "^FCHI".into()],
                    watchlist_window: Some(box_at(10, 20)),
                    watchlist_name: Some("Long-term".into()),
                    pane_ratios: Some([0.4, 0.7]),
                    charts: vec![SavedChart {
                        symbol: "MSFT".into(),
                        window: box_at(30, 40),
                        range_index: Some(2),
                        custom: None,
                        analysis: None,
                    }],
                    sheets: vec![SavedSheet {
                        path: "/tmp/crypto.yaml".into(),
                    }],
                    news: vec![SavedNews {
                        symbol: "AAPL".into(),
                        window: box_at(70, 80),
                        range_index: None,
                        custom: None,
                        analysis: None,
                    }],
                    quotes: vec![SavedQuote {
                        id: "watch-2".into(),
                        window: box_at(90, 100),
                        lists: vec!["/tmp/extra.yaml".into()],
                        pane_ratios: Some([0.5, 0.5]),
                    }],
                },
            )]),
        };
        save_to(&path, &state).expect("save");
        let loaded = load_at(&path).expect("the file exists");
        assert_eq!(loaded, state);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn an_empty_state_serializes_to_an_empty_document() {
        let path = temp_path("empty");
        save_to(&path, &SavedState::default()).expect("save");
        let loaded = load_at(&path).expect("the file exists");
        assert_eq!(loaded, SavedState::default());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_corrupt_file_falls_back_to_an_empty_state() {
        let path = temp_path("corrupt");
        std::fs::write(&path, "\twatchlist: [not: valid").expect("write junk");
        assert_eq!(load_at(&path), Some(SavedState::default()));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_legacy_flat_file_migrates_into_the_default_workspace() {
        // Written by a pre-workspace version: a flat document without `workspaces`.
        let path = temp_path("legacy");
        std::fs::write(
            &path,
            "watchlist:\n  - TSLA\ncharts:\n  - symbol: MSFT\n    size: [960, 600]\n    scale: 1.0\n",
        )
        .expect("write legacy state");
        let loaded = load_at(&path).expect("the file exists");
        assert_eq!(loaded.active, DEFAULT_WORKSPACE);
        let workspace = loaded.active_workspace();
        assert_eq!(workspace.watchlist, vec!["TSLA".to_string()]);
        assert_eq!(workspace.charts[0].symbol, "MSFT");
        // Saved back, the migrated shape persists.
        save_to(&path, &loaded).expect("save");
        let reloaded = load_at(&path).expect("the file exists");
        assert_eq!(reloaded, loaded);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn panel_edits_land_in_the_active_workspace() {
        let path = temp_path("active-edits");
        modify_state_on(&path, |state| {
            state.active = "Swing".into();
            state.workspaces.insert("Day".into(), Workspace::default());
        })
        .expect("seed");
        modify_on(&path, |workspace| {
            workspace.watchlist = vec!["AAPL".into()];
        })
        .expect("save");
        let state = load_at(&path).expect("the file exists");
        assert_eq!(
            state.workspaces["Swing"].watchlist,
            vec!["AAPL".to_string()],
            "the active workspace received the edit"
        );
        assert!(
            state.workspaces["Day"].watchlist.is_empty(),
            "the other did not"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn workspaces_upsert_activate_delete_and_list() {
        let path = temp_path("workspaces");
        let workspace = Workspace {
            watchlist: vec!["MSFT".into()],
            ..Workspace::default()
        };
        upsert_workspace_at(&path, "Swing", workspace.clone()).expect("upsert");
        upsert_workspace_at(&path, "Day", Workspace::default()).expect("upsert");
        set_active_workspace_at(&path, "Swing").expect("activate");

        let state = load_at(&path).expect("the file exists");
        assert_eq!(state.active, "Swing");
        assert_eq!(state.active_workspace().watchlist, vec!["MSFT".to_string()]);
        assert_eq!(
            workspace_names_at(&path),
            vec![
                "Day".to_string(),
                "Default".to_string(),
                "Swing".to_string()
            ],
            "sorted, with the ever-present Default"
        );

        // Deleting the active workspace is a no-op; the other one goes.
        delete_workspace_at(&path, "Swing").expect("delete");
        assert_eq!(
            workspace_names_at(&path),
            vec![
                "Day".to_string(),
                "Default".to_string(),
                "Swing".to_string()
            ]
        );
        delete_workspace_at(&path, "Day").expect("delete");
        assert_eq!(
            workspace_names_at(&path),
            vec!["Default".to_string(), "Swing".to_string()]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn upsert_adds_then_updates_and_remove_drops() {
        let path = temp_path("upsert");
        modify_on(&path, |workspace| {
            workspace.charts.push(SavedChart {
                symbol: "AAPL".into(),
                window: box_at(1, 2),
                range_index: None,
                custom: None,
                analysis: None,
            })
        })
        .expect("insert");
        modify_on(&path, |workspace| {
            workspace.charts.push(SavedChart {
                symbol: "MSFT".into(),
                window: box_at(3, 4),
                range_index: None,
                custom: None,
                analysis: None,
            })
        })
        .expect("insert");
        modify_on(&path, |workspace| {
            if let Some(chart) = workspace.charts.iter_mut().find(|c| c.symbol == "AAPL") {
                chart.window = WindowBox::default();
            }
        })
        .expect("update");

        let state = load_at(&path).expect("the file exists");
        let charts = &state.active_workspace().charts;
        assert_eq!(charts.len(), 2);
        assert_eq!(
            charts.iter().find(|c| c.symbol == "AAPL").map(|c| c.window),
            Some(WindowBox::default()),
            "the update replaced the geometry"
        );

        modify_on(&path, |workspace| {
            workspace.charts.retain(|chart| chart.symbol != "AAPL")
        })
        .expect("remove");
        let state = load_at(&path).expect("the file exists");
        assert_eq!(
            state
                .active_workspace()
                .charts
                .iter()
                .map(|c| c.symbol.as_str())
                .collect::<Vec<_>>(),
            vec!["MSFT"]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn watchlist_and_window_save_together() {
        let path = temp_path("watchlist");
        modify_on(&path, |workspace| workspace.watchlist = vec!["TSLA".into()]).expect("save");
        modify_on(&path, |workspace| {
            workspace.watchlist_window = Some(box_at(5, 6))
        })
        .expect("save");
        let workspace = load_active_at(&path).expect("the file exists").1;
        assert_eq!(workspace.watchlist, vec!["TSLA".to_string()]);
        assert_eq!(workspace.watchlist_window, Some(box_at(5, 6)));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn open_lists_replace_as_a_set() {
        let path = temp_path("open-lists");
        set_open_lists_at(&path, &["/tmp/a.yaml".into()]).expect("save");
        set_open_lists_at(&path, &["/tmp/b.yaml".into(), "/tmp/c.yaml".into()]).expect("save");
        let workspace = load_active_at(&path).expect("the file exists").1;
        assert_eq!(
            workspace
                .sheets
                .iter()
                .map(|s| s.path.as_str())
                .collect::<Vec<_>>(),
            vec!["/tmp/b.yaml", "/tmp/c.yaml"],
            "the latest set wins, in order"
        );
        set_open_lists_at(&path, &[]).expect("save");
        let workspace = load_active_at(&path).expect("the file exists").1;
        assert!(
            workspace.sheets.is_empty(),
            "closing every list saves nothing"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn old_state_files_with_sheet_geometry_still_load() {
        // Written by an older version: sheet entries carried a flattened window box.
        let path = temp_path("old-sheets");
        std::fs::write(
            &path,
            "sheets:\n  - path: /tmp/a.yaml\n    size: [960, 600]\n    scale: 1.0\n",
        )
        .expect("write old state");
        let workspace = load_active_at(&path).expect("the file exists").1;
        assert_eq!(
            workspace
                .sheets
                .iter()
                .map(|s| s.path.as_str())
                .collect::<Vec<_>>(),
            vec!["/tmp/a.yaml"],
            "the path survives; the geometry is dropped"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn window_boxes_convert_to_and_from_placements() {
        let placement = WindowPlacement {
            position: (100, 200),
            content_position: (108, 208),
            content_size: (1920, 1080),
            scale: 1.5,
            maximized: true,
            ..WindowPlacement::default()
        };
        let window = WindowBox::from_placement(&placement);
        assert_eq!(window.position, Some([100, 200]));
        assert_eq!(window.size, [1920, 1080]);
        assert_eq!(window.scale, 1.5);
        assert!(window.maximized);

        let restored = window.as_placement();
        assert_eq!(restored.position, (100, 200));
        assert_eq!(restored.content_size, (1920, 1080));
        assert_eq!(restored.scale, 1.5);
        assert!(restored.maximized);
        assert!(!restored.full_screen);
    }

    #[test]
    fn a_non_positive_scale_is_normalized_to_one() {
        let window = WindowBox {
            scale: 0.0,
            ..WindowBox::default()
        };
        assert_eq!(window.as_placement().scale, 1.0);
    }

    #[test]
    fn geometry_merges_size_and_keeps_position() {
        // A box with a position keeps it (X11/macOS path).
        let merged = box_at(10, 20).with_geometry([1920, 1080], 1.25, true);
        assert_eq!(merged.position, Some([10, 20]));
        assert_eq!(merged.size, [1920, 1080]);
        assert_eq!(merged.scale, 1.25);
        assert!(merged.maximized);
        // A position-less box (Wayland) gains the size only.
        let merged = WindowBox::default().with_geometry([1920, 1080], 1.25, true);
        assert_eq!(merged.position, None);
        assert_eq!(merged.size, [1920, 1080]);
    }

    #[test]
    fn is_unset_distinguishes_never_reported_windows() {
        assert!(WindowBox::default().is_unset());
        assert!(!box_at(1, 2).is_unset());
        assert!(
            !WindowBox {
                position: None,
                size: [800, 600],
                ..WindowBox::default()
            }
            .is_unset()
        );
    }

    #[test]
    fn load_is_fast_for_a_realistic_file() {
        let path = temp_path("bench");
        let state = SavedState {
            workspaces: BTreeMap::from([(
                DEFAULT_WORKSPACE.to_string(),
                Workspace {
                    watchlist: (0..8).map(|i| format!("SYM{i}")).collect(),
                    watchlist_window: Some(box_at(10, 20)),
                    charts: (0..3)
                        .map(|i| SavedChart {
                            symbol: format!("S{i}"),
                            window: box_at(1, 2),
                            range_index: None,
                            custom: None,
                            analysis: None,
                        })
                        .collect(),
                    ..Workspace::default()
                },
            )]),
            ..SavedState::default()
        };
        save_to(&path, &state).expect("save");
        let start = std::time::Instant::now();
        let _ = load_at(&path);
        let elapsed = start.elapsed();
        let _ = std::fs::remove_file(&path);
        assert!(elapsed.as_millis() < 10, "load took {elapsed:?}");
    }

    #[test]
    fn chart_range_updates_keep_the_geometry_and_round_trip() {
        let mut workspace = Workspace::default();
        upsert_chart_on(
            &mut workspace,
            "MSFT",
            Some(box_at(30, 40)),
            0,
            None,
            crate::chart::AnalysisToggles::default(),
        );
        // A range-only change (window `None`) keeps the saved geometry.
        let custom = crate::provider::Range::Custom {
            from_days: 20_454,
            to_days: 20_458,
        };
        upsert_chart_on(
            &mut workspace,
            "MSFT",
            None,
            7,
            Some(custom.clone()),
            crate::chart::AnalysisToggles::default(),
        );
        let chart = &workspace.charts[0];
        assert_eq!(chart.window, box_at(30, 40));
        assert_eq!(chart.range_index, Some(7));
        assert_eq!(chart.custom, Some(custom.clone()));

        // The picker state survives a save/load round trip.
        let path = temp_path("chart-range");
        save_to(
            &path,
            &SavedState {
                workspaces: BTreeMap::from([(DEFAULT_WORKSPACE.to_string(), workspace)]),
                ..SavedState::default()
            },
        )
        .expect("save");
        let loaded = load_active_at(&path).expect("the file exists").1;
        assert_eq!(loaded.charts[0].custom, Some(custom));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn state_files_without_ranges_still_load() {
        // Written by an older version: no `range_index`/`custom` keys.
        let path = temp_path("old-charts");
        std::fs::write(
            &path,
            "charts:\n  - symbol: MSFT\n    size: [960, 600]\n    scale: 1.0\n",
        )
        .expect("write old state");
        let workspace = load_active_at(&path).expect("the file exists").1;
        assert_eq!(workspace.charts[0].symbol, "MSFT");
        assert_eq!(workspace.charts[0].range_index, None, "defaults to 1D");
        assert_eq!(workspace.charts[0].custom, None);
        assert_eq!(workspace.charts[0].analysis, None, "default overlays");
        let _ = std::fs::remove_file(&path);
    }
}
