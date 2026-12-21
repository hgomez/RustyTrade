//! Persistence of the watchlist and open chart windows to a YAML state file.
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

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rune::WindowPlacement;
use serde::{Deserialize, Serialize};

/// Serializes a value to a YAML document; `serde-saphyr` exposes writers rather
/// than a `to_string` entry point, so the document is written into a `String`.
fn to_yaml_string<T: Serialize>(value: &T) -> Result<String, String> {
    let mut text = String::new();
    serde_saphyr::to_fmt_writer(&mut text, value).map_err(|e| e.to_string())?;
    Ok(text)
}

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
}

/// One open news window: its symbol and saved geometry (same shape as a chart entry).
pub type SavedNews = SavedChart;

/// One open quote-sheet window: its descriptor file and saved geometry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedSheet {
    pub path: String,
    #[serde(flatten)]
    pub window: WindowBox,
}

/// The whole persisted application state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedState {
    /// Watched symbols, in saved order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watchlist: Vec<String>,
    /// The watchlist window's geometry, once the platform reported a placement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watchlist_window: Option<WindowBox>,
    /// Chart windows that were open.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub charts: Vec<SavedChart>,
    /// Quote-sheet windows that were open (descriptor files).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sheets: Vec<SavedSheet>,
    /// News windows that were open.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub news: Vec<SavedNews>,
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
static CLOSED_CHARTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Quote-sheet windows that closed on their own; same cross-app pattern, keyed by
/// descriptor path.
static CLOSED_SHEETS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Reads a state file. `None` when it does not exist yet (first launch); a file that
/// exists but cannot be read or parsed falls back to an empty state with the reason on
/// stderr, so a corrupt file never blocks the app from starting.
fn load_at(path: &Path) -> Option<SavedState> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let state = match serde_saphyr::from_str::<SavedState>(&text) {
                Ok(state) => state,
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
    let text = to_yaml_string(state).map_err(|e| format!("serialize state: {e}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    std::fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

/// Loads, mutates and rewrites a state file under the save lock.
fn modify_on(path: &Path, f: impl FnOnce(&mut SavedState)) -> Result<(), String> {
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

/// Inserts or updates a chart window's entry.
/// Inserts or updates a chart window's entry: `window` (`None` keeps the saved
/// geometry, e.g. for a range-only change), the picker index and custom window.
pub fn upsert_chart(
    symbol: &str,
    window: Option<WindowBox>,
    range_index: usize,
    custom: Option<crate::provider::Range>,
) -> Result<(), String> {
    modify_on(&path(), |state| {
        upsert_chart_on(state, symbol, window, range_index, custom);
    })
}

/// The load-modify-write body of [`upsert_chart`], split out for unit tests.
fn upsert_chart_on(
    state: &mut SavedState,
    symbol: &str,
    window: Option<WindowBox>,
    range_index: usize,
    custom: Option<crate::provider::Range>,
) {
    match state.charts.iter_mut().find(|chart| chart.symbol == symbol) {
        Some(chart) => {
            if let Some(window) = window {
                chart.window = window;
            }
            chart.range_index = Some(range_index);
            chart.custom = custom;
        }
        None => state.charts.push(SavedChart {
            symbol: symbol.to_string(),
            window: window.unwrap_or_default(),
            range_index: Some(range_index),
            custom,
        }),
    }
}

/// Removes a chart window's entry (the window was closed by the user).
pub fn remove_chart(symbol: &str) -> Result<(), String> {
    modify_on(&path(), |state| {
        state.charts.retain(|chart| chart.symbol != symbol)
    })
}

/// Inserts or updates a quote-sheet window's entry.
pub fn upsert_sheet(sheet_path: &str, window: WindowBox) -> Result<(), String> {
    modify_on(&path(), |state| {
        match state
            .sheets
            .iter_mut()
            .find(|sheet| sheet.path == sheet_path)
        {
            Some(sheet) => sheet.window = window,
            None => state.sheets.push(SavedSheet {
                path: sheet_path.to_string(),
                window,
            }),
        }
    })
}

/// Removes a quote-sheet window's entry (the window was closed by the user).
pub fn remove_sheet(sheet_path: &str) -> Result<(), String> {
    modify_on(&path(), |state| {
        state.sheets.retain(|sheet| sheet.path != sheet_path)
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

/// The saved geometry of one news window, if it has one.
pub fn news_window(symbol: &str) -> Option<WindowBox> {
    load().and_then(|state| {
        state
            .news
            .iter()
            .find(|news| news.symbol == symbol)
            .map(|news| news.window)
    })
}

/// The saved geometry of one quote-sheet window, if it has one.
pub fn sheet_window(path: &str) -> Option<WindowBox> {
    load().and_then(|state| {
        state
            .sheets
            .iter()
            .find(|sheet| sheet.path == path)
            .map(|sheet| sheet.window)
    })
}

/// Records that a quote-sheet window closed on its own (not as part of an app quit).
pub fn note_sheet_closed(path: &str) {
    let mut closed = CLOSED_SHEETS.lock().unwrap_or_else(|e| e.into_inner());
    if !closed.iter().any(|p| p == path) {
        closed.push(path.to_string());
    }
}

/// Takes the descriptor paths of quote-sheet windows closed since the last call.
pub fn take_closed_sheets() -> Vec<String> {
    std::mem::take(&mut *CLOSED_SHEETS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Records that a chart window closed on its own (not as part of an app quit).
pub fn note_chart_closed(symbol: &str) {
    let mut closed = CLOSED_CHARTS.lock().unwrap_or_else(|e| e.into_inner());
    if !closed.iter().any(|s| s == symbol) {
        closed.push(symbol.to_string());
    }
}

/// Takes the symbols of chart windows closed since the last call.
pub fn take_closed_charts() -> Vec<String> {
    std::mem::take(&mut *CLOSED_CHARTS.lock().unwrap_or_else(|e| e.into_inner()))
}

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
            watchlist: vec!["AAPL".into(), "^FCHI".into()],
            watchlist_window: Some(box_at(10, 20)),
            charts: vec![SavedChart {
                symbol: "MSFT".into(),
                window: box_at(30, 40),
                range_index: Some(2),
                custom: None,
            }],
            sheets: vec![SavedSheet {
                path: "/tmp/crypto.yaml".into(),
                window: box_at(50, 60),
            }],
            news: vec![SavedNews {
                symbol: "AAPL".into(),
                window: box_at(70, 80),
                range_index: None,
                custom: None,
            }],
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
    fn upsert_adds_then_updates_and_remove_drops() {
        let path = temp_path("upsert");
        modify_on(&path, |state| {
            state.charts.push(SavedChart {
                symbol: "AAPL".into(),
                window: box_at(1, 2),
                range_index: None,
                custom: None,
            })
        })
        .expect("insert");
        modify_on(&path, |state| {
            state.charts.push(SavedChart {
                symbol: "MSFT".into(),
                window: box_at(3, 4),
                range_index: None,
                custom: None,
            })
        })
        .expect("insert");
        modify_on(&path, |state| {
            if let Some(chart) = state.charts.iter_mut().find(|c| c.symbol == "AAPL") {
                chart.window = WindowBox::default();
            }
        })
        .expect("update");

        let state = load_at(&path).expect("the file exists");
        assert_eq!(state.charts.len(), 2);
        assert_eq!(
            state
                .charts
                .iter()
                .find(|c| c.symbol == "AAPL")
                .map(|c| c.window),
            Some(WindowBox::default()),
            "the update replaced the geometry"
        );

        modify_on(&path, |state| {
            state.charts.retain(|chart| chart.symbol != "AAPL")
        })
        .expect("remove");
        let state = load_at(&path).expect("the file exists");
        assert_eq!(
            state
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
        modify_on(&path, |state| state.watchlist = vec!["TSLA".into()]).expect("save");
        modify_on(&path, |state| state.watchlist_window = Some(box_at(5, 6))).expect("save");
        let state = load_at(&path).expect("the file exists");
        assert_eq!(state.watchlist, vec!["TSLA".to_string()]);
        assert_eq!(state.watchlist_window, Some(box_at(5, 6)));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn sheet_entries_upsert_remove_and_report_geometry() {
        let path = temp_path("sheets");
        modify_on(&path, |state| {
            state.sheets.push(SavedSheet {
                path: "/tmp/a.yaml".into(),
                window: box_at(1, 2),
            })
        })
        .expect("insert");
        modify_on(&path, |state| {
            state.sheets.push(SavedSheet {
                path: "/tmp/b.yaml".into(),
                window: WindowBox::default(),
            })
        })
        .expect("insert");
        modify_on(&path, |state| {
            if let Some(sheet) = state.sheets.iter_mut().find(|s| s.path == "/tmp/a.yaml") {
                sheet.window = box_at(3, 4);
            }
        })
        .expect("update");

        let state = load_at(&path).expect("the file exists");
        assert_eq!(state.sheets.len(), 2);
        assert_eq!(
            state
                .sheets
                .iter()
                .find(|s| s.path == "/tmp/a.yaml")
                .map(|s| s.window),
            Some(box_at(3, 4)),
            "the update replaced the geometry"
        );

        modify_on(&path, |state| {
            state.sheets.retain(|sheet| sheet.path != "/tmp/a.yaml")
        })
        .expect("remove");
        let state = load_at(&path).expect("the file exists");
        assert_eq!(
            state
                .sheets
                .iter()
                .map(|s| s.path.as_str())
                .collect::<Vec<_>>(),
            vec!["/tmp/b.yaml"]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn closed_sheet_notes_dedupe_and_drain() {
        note_sheet_closed("/tmp/a.yaml");
        note_sheet_closed("/tmp/a.yaml");
        note_sheet_closed("/tmp/b.yaml");
        let drained = take_closed_sheets();
        assert_eq!(
            drained,
            vec!["/tmp/a.yaml".to_string(), "/tmp/b.yaml".to_string()]
        );
        assert!(take_closed_sheets().is_empty(), "drained once");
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
            watchlist: (0..8).map(|i| format!("SYM{i}")).collect(),
            watchlist_window: Some(box_at(10, 20)),
            charts: (0..3)
                .map(|i| SavedChart {
                    symbol: format!("S{i}"),
                    window: box_at(1, 2),
                    range_index: None,
                    custom: None,
                })
                .collect(),
            sheets: vec![],
            news: vec![],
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
        let mut state = SavedState::default();
        upsert_chart_on(&mut state, "MSFT", Some(box_at(30, 40)), 0, None);
        // A range-only change (window `None`) keeps the saved geometry.
        let custom = crate::provider::Range::Custom {
            from_days: 20_454,
            to_days: 20_458,
        };
        upsert_chart_on(&mut state, "MSFT", None, 7, Some(custom.clone()));
        let chart = &state.charts[0];
        assert_eq!(chart.window, box_at(30, 40));
        assert_eq!(chart.range_index, Some(7));
        assert_eq!(chart.custom, Some(custom.clone()));

        // The picker state survives a save/load round trip.
        let path = temp_path("chart-range");
        save_to(&path, &state).expect("save");
        let loaded = load_at(&path).expect("the file exists");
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
        let loaded = load_at(&path).expect("the file exists");
        assert_eq!(loaded.charts[0].symbol, "MSFT");
        assert_eq!(loaded.charts[0].range_index, None, "defaults to 1D");
        assert_eq!(loaded.charts[0].custom, None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn closed_chart_notes_dedupe_and_drain() {
        note_chart_closed("AAPL");
        note_chart_closed("AAPL");
        note_chart_closed("MSFT");
        let drained = take_closed_charts();
        assert_eq!(drained, vec!["AAPL".to_string(), "MSFT".to_string()]);
        assert!(take_closed_charts().is_empty(), "drained once");
    }
}
