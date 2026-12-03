//! The chart window: an independent Rune window with a close-price line chart.
//!
//! The window starts hidden (`WindowOptions { visible: false }`); clicking a quote in the
//! watchlist calls [`ChartState::open_symbol`] through the chart app's handle and shows the
//! window. The chart is one `canvas(Shape)` (line + area fill) with a Yahoo-style crosshair:
//! pointer moves snap to the nearest candle, hairlines and a dot mark the point, and the
//! header readout shows the price and date under the cursor.

use std::time::{Duration, Instant};

use rune::tok::type_;
use rune::{
    App, AppSpec, Color, Cx, Drag, El, Icon, Key, KeyEvent, LineCap, Path, Phase, PointerButton,
    Shape, TextEdit, Transition, Tx, WindowGeometry, WindowPlacement, canvas, col, el, memo, row,
    text, text_input,
};
use rune_kit::{
    Button, ButtonVariant, Kit, Menu, MenuItem, Placement, RollingText, SegmentedControl, root,
};

use std::rc::Rc;

use crate::analysis;
use crate::config::{ChartLine, YAxisSide};
use crate::persist;
use crate::provider::{self, Range};
use crate::theme;
use crate::time;

/// A drag selection in progress: candle indices under the press anchor and the
/// pointer's current position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DragSelect {
    pub anchor: usize,
    pub current: usize,
}

/// The line-chart glyph shown at the start of each watchlist and quote-sheet row;
/// pressing it opens the symbol's chart window (stroke-only SVG in the house icon
/// style, like `NEWS_ICON`).
pub static CHART_ICON: Icon = Icon {
    name: "chart-line",
    view: 24.0,
    body: r#"<path d="M3 3v16a2 2 0 0 0 2 2h16" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/><path d="m7 13 3-3 4 4 5-6" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Routes an interaction to the pane's state inside the host window's state. A
/// pane closed mid-interaction routes into the host's fallback state, whose
/// handlers are harmless.
pub type ChartProject<S> = std::rc::Rc<dyn Fn(&mut S) -> &mut ChartState>;

/// Lands background fetch results on the UI thread (the host routes `apply` to
/// the pane's state for `symbol`).
pub trait ChartHost: Send + Sync + 'static {
    fn land(&self, symbol: &str, apply: Box<dyn FnOnce(&mut ChartState) + Send>);
}

/// Lands fetch results into the standalone chart window's own state (`--chart`).
#[derive(Clone)]
struct SelfHost(rune::AppHandle<ChartState>);

impl ChartHost for SelfHost {
    fn land(&self, symbol: &str, apply: Box<dyn FnOnce(&mut ChartState) + Send>) {
        let symbol = symbol.to_string();
        self.0.update(move |s: &mut ChartState, tx: &mut Tx| {
            if s.symbol == symbol {
                apply(s);
            }
            tx.instant();
        });
    }
}

/// Which price-action analyses a chart overlays. Each one toggles
/// independently; new analyses join as fields and gate their own UI, overlay
/// data and scale widening.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
pub struct AnalysisToggles {
    /// Horizontal support/resistance levels (clustered swing pivots).
    pub levels: bool,
    /// The linear-regression trend channel (mid line + rails).
    pub channel: bool,
    /// Candlestick pattern markers and the footer list.
    pub patterns: bool,
    /// Chart-pattern figures (double tops, triangles, flags, ...).
    pub chart_patterns: bool,
    /// Moving averages: SMA 20/50/200, EMA 12/26, golden/death crosses.
    pub moving_averages: bool,
    /// Bollinger bands (20, ±2 deviations).
    pub bollinger: bool,
    /// Ichimoku Kinko Hyo (cloud drawn over the data range only).
    pub ichimoku: bool,
    /// Volume histogram at the bottom of the plot (green up, red down).
    pub volumes: bool,
    /// Fibonacci retracement grid (38.2 %, 50 %, 61.8 %) over the dominant swing.
    pub fibonacci: bool,
    /// RSI (14) oscillator pane.
    pub rsi: bool,
    /// MACD (12, 26, 9) oscillator pane.
    pub macd: bool,
}

impl AnalysisToggles {
    /// Whether any analysis is active (the overlay is built at all).
    pub fn any(self) -> bool {
        self.levels
            || self.channel
            || self.patterns
            || self.chart_patterns
            || self.moving_averages
            || self.bollinger
            || self.ichimoku
            || self.volumes
            || self.fibonacci
            || self.rsi
            || self.macd
    }

    /// Whether the plot's scale must widen to the wick extremes (levels,
    /// channel rails, figure outlines, Fibonacci anchors and price overlays
    /// can sit outside the close range; pattern markers, the volume histogram
    /// and oscillator panes need no widening).
    pub fn widens_scale(self) -> bool {
        self.levels
            || self.channel
            || self.chart_patterns
            || self.moving_averages
            || self.bollinger
            || self.ichimoku
            || self.fibonacci
    }
}

/// Placement updates coalesce for this long before hitting the state file.
const PLACEMENT_DEBOUNCE: Duration = Duration::from_millis(500);

/// Logical view box the chart Shape is drawn in and stretched from.
const PLOT_W: f32 = 1000.0;
const PLOT_H: f32 = 400.0;
const PLOT_PAD: f32 = 12.0;

/// Horizontal gridlines (and Y labels), spread uniformly over the plot height.
const GRID_LINES: usize = 5;
/// Horizontal slices of the gradient area fill under the curve.
const AREA_BANDS: usize = 14;
/// Height of an oscillator pane (RSI, MACD) below the price plot.
const OSC_H: f32 = 96.0;
/// Height of the volume histogram band at the bottom of the plot, as a
/// fraction of the usable plot height.
const VOL_FRACTION: f32 = 0.2;

/// Labels of the range picker, in `RANGES` order plus the custom entry.
pub const RANGE_LABELS: [&str; 8] = ["1D", "5D", "1M", "6M", "YTD", "1Y", "5Y", "Custom"];

/// Preset ranges in picker order; index 7 is the custom entry.
pub const RANGES: [Range; 7] = [
    Range::Day1,
    Range::Day5,
    Range::Month1,
    Range::Month6,
    Range::Ytd,
    Range::Year1,
    Range::Year5,
];

#[derive(Debug, Clone, PartialEq)]
pub enum ChartStatus {
    Loading,
    Ready,
    Error(String),
}

/// State of the chart window (one independent app/window).
pub struct ChartState {
    /// Symbol currently plotted; empty shows the empty-state message.
    pub symbol: String,
    /// Index into `RANGE_LABELS`; 7 selects the custom range.
    pub range_index: usize,
    /// The custom window applied through *Apply* (used when `range_index == 7`).
    pub custom: Option<Range>,
    pub custom_from: TextEdit,
    pub custom_to: TextEdit,
    pub custom_error: Option<String>,
    pub candles: Vec<provider::Candle>,
    pub status: ChartStatus,
    /// Bumped on every fetch so late answers from a previous symbol/range are dropped.
    pub generation: u64,
    /// Candle index under the crosshair (`None` when the pointer is outside the plot).
    pub hover: Option<usize>,
    /// Which side of the plot the price axis sits on (from the config file).
    pub y_axis: YAxisSide,
    /// How the close-price line is drawn (from the config file).
    pub chart_line: ChartLine,
    /// Which price-action analyses are overlaid (all off: plain close line).
    pub analysis: AnalysisToggles,
    /// Whether the analysis pull-down menu is open.
    pub analysis_menu_open: bool,
    /// Drag selection in progress (`None` when the pointer is up).
    pub drag: Option<DragSelect>,
    /// The picker state saved when a drag selection applied; ESC restores it.
    pub saved_view: Option<(usize, Option<Range>)>,
    /// Whether this window saves to the state file (false for `--chart` debug runs
    /// and tests); gates the range saves too.
    persist_state: bool,
    /// Where fetch results land (the standalone window's own handle, or the
    /// host panel's routed implementation); `None` in headless runs.
    pub(crate) host: Option<std::sync::Arc<dyn ChartHost>>,
    /// Latest window placement, for the state file (`None` until reported; Wayland
    /// compositors never report one).
    pub window: Option<persist::WindowBox>,
    /// When the placement last changed (drives the save debounce).
    pub window_at: Option<Instant>,
    /// Set by `on_quit` so `on_close` keeps the state file's entry when the whole app
    /// quits (the window should reopen on the next launch).
    pub quitting: bool,
    /// Last state-file error, kept for the status readout.
    pub save_error: Option<String>,
}

impl ChartState {
    pub fn new(_host: Option<std::sync::Arc<dyn ChartHost>>) -> ChartState {
        ChartState {
            symbol: String::new(),
            range_index: 0,
            custom: None,
            custom_from: TextEdit::new(""),
            custom_to: TextEdit::new(""),
            custom_error: None,
            candles: Vec::new(),
            status: ChartStatus::Loading,
            generation: 0,
            hover: None,
            y_axis: YAxisSide::default(),
            chart_line: ChartLine::default(),
            analysis: AnalysisToggles::default(),
            analysis_menu_open: false,
            drag: None,
            saved_view: None,
            persist_state: false,
            host: None,
            window: None,
            window_at: None,
            quitting: false,
            save_error: None,
        }
    }

    /// The range currently selected and active for fetching.
    pub fn active_range(&self) -> Option<Range> {
        match self.range_index {
            i if i < RANGES.len() => Some(RANGES[i].clone()),
            _ => self.custom.clone(),
        }
    }

    /// Fetches the active range's series on a background thread.
    pub fn refresh(&mut self) {
        self.generation += 1;
        let Some(range) = self.active_range() else {
            return;
        };
        self.status = ChartStatus::Loading;

        let Some(host) = self.host.clone() else {
            return; // headless: the fetch is dropped (tests apply their own candles)
        };
        let generation = self.generation;
        let symbol = self.symbol.clone();
        std::thread::spawn(move || {
            let result = provider::provider().fetch_candles(&symbol, &range);
            let land_symbol = symbol.clone();
            host.land(
                &land_symbol,
                Box::new(move |s: &mut ChartState| {
                    if s.symbol != symbol || s.generation != generation {
                        return; // the symbol or range changed meanwhile
                    }
                    match result {
                        Ok(candles) => {
                            s.candles = candles;
                            s.hover = None;
                            s.status = ChartStatus::Ready;
                        }
                        Err(error) => s.status = ChartStatus::Error(error),
                    }
                }),
            );
        });
    }

    /// Reads the custom date fields, validates them and refetches.
    pub fn apply_custom_range(&mut self) {
        let Some(from) = time::parse_date(&self.custom_from.text) else {
            self.custom_error = Some("From must be YYYY-MM-DD".to_string());
            return;
        };
        let Some(to) = time::parse_date(&self.custom_to.text) else {
            self.custom_error = Some("To must be YYYY-MM-DD".to_string());
            return;
        };
        if from > to {
            self.custom_error = Some("From must not be after To".to_string());
            return;
        }
        self.custom_error = None;
        self.custom = Some(Range::Custom {
            from_days: from,
            to_days: to,
        });
        self.refresh();
        save_view(self);
    }
}

/// Persists the picker and analysis state after a range change or overlay toggle
/// (chart windows save their own view; the geometry stays untouched). Headless and
/// `--chart` runs never write.
fn save_view(s: &mut ChartState) {
    if !s.persist_state {
        return;
    }
    s.save_error =
        persist::upsert_chart(&s.symbol, None, s.range_index, s.custom.clone(), s.analysis).err();
}

/// Picker and analysis state restored from the state file (a fresh window opens on
/// 1D with the default overlays).
#[derive(Debug, Clone, Default)]
pub struct Restored {
    pub range_index: usize,
    pub custom: Option<Range>,
    pub analysis: Option<AnalysisToggles>,
}

/// Applies restored picker state to a chart state (pub(crate): the host panel
/// seeds fresh chart panes with the workspace's saved range and overlays).
pub(crate) fn restore_view(s: &mut ChartState, restored: Option<Restored>) {
    apply_restored(s, restored)
}

/// Applies a picker state restored from the state file to a fresh chart state:
/// the picker index, the applied custom window and its date fields, and the
/// overlaid analyses (absent in older files: the defaults).
fn apply_restored(s: &mut ChartState, restored: Option<Restored>) {
    let Some(restored) = restored else {
        return;
    };
    let Restored {
        range_index: index,
        custom,
        analysis,
    } = restored;
    s.range_index = index;
    if let Some(Range::Custom { from_days, to_days }) = &custom {
        s.custom_from = TextEdit::new(time::format_date(*from_days));
        s.custom_to = TextEdit::new(time::format_date(*to_days));
    }
    s.custom = custom;
    s.analysis = analysis.unwrap_or_default();
}

/// Saves this window's placement to the state file, debounced through `poll`.
fn chart_placement(s: &mut ChartState, placement: WindowPlacement, tx: &mut Tx) -> bool {
    s.window = Some(persist::WindowBox::from_placement(&placement));
    if s.window_at.is_none() {
        s.window_at = Some(Instant::now());
        tx.wake_after(PLACEMENT_DEBOUNCE);
    }
    false
}

/// Saves the window's size and scale when they change. Wayland compositors never
/// expose positions (the protocol has none for clients), so `on_placement` never
/// fires there; `on_window_geometry` is what keeps sizes and maximized state saved.
fn chart_geometry(s: &mut ChartState, geometry: WindowGeometry, tx: &mut Tx) -> bool {
    let size = [geometry.physical_size.0, geometry.physical_size.1];
    if !apply_geometry(s, size, geometry.scale_factor, geometry.maximized) {
        return false; // only the output changed; nothing to save
    }
    if s.window_at.is_none() {
        s.window_at = Some(Instant::now());
        tx.wake_after(PLACEMENT_DEBOUNCE);
    }
    false
}

/// Merges a geometry sample into the saved box; `false` when nothing changed.
fn apply_geometry(s: &mut ChartState, size: [u32; 2], scale: f64, maximized: bool) -> bool {
    let updated = match s.window {
        Some(window) => window.with_geometry(size, scale, maximized),
        None => persist::WindowBox::default().with_geometry(size, scale, maximized),
    };
    if s.window.as_ref() == Some(&updated) {
        return false;
    }
    s.window = Some(updated);
    true
}

/// Flushes a settled placement change to the state file.
fn chart_poll(s: &mut ChartState, _clock: f64, tx: &mut Tx) -> bool {
    let Some(changed_at) = s.window_at else {
        return false;
    };
    let elapsed = changed_at.elapsed();
    if elapsed < PLACEMENT_DEBOUNCE {
        tx.wake_after(PLACEMENT_DEBOUNCE - elapsed);
        return false;
    }
    s.window_at = None;
    if let Some(window) = s.window {
        s.save_error = persist::upsert_chart(
            &s.symbol,
            Some(window),
            s.range_index,
            s.custom.clone(),
            s.analysis,
        )
        .err();
    }
    true
}

/// The window closed: drop its state-file entry, unless the whole app is quitting —
/// then the chart should reopen on the next launch.
fn chart_closed(s: &mut ChartState, _tx: &mut Tx) {
    if s.quitting || rune::quitting() {
        return;
    }
    s.save_error = persist::remove_chart(&s.symbol).err();
}

/// App-level shortcut: Ctrl+Q quits (Cmd+Q on macOS); ESC cancels a drag
/// selection in progress, else restores the picker state saved before the last
/// drag selection (the mode the picker buttons defined).
fn chart_key(s: &mut ChartState, event: &KeyEvent, tx: &mut Tx) -> bool {
    if event.is_command('q') {
        tx.quit();
        return true;
    }
    if event.key == Key::Escape {
        if s.drag.take().is_some() {
            s.hover = None;
            return true;
        }
        return restore_saved_view(s);
    }
    false
}

/// The `Range::Window` a drag selection maps to, or `None` when it selects a
/// single candle (a plain click) or an empty series.
fn drag_range(s: &ChartState, anchor: usize, current: usize) -> Option<Range> {
    if anchor == current || s.candles.is_empty() {
        return None;
    }
    let (lo, hi) = if anchor < current {
        (anchor, current)
    } else {
        (current, anchor)
    };
    let (lo, hi) = (lo.min(s.candles.len() - 1), hi.min(s.candles.len() - 1));
    let from_ts = s.candles[lo].time;
    let to_ts = s.candles[hi].time;
    (from_ts < to_ts).then_some(Range::Window { from_ts, to_ts })
}

/// Applies a finished drag selection: the previous picker state is saved for ESC
/// and the selection becomes the active custom window. `false` when the
/// selection was a plain click (nothing changes).
fn apply_drag_selection(s: &mut ChartState, anchor: usize, current: usize) -> bool {
    let Some(range) = drag_range(s, anchor, current) else {
        return false;
    };
    s.saved_view = Some((s.range_index, s.custom.clone()));
    // The Custom form shows the selection's days.
    let Range::Window { from_ts, to_ts } = range else {
        unreachable!("drag_range builds a Window")
    };
    s.custom_from = TextEdit::new(time::format_date(from_ts.div_euclid(86_400)));
    s.custom_to = TextEdit::new(time::format_date(to_ts.div_euclid(86_400)));
    s.custom = Some(range);
    s.range_index = RANGE_LABELS.len() - 1;
    s.hover = None;
    s.refresh();
    save_view(s);
    true
}

/// Restores the picker state saved before the last drag selection (ESC);
/// `false` when there is nothing to restore.
fn restore_saved_view(s: &mut ChartState) -> bool {
    let Some((index, custom)) = s.saved_view.take() else {
        return false;
    };
    s.range_index = index;
    s.custom = custom;
    s.hover = None;
    s.refresh();
    save_view(s);
    true
}

/// Builds the chart app for one symbol: the window is bound to it for its lifetime.
/// Fetches start with the app's init, from the app's own handle. With `persist_state`
/// the window's placement and picker state are saved to and restored from the state
/// file; the standalone `--chart` debug run passes `false` so it never touches the
/// user's state. `restored` re-applies the picker state saved with the previous
/// session (range, custom window and overlaid analyses).
pub fn app_for(symbol: &str, persist_state: bool, restored: Option<Restored>) -> App<ChartState> {
    // AppSpec::new takes a `&'static str`: one small leak per chart window (bounded by
    // the number of symbols a user plots in a session).
    let title: &'static str = Box::leak(format!("RustyTrade — {symbol}").into_boxed_str());
    let spec = AppSpec {
        scenes: &[("refresh", |s: &mut ChartState| s.refresh())],
        poll: Some(chart_poll),
        on_key: Some(chart_key),
        ..AppSpec::new(title, (960.0, 600.0), || unreachable!(), window_view)
    };
    // Immediate keyboard dispatch: an at-rest window draws no frames, so batched
    // input would wait for the next poll wake (Esc, Ctrl+Q…).
    let mut app =
        theme::decorate(App::new(spec)).keyboard_dispatch(rune::KeyboardDispatch::Immediate);
    if persist_state {
        app = app
            .on_placement(chart_placement)
            .on_window_geometry(chart_geometry)
            .on_quit(|s: &mut ChartState, _| s.quitting = true)
            .on_close(chart_closed);
    }
    let handle = app.handle();
    let init_handle = handle.clone();
    let init_symbol = symbol.to_string();
    app.init(move || {
        let mut state = ChartState::new(Some(std::sync::Arc::new(SelfHost(init_handle))));
        state.symbol = init_symbol.clone();
        state.persist_state = persist_state;
        let config = crate::config::load();
        state.y_axis = config.chart_y_axis;
        state.chart_line = config.chart_line;
        restore_view(&mut state, restored);
        state.refresh();
        state
    })
}

/// Maps a pointer x (element points) onto the nearest candle index.
fn nearest_index(x: f32, w: f32, n: usize) -> Option<usize> {
    if n == 0 || w <= 0.0 {
        return None;
    }
    if n == 1 {
        return Some(0);
    }
    let vx = x / w * PLOT_W;
    let step = (PLOT_W - 2.0 * PLOT_PAD) / (n - 1) as f32;
    let index = ((vx - PLOT_PAD) / step).round().clamp(0.0, (n - 1) as f32);
    Some(index as usize)
}

/// Axis legend geometry: Y gridline prices at their (uniform) view-box
/// fractions, and the candle indices of the X ticks.
struct AxisLegend {
    /// `(top_fraction, price)` for the horizontal gridlines / Y labels. The
    /// fractions are uniform over the full plot height, so each label sits in
    /// an equal slice of the Y-axis column.
    y: Vec<(f32, f64)>,
    /// Candle indices for the X ticks (uniform across the plot width).
    x: Vec<usize>,
}

fn axis_legend(candles: &[provider::Candle], scale: (f64, f64, f64)) -> AxisLegend {
    let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
    if closes.len() < 2 {
        return AxisLegend {
            y: Vec::new(),
            x: Vec::new(),
        };
    }
    let (_, max, span) = scale;
    let y = (0..GRID_LINES)
        .map(|i| {
            let top = (i as f32 + 0.5) / GRID_LINES as f32;
            // Inverse of the series mapping: fraction of the padded plot height.
            let frac = ((top * PLOT_H) - PLOT_PAD) / (PLOT_H - 2.0 * PLOT_PAD);
            (top, max - frac as f64 * span)
        })
        .collect();
    let x = (0..GRID_LINES)
        .map(|i| {
            let view_x = ((i as f32 + 0.5) / GRID_LINES as f32) * PLOT_W;
            nearest_index(view_x, PLOT_W, candles.len()).unwrap_or(0)
        })
        .collect();
    AxisLegend { y, x }
}

/// Maps close prices onto the padded plot rectangle (y grows downwards).
/// `scale` is the `(min, max, span)` the plot is drawn against (see [`plot_scale`]).
fn series_points(
    closes: &[f64],
    scale: (f64, f64, f64),
    w: f32,
    h: f32,
    pad: f32,
) -> Vec<[f32; 2]> {
    if closes.is_empty() {
        return Vec::new();
    }
    let (_, max, span) = scale;
    let usable_w = w - 2.0 * pad;
    let usable_h = h - 2.0 * pad;
    let n = closes.len();
    closes
        .iter()
        .enumerate()
        .map(|(i, &close)| {
            let x = if n == 1 {
                w / 2.0
            } else {
                pad + i as f32 * usable_w / (n - 1) as f32
            };
            let y = pad + ((max - close) / span) as f32 * usable_h;
            [x, y]
        })
        .collect()
}

/// The plot's price scale: the closes' bounds, widened to the wicks when the
/// analysis overlay is on (levels and channel rails can sit outside the close
/// range, and must not fall off the plot).
fn plot_scale(closes: &[f64], candles: &[provider::Candle]) -> (f64, f64, f64) {
    let (min, max, _) = bounds(closes);
    let min = candles.iter().map(|c| c.low).fold(min, f64::min);
    let max = candles.iter().map(|c| c.high).fold(max, f64::max);
    (min, max, (max - min).max(f64::EPSILON))
}

/// `(min, max, span)` of a close series; `span` floored so flat series stay renderable.
fn bounds(closes: &[f64]) -> (f64, f64, f64) {
    let min = closes.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = closes.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    (min, max, (max - min).max(f64::EPSILON))
}

/// A Catmull-Rom spline through `points`, emitted as cubic Béziers
/// (`Path::cubic_to`). Control points are clamped to the padded plot so the
/// smoothing cannot overshoot the scale. `points` must have at least 2 entries.
fn smooth_path(points: &[[f32; 2]]) -> Path {
    let n = points.len();
    let mut path = Path::new().move_to(points[0]);
    let clamp_y = |y: f32| y.clamp(PLOT_PAD, PLOT_H - PLOT_PAD);
    for i in 0..n - 1 {
        let prev = points[i.saturating_sub(1)];
        let (a, b) = (points[i], points[i + 1]);
        let next = points[(i + 2).min(n - 1)];
        let c1 = [
            a[0] + (b[0] - prev[0]) / 6.0,
            clamp_y(a[1] + (b[1] - prev[1]) / 6.0),
        ];
        let c2 = [
            b[0] - (next[0] - a[0]) / 6.0,
            clamp_y(b[1] - (next[1] - a[1]) / 6.0),
        ];
        path = path.cubic_to(c1, c2, b);
    }
    path
}

/// Clips a polygon to the horizontal band `y0..=y1` (Sutherland–Hodgman against
/// the two half-planes).
fn clip_band(polygon: &[[f32; 2]], y0: f32, y1: f32) -> Vec<[f32; 2]> {
    fn clip_half(points: &[[f32; 2]], keep: impl Fn(f32) -> bool, edge: f32) -> Vec<[f32; 2]> {
        if points.len() < 2 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(points.len() + 1);
        // Edges (p[i], p[i+1]) plus the closing edge (last, first).
        for i in 0..points.len() {
            let a = points[i];
            let b = points[(i + 1) % points.len()];
            let (a_in, b_in) = (keep(a[1]), keep(b[1]));
            if a_in {
                out.push(a);
            }
            if a_in != b_in {
                let t = (edge - a[1]) / (b[1] - a[1]);
                out.push([a[0] + t * (b[0] - a[0]), edge]);
            }
        }
        out
    }
    let upper = clip_half(polygon, |y| y >= y0, y0);
    if upper.len() < 3 {
        return Vec::new();
    }
    let banded = clip_half(&upper, |y| y <= y1, y1);
    if banded.len() < 3 { Vec::new() } else { banded }
}

/// One drawn moving-average line: values plus its resolved style.
struct MaOverlay {
    label: &'static str,
    values: Vec<Option<f64>>,
    color: Color,
    alpha: f32,
}

/// Analysis overlay for one chart: supports/resistances, the regression
/// channel, detected patterns and figures, and the price overlays (moving
/// averages, Bollinger bands, Ichimoku), all computed from state in
/// `chart_body` and moved into the canvas memo.
struct AnalysisOverlay {
    levels: Vec<analysis::Level>,
    channel: Option<analysis::Channel>,
    patterns: Vec<analysis::Pattern>,
    figures: Vec<analysis::FigureMatch>,
    mas: Vec<MaOverlay>,
    crosses: Vec<(usize, analysis::MaCross)>,
    bollinger: Option<analysis::Bollinger>,
    ichimoku: Option<analysis::Ichimoku>,
    /// Per-candle `(volume, up)` when the histogram is on; scaled to the
    /// series' maximum.
    volumes: Option<Vec<(f64, bool)>>,
    fib: Option<analysis::FibRetracement>,
}

fn build_overlay(
    candles: &[provider::Candle],
    toggles: AnalysisToggles,
    colors: OverlayColors,
) -> AnalysisOverlay {
    // Only the enabled analyses are computed; the draw paths render whatever
    // the overlay carries.
    let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
    let mut mas = Vec::new();
    let mut crosses = Vec::new();
    if toggles.moving_averages {
        let sma20 = analysis::sma(&closes, 20);
        let sma50 = analysis::sma(&closes, 50);
        let sma200 = analysis::sma(&closes, 200);
        crosses = analysis::ma_crosses(&sma50, &sma200);
        mas = vec![
            MaOverlay {
                label: "SMA 20",
                values: sma20,
                color: colors.ma_fast,
                alpha: 0.55,
            },
            MaOverlay {
                label: "SMA 50",
                values: sma50,
                color: colors.ma_mid,
                alpha: 0.65,
            },
            MaOverlay {
                label: "SMA 200",
                values: sma200,
                color: colors.ma_slow,
                alpha: 0.75,
            },
            MaOverlay {
                label: "EMA 12",
                values: analysis::ema(&closes, 12),
                color: colors.ma_fast,
                alpha: 0.3,
            },
            MaOverlay {
                label: "EMA 26",
                values: analysis::ema(&closes, 26),
                color: colors.ma_mid,
                alpha: 0.3,
            },
        ];
    }
    AnalysisOverlay {
        levels: if toggles.levels {
            analysis::levels(candles)
        } else {
            Vec::new()
        },
        channel: if toggles.channel {
            analysis::channel(&closes)
        } else {
            None
        },
        patterns: if toggles.patterns {
            analysis::patterns(candles)
        } else {
            Vec::new()
        },
        figures: if toggles.chart_patterns {
            analysis::chart_patterns(candles)
        } else {
            Vec::new()
        },
        mas,
        crosses,
        bollinger: toggles
            .bollinger
            .then(|| analysis::bollinger(&closes, 20, 2.0)),
        ichimoku: toggles.ichimoku.then(|| analysis::ichimoku(candles)),
        volumes: toggles.volumes.then(|| {
            let max = candles.iter().map(|c| c.volume).fold(0.0_f64, f64::max);
            let norm = max.max(1e-9);
            candles
                .iter()
                .map(|c| (c.volume / norm, c.close >= c.open))
                .collect()
        }),
        fib: toggles
            .fibonacci
            .then(|| analysis::fib_retracement(candles))
            .flatten(),
    }
}

/// Palette for the overlay, sampled from the theme once per rebuild.
#[derive(Debug, Clone, Copy)]
struct OverlayColors {
    support: Color,
    resistance: Color,
    channel: Color,
    ma_fast: Color,
    ma_mid: Color,
    ma_slow: Color,
    band: Color,
    cloud: Color,
    osc: Color,
    osc_signal: Color,
}

/// The area under the curve as a vertical fade. `Shape` fills take flat colours
/// only, so the polygon is sliced into horizontal bands, each filled with a
/// lower alpha: strongest just under the curve, transparent at the bottom.
fn area_fill(mut shape: Shape, points: &[[f32; 2]], line: Color) -> Shape {
    let mut area: Vec<[f32; 2]> = points.to_vec();
    area.push([points[points.len() - 1][0], PLOT_H]);
    area.push([points[0][0], PLOT_H]);
    let band_h = (PLOT_H - PLOT_PAD) / AREA_BANDS as f32;
    for j in 0..AREA_BANDS {
        let y0 = PLOT_PAD + j as f32 * band_h;
        let band = clip_band(&area, y0, y0 + band_h);
        if band.is_empty() {
            continue;
        }
        let t = (j as f32 + 0.5) / AREA_BANDS as f32;
        shape = shape.fill(
            band,
            Color {
                a: 0.35 * (1.0 - t) * line.a,
                ..line
            },
        );
    }
    shape
}

/// The chart Shape: selection band, gridlines, analysis overlay (supports /
/// resistances, trend channel, pattern markers), gradient area fill, smoothed
/// line, and the crosshair (hairlines, halo and dot) for `hover`.
#[allow(clippy::too_many_arguments)]
fn chart_shape(
    closes: &[f64],
    line: Color,
    hairline: Color,
    hover: Option<usize>,
    smoothing: ChartLine,
    drag: Option<(usize, usize)>,
    overlay: Option<&AnalysisOverlay>,
    overlay_colors: OverlayColors,
    scale: (f64, f64, f64),
) -> Shape {
    let points = series_points(closes, scale, PLOT_W, PLOT_H, PLOT_PAD);
    let mut shape = Shape::new();
    // The drag selection's band and edge hairlines, under everything else.
    if let Some((lo, hi)) = drag
        && let (Some(&[x0, _]), Some(&[x1, _])) = (points.get(lo), points.get(hi))
    {
        let (left, right) = if x0 <= x1 { (x0, x1) } else { (x1, x0) };
        let band = Color { a: 0.12, ..line };
        shape = shape
            .rect(
                [left, PLOT_PAD, right - left, PLOT_H - 2.0 * PLOT_PAD],
                band,
            )
            .line(
                [left, PLOT_PAD],
                [left, PLOT_H - PLOT_PAD],
                1.0,
                LineCap::Butt,
                hairline,
            )
            .line(
                [right, PLOT_PAD],
                [right, PLOT_H - PLOT_PAD],
                1.0,
                LineCap::Butt,
                hairline,
            );
    }
    if points.len() > 1 {
        // Horizontal gridlines at the labelled price levels, uniform over the
        // full plot height so the Y labels sit in equal slices beside them.
        let grid = Color {
            a: 0.22,
            ..hairline
        };
        for i in 0..GRID_LINES {
            let y = (i as f32 + 0.5) / GRID_LINES as f32 * PLOT_H;
            shape = shape.line(
                [PLOT_PAD, y],
                [PLOT_W - PLOT_PAD, y],
                1.0,
                LineCap::Butt,
                grid,
            );
        }
        shape = area_fill(shape, &points, line);
        shape = draw_volumes(shape, overlay, overlay_colors, &points);
        shape = draw_overlay(shape, overlay, overlay_colors, &points, scale);
        shape = match smoothing {
            ChartLine::Smooth => {
                shape.stroke_path(&smooth_path(&points), 2.0, LineCap::Round, line)
            }
            ChartLine::Straight => shape.stroke(points.clone(), 2.0, line),
        };
    } else if let Some(&[x, y]) = points.first() {
        // A single point still shows as a small dot.
        shape = shape.line([x - 3.0, y], [x + 3.0, y], 6.0, LineCap::Round, line);
    }
    if let Some(&[x, y]) = hover.and_then(|i| points.get(i)) {
        let halo = Color { a: 0.25, ..line };
        shape = shape
            .line(
                [x, PLOT_PAD],
                [x, PLOT_H - PLOT_PAD],
                1.0,
                LineCap::Butt,
                hairline,
            )
            .line(
                [PLOT_PAD, y],
                [PLOT_W - PLOT_PAD, y],
                1.0,
                LineCap::Butt,
                hairline,
            )
            .line([x - 5.0, y], [x + 5.0, y], 11.0, LineCap::Round, halo)
            .line([x - 2.5, y], [x + 2.5, y], 5.0, LineCap::Round, line);
    }
    shape.view_box(PLOT_W, PLOT_H)
}

/// Draws the volume histogram at the bottom of the plot (one bar per candle,
/// green on an up close, red on a down close, scaled to the series' maximum).
/// Under the price line, so the series stays readable.
fn draw_volumes(
    mut shape: Shape,
    overlay: Option<&AnalysisOverlay>,
    colors: OverlayColors,
    points: &[[f32; 2]],
) -> Shape {
    let Some(Some(volumes)) = overlay.map(|o| &o.volumes) else {
        return shape;
    };
    let n = volumes.len();
    if n == 0 {
        return shape;
    }
    let step = (PLOT_W - 2.0 * PLOT_PAD) / n.max(2) as f32;
    let bar_w = (step * 0.6).max(1.0);
    let bottom = PLOT_H - PLOT_PAD;
    let band_h = (PLOT_H - 2.0 * PLOT_PAD) * VOL_FRACTION;
    for (&(volume, up), &[x, _]) in volumes.iter().zip(points) {
        if volume <= 0.0 {
            continue;
        }
        let base = if up {
            colors.support
        } else {
            colors.resistance
        };
        let h = (volume as f32 * band_h).max(1.0);
        shape = shape.rect(
            [x - bar_w / 2.0, bottom - h, bar_w, h],
            Color { a: 0.35, ..base },
        );
    }
    shape
}

/// Draws the price-action overlay: horizontal support/resistance lines, the
/// regression channel's rails and mid line, and a dot on every pattern candle
/// (green for bullish, red for bearish). Under the price line, so the series
/// stays readable.
fn draw_overlay(
    mut shape: Shape,
    overlay: Option<&AnalysisOverlay>,
    colors: OverlayColors,
    points: &[[f32; 2]],
    scale: (f64, f64, f64),
) -> Shape {
    let Some(overlay) = overlay else {
        return shape;
    };
    let (_, max, span) = scale;
    let to_y = |price: f64| {
        (PLOT_PAD + ((max - price) / span) as f32 * (PLOT_H - 2.0 * PLOT_PAD))
            .clamp(PLOT_PAD, PLOT_H - PLOT_PAD)
    };
    // Supports/resistances: one thin line per level, across the whole plot.
    for level in &overlay.levels {
        let base = match level.kind {
            analysis::LevelKind::Support => colors.support,
            analysis::LevelKind::Resistance => colors.resistance,
        };
        let y = to_y(level.price);
        shape = shape.line(
            [PLOT_PAD, y],
            [PLOT_W - PLOT_PAD, y],
            1.0,
            LineCap::Butt,
            Color { a: 0.5, ..base },
        );
    }
    // Regression channel: rails and mid line, spanning the data range.
    if points.len() > 1
        && let Some(channel) = overlay.channel
    {
        let (x0, x1) = (points[0][0], points[points.len() - 1][0]);
        let span_x = (points.len() - 1) as f64;
        let to_x = |index: f64| x0 + (x1 - x0) * (index / span_x) as f32;
        let rail = |shape: Shape, f: &dyn Fn(f64) -> f64, alpha: f32, width: f32| {
            shape.line(
                [to_x(0.0), to_y(f(0.0))],
                [to_x(span_x), to_y(f(span_x))],
                width,
                LineCap::Butt,
                Color {
                    a: alpha,
                    ..colors.channel
                },
            )
        };
        shape = rail(shape, &|x| channel.upper(x), 0.3, 1.0);
        shape = rail(shape, &|x| channel.lower(x), 0.3, 1.0);
        shape = rail(shape, &|x| channel.mid(x), 0.6, 1.5);
    }
    // Pattern markers: a dot on each pattern candle.
    for pattern in &overlay.patterns {
        let Some(&[x, y]) = points.get(pattern.index) else {
            continue;
        };
        let base = if pattern.kind.is_bullish() {
            colors.support
        } else {
            colors.resistance
        };
        shape = shape.line(
            [x - 3.0, y],
            [x + 3.0, y],
            6.0,
            LineCap::Round,
            Color { a: 0.9, ..base },
        );
    }
    // Chart-pattern figures: outline polylines (plus the neckline or second
    // boundary as a fainter secondary line).
    if points.len() > 1 {
        let step = (PLOT_W - 2.0 * PLOT_PAD) / (points.len() - 1) as f32;
        let to_x = |index: usize| PLOT_PAD + index as f32 * step;
        for figure in &overlay.figures {
            let base = if figure.kind.is_bullish() {
                colors.support
            } else if figure.kind.is_bearish() {
                colors.resistance
            } else {
                colors.channel
            };
            shape = polyline(
                shape,
                &figure.points,
                &to_x,
                &to_y,
                1.5,
                Color { a: 0.7, ..base },
            );
            if figure.secondary.len() > 1 {
                shape = polyline(
                    shape,
                    &figure.secondary,
                    &to_x,
                    &to_y,
                    1.0,
                    Color { a: 0.4, ..base },
                );
            }
        }
    }
    // Fibonacci retracements: one line per ratio across the plot, over the
    // dominant swing (between the absolute low and high), in the channel hue.
    if let Some(fib) = &overlay.fib {
        for (ratio, level) in fib.levels() {
            let y = to_y(level);
            let alpha = if ratio == 0.5 { 0.6 } else { 0.45 };
            shape = shape.line(
                [PLOT_PAD, y],
                [PLOT_W - PLOT_PAD, y],
                1.0,
                LineCap::Butt,
                Color {
                    a: alpha,
                    ..colors.channel
                },
            );
        }
    }
    // Price overlays: moving averages with their crosses, Bollinger bands
    // (envelope fill + lines) and the Ichimoku lines with the cloud.
    let step = (PLOT_W - 2.0 * PLOT_PAD) / points.len().max(2) as f32;
    let to_x = |index: usize| PLOT_PAD + index as f32 * step;
    for ma in &overlay.mas {
        shape = stroke_option_series(
            shape,
            &ma.values,
            &to_x,
            &to_y,
            1.25,
            Color {
                a: ma.alpha,
                ..ma.color
            },
        );
    }
    for (index, cross) in &overlay.crosses {
        if let Some(&[x, y]) = points.get(*index) {
            let base = if cross.is_bullish() {
                colors.support
            } else {
                colors.resistance
            };
            shape = shape.line(
                [x - 4.0, y],
                [x + 4.0, y],
                8.0,
                LineCap::Round,
                Color { a: 0.85, ..base },
            );
        }
    }
    if let Some(bb) = &overlay.bollinger {
        let band = Color {
            a: 0.08,
            ..colors.band
        };
        shape = fill_between(shape, &bb.upper, &bb.lower, &to_x, &to_y, band);
        for series in [&bb.middle, &bb.upper, &bb.lower] {
            shape = stroke_option_series(
                shape,
                series,
                &to_x,
                &to_y,
                1.0,
                Color {
                    a: 0.5,
                    ..colors.band
                },
            );
        }
    }
    if let Some(ichi) = &overlay.ichimoku {
        shape = fill_between(
            shape,
            &ichi.span_a,
            &ichi.span_b,
            &to_x,
            &to_y,
            Color {
                a: 0.1,
                ..colors.cloud
            },
        );
        for (series, alpha) in [
            (&ichi.tenkan, 0.7),
            (&ichi.kijun, 0.7),
            (&ichi.span_a, 0.45),
            (&ichi.span_b, 0.45),
            (&ichi.chikou, 0.35),
        ] {
            shape = stroke_option_series(
                shape,
                series,
                &to_x,
                &to_y,
                1.0,
                Color {
                    a: alpha,
                    ..colors.cloud
                },
            );
        }
    }
    shape
}

/// Strokes an indicator series (`None` values break the line).
fn stroke_option_series(
    shape: Shape,
    values: &[Option<f64>],
    to_x: &impl Fn(usize) -> f32,
    to_y: &impl Fn(f64) -> f32,
    width: f32,
    color: Color,
) -> Shape {
    let mut shape = shape;
    let mut previous: Option<[f32; 2]> = None;
    for (i, value) in values.iter().enumerate() {
        let Some(value) = value else {
            previous = None;
            continue;
        };
        let point = [to_x(i), to_y(*value)];
        if let Some(start) = previous {
            shape = shape.line(start, point, width, LineCap::Round, color);
        }
        previous = Some(point);
    }
    shape
}

/// Fills the area between two series where both are defined.
fn fill_between(
    shape: Shape,
    upper: &[Option<f64>],
    lower: &[Option<f64>],
    to_x: &impl Fn(usize) -> f32,
    to_y: &impl Fn(f64) -> f32,
    color: Color,
) -> Shape {
    let mut polygon: Vec<[f32; 2]> = Vec::new();
    for (i, (u, l)) in upper.iter().zip(lower).enumerate() {
        if let (Some(u), Some(l)) = (u, l) {
            polygon.push([to_x(i), to_y(*u)]);
            polygon.push([to_x(i), to_y(*l)]);
        }
    }
    // Interleave upper/lower pairs along the run, then close: collect the
    // upper chain and the lower chain separately and stitch them.
    if polygon.len() < 4 {
        return shape;
    }
    let upper_chain: Vec<[f32; 2]> = polygon.chunks(2).map(|c| c[0]).collect();
    let lower_chain: Vec<[f32; 2]> = polygon.chunks(2).map(|c| c[1]).collect();
    let mut area = upper_chain;
    area.extend(lower_chain.into_iter().rev());
    shape.fill(area, color)
}

/// Shared x mapping for series plotted against `n` candles: candle `i` sits
/// at the same x as the price chart's candle `i`.
fn x_mapper(n: usize) -> impl Fn(usize) -> f32 {
    move |i: usize| {
        if n <= 1 {
            PLOT_W / 2.0
        } else {
            PLOT_PAD + i as f32 * (PLOT_W - 2.0 * PLOT_PAD) / (n - 1) as f32
        }
    }
}

/// The RSI oscillator pane: 0-100 with 30/70 zone lines, the series in the
/// middle and a faint midline.
fn rsi_shape(values: &[Option<f64>], osc: Color, faint: Color) -> Shape {
    let pad = 8.0;
    let mut shape = Shape::new();
    let to_y = |v: f64| pad + ((100.0 - v) / 100.0 * ((OSC_H - 2.0 * pad) as f64)) as f32;
    for (level, alpha) in [(30.0, 0.35), (50.0, 0.15), (70.0, 0.35)] {
        shape = shape.line(
            [pad, to_y(level)],
            [PLOT_W - pad, to_y(level)],
            1.0,
            LineCap::Butt,
            Color { a: alpha, ..faint },
        );
    }
    stroke_option_series(shape, values, &x_mapper(values.len()), &to_y, 1.25, osc)
}

/// The MACD oscillator pane: histogram around the zero line, MACD and signal
/// lines on a symmetric scale.
fn macd_shape(
    data: &analysis::MacdSeries,
    osc: Color,
    osc_signal: Color,
    support: Color,
    resistance: Color,
    faint: Color,
) -> Shape {
    let pad = 8.0;
    let n = data.line.len();
    let max_abs = data
        .line
        .iter()
        .chain(&data.signal)
        .filter_map(|v| v.map(f64::abs))
        .fold(0.0_f64, f64::max)
        .max(1e-9);
    let to_y =
        |v: f64| pad + ((1.0 - (v / max_abs + 1.0) / 2.0) * ((OSC_H - 2.0 * pad) as f64)) as f32;
    let mut shape = Shape::new().line(
        [pad, to_y(0.0)],
        [PLOT_W - pad, to_y(0.0)],
        1.0,
        LineCap::Butt,
        Color { a: 0.25, ..faint },
    );
    let step = if n > 1 {
        (PLOT_W - 2.0 * PLOT_PAD) / (n - 1) as f32
    } else {
        0.0
    };
    let bar_w = (step * 0.6).max(1.0);
    for (i, value) in data.histogram.iter().enumerate() {
        let Some(value) = value else { continue };
        let y = to_y(*value);
        let zero = to_y(0.0);
        let base = if *value >= 0.0 { support } else { resistance };
        shape = shape.rect(
            [
                x_mapper(n)(i) - bar_w / 2.0,
                y.min(zero),
                bar_w,
                (zero - y).abs().max(1.0),
            ],
            Color { a: 0.35, ..base },
        );
    }
    shape = stroke_option_series(shape, &data.line, &x_mapper(n), &to_y, 1.25, osc);
    stroke_option_series(shape, &data.signal, &x_mapper(n), &to_y, 1.0, osc_signal)
}

/// Strokes a figure outline: `points` are `(candle index, price)` pairs.
fn polyline(
    shape: Shape,
    points: &[(usize, f64)],
    to_x: &impl Fn(usize) -> f32,
    to_y: &impl Fn(f64) -> f32,
    width: f32,
    color: Color,
) -> Shape {
    let xy = |p: &(usize, f64)| [to_x(p.0), to_y(p.1)];
    let mut shape = shape;
    for pair in points.windows(2) {
        shape = shape.line(xy(&pair[0]), xy(&pair[1]), width, LineCap::Round, color);
    }
    shape
}

fn chart_line_color(closes: &[f64], k: &Kit) -> Color {
    match (closes.first(), closes.last()) {
        (Some(&first), Some(&last)) if last < first => k.c.danger.fg,
        _ => k.c.success.fg,
    }
}

/// Formats a candle timestamp for the footer axis labels.
fn axis_label(candles: &[provider::Candle], index: usize, intraday: bool) -> String {
    match candles.get(index) {
        Some(candle) => time::format_timestamp(candle.time, intraday),
        None => "—".to_string(),
    }
}

/// The chart window's whole view.
pub fn window_view(s: &ChartState, cx: &mut Cx<ChartState>) -> El {
    let k = Kit::neutral(theme::dark(cx.system_dark()));
    if s.symbol.is_empty() {
        return col()
            .w_full()
            .h_full()
            .center()
            .fill(theme::page_fill(&k))
            .child(
                text("Click a quote in the RustyTrade watchlist to plot it")
                    .font(type_::BODY)
                    .color(k.c.text_muted),
            );
    }
    // The standalone window's state IS the chart state: an identity project.
    let project: ChartProject<ChartState> = Rc::new(|s: &mut ChartState| s);
    let mut layer = Vec::new();
    root(
        chart_pane(s, &project, &k, theme::dark(cx.system_dark()), &mut layer),
        layer,
    )
}

/// The chart pane's view, embedded in the host panel: interactions route through
/// `project` into the host state; overlays (the Analysis menu) mount in the
/// host's layer. Returns the pane body without a `root` wrapper.
pub fn chart_pane<S: 'static>(
    s: &ChartState,
    project: &ChartProject<S>,
    k: &Kit,
    dark: bool,
    layer: &mut Vec<El>,
) -> El {
    let ready = s.status == ChartStatus::Ready && !s.candles.is_empty();
    let intraday = s.active_range().is_some_and(|r| r.is_intraday());

    // Yahoo-style readout: the price and date under the crosshair, else the latest point.
    let readout_index = s.hover.unwrap_or(s.candles.len().saturating_sub(1));
    let (price_text, date_text, change_text, readout_price) = if ready {
        let candles = &s.candles;
        let index = readout_index.min(candles.len() - 1);
        let candle = &candles[index];
        let previous = index.checked_sub(1).and_then(|i| candles.get(i));
        let change = previous.map(|p| candle.close - p.close);
        let change_pct = previous
            .filter(|p| p.close != 0.0)
            .map(|p| (candle.close - p.close) / p.close * 100.0);
        (
            format!("{:.2}", candle.close),
            time::format_timestamp(candle.time, intraday),
            match (change, change_pct) {
                (Some(c), Some(p)) => format!("{c:+.2} ({p:+.2} %)"),
                _ => "—".to_string(),
            },
            candle.close,
        )
    } else {
        ("—".to_string(), "—".to_string(), "—".to_string(), 0.0)
    };
    let line_color = chart_line_color(&s.candles.iter().map(|c| c.close).collect::<Vec<_>>(), k);
    let change_color = if change_text.starts_with('-') {
        k.c.danger.fg
    } else {
        k.c.success.fg
    };

    let header = row()
        .w_full()
        .center_y()
        .gap(12.0)
        .child(
            text(&s.symbol)
                .key("chart-title")
                .font(type_::TITLE)
                .color(k.c.text_base),
        )
        .child(
            // Rolling digits: on refresh the price slides instead of jumping.
            RollingText::new("chart-price", price_text)
                .value(readout_price)
                .font(k.ty.ui_medium)
                .color(line_color)
                .build(k),
        )
        .child(
            text(&change_text)
                .key("chart-change")
                .font(k.ty.text_small)
                .color(change_color),
        )
        .child(chart_status_text(s, k))
        .child(
            text(&date_text)
                .key("chart-date")
                .font(k.ty.text_small)
                .color(k.c.text_muted)
                .grow(1.0),
        )
        .child(
            Button::new("News")
                .on_press({
                    let project = project.clone();
                    move |hs: &mut S| crate::news::request_open(project(hs).symbol.clone())
                })
                .build(k),
        )
        .child(
            Button::new("Refresh")
                .on_press({
                    let project = project.clone();
                    move |hs: &mut S| project(hs).refresh()
                })
                .build(k),
        );

    let picker = SegmentedControl::new(&RANGE_LABELS, Some(s.range_index))
        .label("Range")
        .fit()
        .on_pick({
            let project = project.clone();
            move |hs: &mut S, index, _| {
                let c = project(hs);
                if c.range_index != index {
                    c.range_index = index;
                    c.refresh();
                    save_view(c);
                }
            }
        })
        .build(k);

    // Price-action analyses, one checkbox item per overlay in a pull-down
    // menu, so the list can grow with new analyses without crowding the
    // header. With none active the plot is the plain close line.
    let analysis_menu = analysis_menu(s, project, k, layer);

    let closes: Vec<f64> = s.candles.iter().map(|c| c.close).collect();
    // ESC while the pane has focus: cancel a drag selection in progress, else
    // restore the picker state saved before the last drag selection (the
    // standalone window's app-level handler does the same).
    let esc_project = project.clone();
    let mut body = col()
        .w_full()
        .h_full()
        .gap(10.0)
        .fill(crate::theme::page_fill(k))
        .on_key(move |hs: &mut S, ev: &KeyEvent, _tx: &mut Tx| {
            if ev.key != Key::Escape {
                return false;
            }
            let c = esc_project(hs);
            if c.drag.take().is_some() {
                c.hover = None;
                return true;
            }
            restore_saved_view(c)
        })
        .child(header)
        .child(row().w_full().gap(8.0).child(picker).child(analysis_menu))
        .child(chart_custom_row(s, k, project));

    let label_ink = k.c.text_muted;
    let hairline = Color {
        a: 0.35,
        ..k.c.text_muted
    };
    let plotted = !s.candles.is_empty();
    let hover = s.hover.filter(|_| plotted);
    // The plot's price scale widens to the wicks when levels or the channel
    // are on (they can sit outside the close range); otherwise closes only.
    let scale = if s.analysis.widens_scale() {
        plot_scale(&closes, &s.candles)
    } else {
        bounds(&closes)
    };
    let overlay_colors = OverlayColors {
        support: k.c.success.fg,
        resistance: k.c.danger.fg,
        channel: k.c.info.fg,
        ma_fast: k.c.warning.fg,
        ma_mid: k.c.info.fg,
        ma_slow: k.c.text_base,
        band: k.c.info.fg,
        cloud: k.c.info.fg,
        osc: k.c.info.fg,
        osc_signal: k.c.warning.fg,
    };
    let overlay = (s.analysis.any() && plotted)
        .then(|| build_overlay(&s.candles, s.analysis, overlay_colors));
    // Footer texts are computed before the overlay moves into the canvas memo:
    // the latest candlestick patterns and chart-pattern figures, newest first,
    // with a tone (green bullish, red bearish, blue direction-neutral).
    enum FooterTone {
        Bullish,
        Bearish,
        Neutral,
    }
    let mut footer: Vec<(String, FooterTone, usize)> = Vec::new();
    if let Some(overlay) = overlay.as_ref() {
        for pattern in overlay.patterns.iter().rev().take(3) {
            let Some(candle) = s.candles.get(pattern.index) else {
                continue;
            };
            footer.push((
                format!(
                    "{} \u{b7} {}",
                    pattern.kind.label(),
                    time::format_timestamp(candle.time, intraday)
                ),
                if pattern.kind.is_bullish() {
                    FooterTone::Bullish
                } else {
                    FooterTone::Bearish
                },
                pattern.index,
            ));
        }
        for figure in overlay.figures.iter().rev().take(3) {
            let Some(candle) = s.candles.get(figure.end) else {
                continue;
            };
            footer.push((
                format!(
                    "{} \u{b7} {}",
                    figure.kind.label(),
                    time::format_timestamp(candle.time, intraday)
                ),
                if figure.kind.is_bullish() {
                    FooterTone::Bullish
                } else if figure.kind.is_bearish() {
                    FooterTone::Bearish
                } else {
                    FooterTone::Neutral
                },
                figure.end,
            ));
        }
        for (index, cross) in overlay.crosses.iter().rev().take(3) {
            let Some(candle) = s.candles.get(*index) else {
                continue;
            };
            footer.push((
                format!(
                    "{} \u{b7} {}",
                    cross.label(),
                    time::format_timestamp(candle.time, intraday)
                ),
                if cross.is_bullish() {
                    FooterTone::Bullish
                } else {
                    FooterTone::Bearish
                },
                *index,
            ));
        }
    }
    footer.sort_by_key(|entry| std::cmp::Reverse(entry.2));
    footer.truncate(5);

    // Indicator readouts (a second strip, only when an indicator is on): the
    // latest value of every enabled price overlay and oscillator.
    let mut readouts: Vec<String> = Vec::new();
    if let Some(overlay) = overlay.as_ref() {
        for ma in &overlay.mas {
            if let Some(value) = ma.values.iter().filter_map(|v| *v).next_back() {
                readouts.push(format!("{} {:.2}", ma.label, value));
            }
        }
        if let Some(bb) = &overlay.bollinger
            && let (Some(m), Some(u), Some(l)) = (
                bb.middle.iter().filter_map(|v| *v).next_back(),
                bb.upper.iter().filter_map(|v| *v).next_back(),
                bb.lower.iter().filter_map(|v| *v).next_back(),
            )
        {
            readouts.push(format!("BB {:.2} [{:.2} \u{2013} {:.2}]", m, l, u));
        }
        if let Some(ichi) = &overlay.ichimoku
            && let (Some(t), Some(k)) = (
                ichi.tenkan.iter().filter_map(|v| *v).next_back(),
                ichi.kijun.iter().filter_map(|v| *v).next_back(),
            )
        {
            readouts.push(format!("Tenkan {:.2} \u{b7} Kijun {:.2}", t, k));
        }
        if let Some(fib) = &overlay.fib {
            let levels = fib
                .levels()
                .map(|(ratio, price)| format!("{:.1} % {:.2}", ratio * 100.0, price))
                .collect::<Vec<_>>()
                .join(" \u{b7} ");
            readouts.push(format!("Fib {}", levels));
        }
    }
    if plotted && s.analysis.volumes {
        let relative = analysis::relative_volumes(&s.candles);
        if let Some(last) = relative.last()
            && *last > 0.0
        {
            readouts.push(format!("Vol \u{d7}{:.1}", last));
        }
    }
    if plotted && s.analysis.rsi {
        let value = analysis::rsi(&s.candles.iter().map(|c| c.close).collect::<Vec<_>>(), 14)
            .iter()
            .filter_map(|v| *v)
            .next_back();
        if let Some(value) = value {
            readouts.push(format!("RSI {:.1}", value));
        }
    }
    if plotted && s.analysis.macd {
        let macd = analysis::macd(
            &s.candles.iter().map(|c| c.close).collect::<Vec<_>>(),
            12,
            26,
            9,
        );
        if let (Some(line), Some(signal)) = (
            macd.line.iter().filter_map(|v| *v).next_back(),
            macd.signal.iter().filter_map(|v| *v).next_back(),
        ) {
            readouts.push(format!("MACD {line:.2} / {signal:.2}"));
        }
    }
    let legend = if plotted {
        axis_legend(&s.candles, scale)
    } else {
        AxisLegend {
            y: Vec::new(),
            x: Vec::new(),
        }
    };

    // Crosshair chip: the hovered price replaces the Y label nearest the cursor.
    let hover_y = hover.and_then(|i| s.candles.get(i)).map(|c| {
        let (_, max, span) = scale;
        (PLOT_PAD + ((max - c.close) / span) as f32 * (PLOT_H - 2.0 * PLOT_PAD)) / PLOT_H
    });
    let hover_block = hover_y.map(|t| {
        ((t * GRID_LINES as f32 - 0.5)
            .round()
            .clamp(0.0, (GRID_LINES - 1) as f32)) as usize
    });
    let hover_price = hover
        .and_then(|i| s.candles.get(i))
        .map(|c| format!("{:.2}", c.close));

    // Y axis: five labels centred on the gridlines (equal slices of the column,
    // so they align on the first frame without waiting for a layout pass). The
    // column sits on the configured side of the plot; the labels hug the window
    // edge, mirroring whichever side is active.
    let mut y_axis = col().w(56.0).h_full().pb(18.0);
    for (block, (_, level)) in legend.y.iter().enumerate() {
        let content = if hover_block == Some(block) {
            el().h(18.0)
                .px(6.0)
                .center_y()
                .radius(k.radius.sm)
                .fill(k.c.bg_base)
                .child(
                    text(hover_price.clone().unwrap_or_default())
                        .font(k.ty.mono)
                        .color(k.c.text_base),
                )
        } else {
            text(format!("{level:.2}"))
                .font(k.ty.text_small)
                .color(label_ink)
        };
        let mut block_el = col()
            .h_frac(1.0 / GRID_LINES as f32)
            .justify_center()
            .child(content);
        block_el = match s.y_axis {
            YAxisSide::Left => block_el.items_start().pl(2.0),
            YAxisSide::Right => block_el.items_end().pr(2.0),
        };
        y_axis = y_axis.child(block_el);
    }

    // X axis: five evenly spread timestamp cells under the plot.
    let mut x_strip = row().key("x-strip").w_full().h(18.0);
    for index in &legend.x {
        x_strip = x_strip.child(
            el().w_frac(1.0 / GRID_LINES as f32)
                .h_full()
                .center()
                .child(
                    text(axis_label(&s.candles, *index, intraday))
                        .font(k.ty.text_small)
                        .color(label_ink),
                ),
        );
    }

    // The plot is memoized per (symbol, range, data, hover): unrelated rebuilds
    // (status text, header) skip the Shape tessellation. The memo id carries the
    // range and the latest timestamp, so new data remounts the canvas and its
    // draw-on transition replays.
    let plot_key = format!(
        "chart-canvas-{}-{}",
        s.active_range()
            .map(|r| format!("{r:?}"))
            .unwrap_or_default(),
        s.candles.last().map(|c| c.time).unwrap_or(0),
    );
    let osc_key = plot_key.clone();
    let shape_closes = closes.clone();
    let (shape_line, shape_hairline, shape_hover, shape_smoothing) =
        (line_color, hairline, hover, s.chart_line);
    let shape_drag = s.drag.map(|d| {
        if d.anchor <= d.current {
            (d.anchor, d.current)
        } else {
            (d.current, d.anchor)
        }
    });
    let canvas_el = memo(
        format!("{plot_key}-{}", s.symbol),
        (
            s.symbol.clone(),
            plot_key,
            s.candles.len(),
            s.hover,
            s.drag,
            dark,
            s.chart_line,
            s.analysis,
        ),
        move || {
            canvas(chart_shape(
                &shape_closes,
                shape_line,
                shape_hairline,
                shape_hover,
                shape_smoothing,
                shape_drag,
                overlay.as_ref(),
                overlay_colors,
                scale,
            ))
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .transition(Transition::draw())
            .on_drag({
                let project = project.clone();
                move |hs: &mut S, d: &mut Drag, tx: &mut Tx| {
                    let s = project(hs);
                    if tx.button() != PointerButton::Primary {
                        return;
                    }
                    match d.phase {
                        Phase::Down => {
                            let Some(anchor) = nearest_index(d.x, d.w, s.candles.len()) else {
                                return;
                            };
                            s.drag = Some(DragSelect {
                                anchor,
                                current: anchor,
                            });
                            s.hover = Some(anchor);
                        }
                        Phase::Move => {
                            let Some(select) = &mut s.drag else { return };
                            if let Some(current) = nearest_index(d.x, d.w, s.candles.len()) {
                                select.current = current;
                                s.hover = Some(current);
                            }
                        }
                        Phase::Up => {
                            // ESC, a focus loss or a pointer grab: cancel, apply otherwise.
                            let cancelled = d.cancelled();
                            if let Some(select) = s.drag.take() {
                                s.hover = None;
                                if !cancelled {
                                    apply_drag_selection(s, select.anchor, select.current);
                                }
                            }
                        }
                    }
                }
            })
            .on_pointer_move_local({
                let project = project.clone();
                move |hs: &mut S, e, _| {
                    let s = project(hs);
                    s.hover = nearest_index(e.x, e.w, s.candles.len());
                }
            })
            .on_hover_change({
                let project = project.clone();
                move |hs: &mut S, inside, _| {
                    let s = project(hs);
                    if !inside {
                        s.hover = None;
                    }
                }
            })
        },
    );

    // Oscillator panes (RSI, MACD), each its own canvas below the price
    // plot, sharing its x alignment. Data is computed per rebuild (the
    // series are short) and moved into per-pane memos.
    let mut osc_canvases: Vec<El> = Vec::new();
    if plotted {
        let closes_osc: Vec<f64> = s.candles.iter().map(|c| c.close).collect();
        if s.analysis.rsi {
            let values = analysis::rsi(&closes_osc, 14);
            let (shape_osc, shape_faint) = (overlay_colors.osc, hairline);
            let key = format!("chart-osc-rsi-{}-{}", osc_key, s.symbol);
            osc_canvases.push(memo(key.clone(), (key, s.candles.len()), move || {
                canvas(rsi_shape(&values, shape_osc, shape_faint))
                    .w_full()
                    .h(OSC_H)
            }));
        }
        if s.analysis.macd {
            let data = analysis::macd(&closes_osc, 12, 26, 9);
            let (shape_osc, shape_signal, shape_support, shape_resistance, shape_faint) = (
                overlay_colors.osc,
                overlay_colors.osc_signal,
                overlay_colors.support,
                overlay_colors.resistance,
                hairline,
            );
            let key = format!("chart-osc-macd-{}-{}", osc_key, s.symbol);
            osc_canvases.push(memo(key.clone(), (key, s.candles.len()), move || {
                canvas(macd_shape(
                    &data,
                    shape_osc,
                    shape_signal,
                    shape_support,
                    shape_resistance,
                    shape_faint,
                ))
                .w_full()
                .h(OSC_H)
            }));
        }
    }
    let mut plot_col = col().grow(1.0).min_h(0.0).child(canvas_el);
    for osc in osc_canvases {
        plot_col = plot_col.child(osc);
    }
    let plot_col = plot_col.child(x_strip);
    let plot = row()
        .key("plot-row")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .children(match s.y_axis {
            YAxisSide::Left => vec![y_axis, plot_col],
            YAxisSide::Right => vec![plot_col, y_axis],
        });

    body = body.child(
        col()
            .key("chart-frame")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .radius(k.radius.md)
            .fill(k.c.bg_base)
            .clip_rounded(k.radius.md)
            .pt(8.0)
            .pr(8.0)
            .pb(8.0)
            .pl(8.0)
            .child(plot),
    );

    if ready {
        let (Some(&first), Some(&last)) = (closes.first(), closes.last()) else {
            unreachable!("ready implies at least one candle");
        };
        let min = closes.iter().cloned().fold(f64::INFINITY, f64::min);
        let max = closes.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        body = body.child(
            row()
                .w_full()
                .gap(16.0)
                .child(
                    text(format!(
                        "Range change {:+.2} ({:+.2} %)",
                        last - first,
                        if first != 0.0 {
                            (last - first) / first * 100.0
                        } else {
                            0.0
                        }
                    ))
                    .key("chart-range-change")
                    .font(k.ty.text_small)
                    .color(if last < first {
                        k.c.danger.fg
                    } else {
                        k.c.success.fg
                    }),
                )
                .child(
                    text(format!("Low {min:.2} · High {max:.2}"))
                        .font(k.ty.text_small)
                        .color(k.c.text_muted),
                )
                .child(
                    text(format!(
                        "{} → {}",
                        axis_label(&s.candles, 0, intraday),
                        axis_label(&s.candles, s.candles.len() - 1, intraday)
                    ))
                    .key("chart-axis")
                    .font(k.ty.text_small)
                    .color(k.c.text_muted)
                    .grow(1.0),
                ),
        );
    }

    // The most recent candlestick patterns and figures, newest first.
    if !footer.is_empty() {
        let mut strip = row().key("pattern-strip").w_full().gap(12.0);
        for (label, tone, _) in &footer {
            let color = match tone {
                FooterTone::Bullish => k.c.success.fg,
                FooterTone::Bearish => k.c.danger.fg,
                FooterTone::Neutral => k.c.info.fg,
            };
            strip = strip.child(text(label.clone()).font(k.ty.text_small).color(color));
        }
        body = body.child(strip);
    }

    body
}

/// The analysis pull-down menu: one checkbox item per overlay, toggling it
/// without closing the menu (checkbox items stay open, per the kit's menu
/// pattern). New analyses join as one more item.
/// The toggle closures call `save_view` so a change is persisted immediately.
fn analysis_menu<S: 'static>(
    s: &ChartState,
    project: &ChartProject<S>,
    k: &Kit,
    layer: &mut Vec<El>,
) -> El {
    let open = s.analysis_menu_open;
    let trigger = Button::new("Analysis")
        .variant(ButtonVariant::Ghost)
        .expanded(open)
        .on_press({
            let project = project.clone();
            move |hs: &mut S| project(hs).analysis_menu_open = !project(hs).analysis_menu_open
        })
        .build(k);
    let check = |label: &str, on: bool, toggle: fn(&mut AnalysisToggles)| {
        let project = project.clone();
        MenuItem::new(label)
            .checked(on)
            .on_select(move |hs: &mut S| {
                let c = project(hs);
                toggle(&mut c.analysis);
                save_view(c);
            })
    };
    Menu::new("chart-analysis")
        .trigger(trigger)
        .placement(Placement::BottomStart)
        .open(open)
        .on_close({
            let project = project.clone();
            move |hs: &mut S| project(hs).analysis_menu_open = false
        })
        .group_label("Price action")
        .item(check("Support / Resistance", s.analysis.levels, |a| {
            a.levels = !a.levels
        }))
        .item(check("Trend channel", s.analysis.channel, |a| {
            a.channel = !a.channel
        }))
        .item(check("Candlestick patterns", s.analysis.patterns, |a| {
            a.patterns = !a.patterns
        }))
        .item(check("Chart patterns", s.analysis.chart_patterns, |a| {
            a.chart_patterns = !a.chart_patterns
        }))
        .item(check("Fibonacci retracements", s.analysis.fibonacci, |a| {
            a.fibonacci = !a.fibonacci
        }))
        .item(check("Volume histogram", s.analysis.volumes, |a| {
            a.volumes = !a.volumes
        }))
        .separator()
        .group_label("Price indicators")
        .item(check("Moving averages", s.analysis.moving_averages, |a| {
            a.moving_averages = !a.moving_averages
        }))
        .item(check("Bollinger bands", s.analysis.bollinger, |a| {
            a.bollinger = !a.bollinger
        }))
        .item(check("Ichimoku cloud", s.analysis.ichimoku, |a| {
            a.ichimoku = !a.ichimoku
        }))
        .separator()
        .group_label("Oscillators")
        .item(check("RSI (14)", s.analysis.rsi, |a| a.rsi = !a.rsi))
        .item(check("MACD (12, 26, 9)", s.analysis.macd, |a| {
            a.macd = !a.macd
        }))
        .build(k, layer)
}

fn chart_status_text(s: &ChartState, k: &Kit) -> El {
    match &s.status {
        ChartStatus::Loading => text("Loading…").font(k.ty.text_small).color(k.c.text_muted),
        ChartStatus::Error(error) => text(error.clone())
            .font(k.ty.text_small)
            .color(k.c.danger.fg),
        ChartStatus::Ready => text("Close prices")
            .font(k.ty.text_small)
            .color(k.c.text_muted),
    }
}

/// The custom-period form, visible only when the *Custom* segment is selected.
fn chart_custom_row<S: 'static>(s: &ChartState, k: &Kit, project: &ChartProject<S>) -> El {
    if s.range_index != RANGE_LABELS.len() - 1 {
        return el();
    }
    let from = text_input(&s.custom_from, k.ty.body)
        .key("custom-from")
        .label("From")
        .placeholder("From YYYY-MM-DD", k.c.text_faint)
        .color(k.c.text_base)
        .w(150.0)
        .h(32.0)
        .padding(8.0)
        .radius(k.radius.md)
        .fill(k.c.bg_base)
        .on_edit({
            let project = project.clone();
            move |hs: &mut S| &mut project(hs).custom_from
        });
    let to = text_input(&s.custom_to, k.ty.body)
        .key("custom-to")
        .label("To")
        .placeholder("To YYYY-MM-DD", k.c.text_faint)
        .color(k.c.text_base)
        .w(150.0)
        .h(32.0)
        .padding(8.0)
        .radius(k.radius.md)
        .fill(k.c.bg_base)
        .on_edit({
            let project = project.clone();
            move |hs: &mut S| &mut project(hs).custom_to
        });
    let apply = Button::new("Apply")
        .on_press({
            let project = project.clone();
            move |hs: &mut S| project(hs).apply_custom_range()
        })
        .build(k);
    let error = s
        .custom_error
        .clone()
        .map(|e| text(e).font(k.ty.text_small).color(k.c.danger.fg));

    let mut controls = row().w_full().gap(8.0).child(from).child(to).child(apply);
    if let Some(error) = error {
        controls = controls.child(error);
    }
    controls
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Runtime};

    fn closes(values: &[f64]) -> Vec<f64> {
        values.to_vec()
    }

    fn candle(time: i64, close: f64) -> provider::Candle {
        provider::Candle {
            time,
            open: close,
            high: close,
            low: close,
            close,
            volume: 0.0,
        }
    }

    /// OHLC test candle (the `candle` helper mirrors the close into the wicks).
    fn oc(time: i64, open: f64, high: f64, low: f64, close: f64) -> provider::Candle {
        provider::Candle {
            time,
            open,
            high,
            low,
            close,
            volume: 0.0,
        }
    }

    fn colors() -> OverlayColors {
        OverlayColors {
            support: Color::WHITE,
            resistance: Color::WHITE,
            channel: Color::WHITE,
            ma_fast: Color::WHITE,
            ma_mid: Color::WHITE,
            ma_slow: Color::WHITE,
            band: Color::WHITE,
            cloud: Color::WHITE,
            osc: Color::WHITE,
            osc_signal: Color::WHITE,
        }
    }

    /// `series_points` against the plain close bounds (as the line view uses).
    fn points(closes: &[f64]) -> Vec<[f32; 2]> {
        series_points(closes, bounds(closes), PLOT_W, PLOT_H, PLOT_PAD)
    }

    #[test]
    fn nearest_index_snaps_to_the_closest_candle() {
        // 5 candles across the padded plot: step = (1000 - 24) / 4 = 244.
        let n = 5;
        assert_eq!(nearest_index(PLOT_PAD + 10.0, PLOT_W, n), Some(0));
        assert_eq!(nearest_index(PLOT_PAD + 120.0, PLOT_W, n), Some(0));
        assert_eq!(nearest_index(PLOT_PAD + 125.0, PLOT_W, n), Some(1));
        assert_eq!(nearest_index(PLOT_W - PLOT_PAD - 1.0, PLOT_W, n), Some(4));
        assert_eq!(
            nearest_index(0.0, PLOT_W, n),
            Some(0),
            "clamped at the left edge"
        );
        assert_eq!(
            nearest_index(PLOT_W, PLOT_W, n),
            Some(4),
            "clamped at the right edge"
        );
        assert_eq!(nearest_index(10.0, PLOT_W, 0), None);
        assert_eq!(nearest_index(10.0, PLOT_W, 1), Some(0));
    }

    #[test]
    fn points_span_the_padded_plot() {
        let pts = points(&closes(&[200.0, 100.0]));
        assert_eq!(pts.len(), 2);
        assert_eq!(
            pts[0],
            [PLOT_PAD, PLOT_PAD],
            "max price sits at the top-left"
        );
        assert_eq!(
            pts[1],
            [PLOT_W - PLOT_PAD, PLOT_H - PLOT_PAD],
            "min price sits at the bottom-right"
        );
    }

    #[test]
    fn a_single_point_centers_horizontally() {
        let pts = points(&closes(&[42.0]));
        assert_eq!(pts.len(), 1);
        assert_eq!(pts[0][0], PLOT_W / 2.0);
    }

    #[test]
    fn empty_and_flat_series_do_not_panic() {
        assert!(points(&[]).is_empty());
        let flat = points(&closes(&[7.0, 7.0, 7.0]));
        assert!(
            flat.iter()
                .all(|p| p[1] >= PLOT_PAD && p[1] <= PLOT_H - PLOT_PAD)
        );
    }

    #[test]
    fn ordering_is_preserved_on_the_x_axis() {
        let pts = points(&closes(&[5.0, 1.0, 3.0]));
        assert!(pts[0][0] < pts[1][0] && pts[1][0] < pts[2][0]);
        assert!(pts[1][1] > pts[0][1], "lowest price sits lowest on screen");
    }

    #[test]
    fn smooth_path_passes_through_the_data_points() {
        use rune::shape::Op;
        let pts = points(&closes(&[100.0, 90.0, 95.0]));
        let path = smooth_path(&pts);
        let shape = Shape::new().stroke_path(&path, 2.0, LineCap::Round, Color::WHITE);
        let Some(Op::Stroke { points, .. }) = shape.ops.first() else {
            panic!("the spline strokes");
        };
        // The flattened curve's anchors are the data points themselves.
        for p in &pts {
            assert!(
                points
                    .iter()
                    .any(|q| (q[0] - p[0]).abs() < 0.2 && (q[1] - p[1]).abs() < 0.2),
                "anchor {p:?} missing: {points:?}"
            );
        }
    }

    #[test]
    fn clip_band_slices_a_polygon_and_handles_misses() {
        let square = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
        let band = clip_band(&square, 2.0, 4.0);
        assert_eq!(band.len(), 4, "a full band across the square");
        assert!(band.iter().all(|p| p[1] >= 2.0 && p[1] <= 4.0));
        assert!(clip_band(&square, 20.0, 30.0).is_empty(), "band above");
        assert!(clip_band(&square, -5.0, -1.0).is_empty(), "band below");
        assert_eq!(clip_band(&square, -5.0, 20.0).len(), 4, "band covers all");
    }

    #[test]
    fn area_fill_fades_out_towards_the_bottom() {
        use rune::shape::Op;
        let pts = points(&closes(&[100.0, 90.0]));
        let line = Color {
            r: 0.0,
            g: 1.0,
            b: 0.0,
            a: 1.0,
        };
        let shape = area_fill(Shape::new(), &pts, line);
        let fills: Vec<(f32, f32)> = shape
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Fill { points, color } => {
                    assert_eq!(color.r, 0.0, "hue preserved");
                    let mid = points.iter().map(|p| p[1]).sum::<f32>() / points.len() as f32;
                    Some((mid, color.a))
                }
                _ => None,
            })
            .collect();
        assert_eq!(fills.len(), AREA_BANDS, "one fill per band");
        for w in fills.windows(2) {
            assert!(w[0].0 < w[1].0, "bands stacked top to bottom");
            assert!(w[0].1 > w[1].1, "alpha decreases downwards");
        }
        assert!(fills[0].1 > 0.2, "strongest just under the curve");
        assert!(fills.last().expect("bands").1 < 0.05, "gone at the bottom");
    }

    #[test]
    fn chart_shape_draws_the_configured_line_style() {
        use rune::shape::Op;
        let closes = closes(&[100.0, 92.0, 96.0, 90.0]);
        let line = Color::WHITE;
        let stroke_points = |smoothing: ChartLine| {
            let shape = chart_shape(
                &closes,
                line,
                line,
                None,
                smoothing,
                None,
                None,
                colors(),
                bounds(&closes),
            );
            // The line stroke is the shape's last stroke (after the gridlines and
            // before the crosshair, which is absent here).
            match shape.ops.iter().next_back() {
                Some(Op::Stroke { points, .. }) => points.len(),
                ops => panic!("expected a stroke, got {ops:?}"),
            }
        };
        // The smoothed line is a flattened spline (more segments than data points);
        // the straight line passes through exactly the closes.
        assert!(stroke_points(ChartLine::Smooth) > closes.len());
        assert_eq!(stroke_points(ChartLine::Straight), closes.len());
    }

    #[test]
    fn drag_range_maps_the_selection_to_a_window() {
        let mut state = ChartState::new(None);
        state.candles = (0..5).map(|i| candle(1_000 + i, 100.0)).collect();

        // A plain click (same index) is not a selection.
        assert_eq!(drag_range(&state, 2, 2), None);
        // Anchor and current arrive unordered: the window is ordered.
        assert_eq!(
            drag_range(&state, 3, 1),
            Some(Range::Window {
                from_ts: 1_001,
                to_ts: 1_003
            })
        );
        // Indices clamp to the series.
        assert_eq!(
            drag_range(&state, 0, 99),
            Some(Range::Window {
                from_ts: 1_000,
                to_ts: 1_004
            })
        );
    }

    #[test]
    fn apply_and_escape_round_trip_the_picker_state() {
        let mut state = ChartState::new(None);
        state.range_index = 2; // 1M
        state.candles = (0..5).map(|i| candle(86_400 * i, 100.0)).collect();

        assert!(
            !apply_drag_selection(&mut state, 2, 2),
            "a click is no zoom"
        );

        assert!(apply_drag_selection(&mut state, 1, 3));
        assert_eq!(state.range_index, RANGE_LABELS.len() - 1, "Custom selected");
        assert_eq!(
            state.custom,
            Some(Range::Window {
                from_ts: 86_400,
                to_ts: 86_400 * 3
            })
        );
        assert_eq!(state.saved_view, Some((2, None)), "1M saved for ESC");
        assert_eq!(state.custom_from.text, "1970-01-02", "form shows the days");
        assert_eq!(state.custom_to.text, "1970-01-04");

        assert!(restore_saved_view(&mut state));
        assert_eq!(state.range_index, 2, "back to the picker's mode");
        assert_eq!(state.custom, None);
        assert_eq!(state.saved_view, None, "one-shot restore");
        assert!(!restore_saved_view(&mut state), "nothing left to restore");
    }

    #[test]
    fn chart_shape_draws_the_selection_band() {
        use rune::shape::Op;
        let closes = closes(&[100.0, 92.0, 96.0, 90.0]);
        let line = Color::WHITE;
        let rects = |drag: Option<(usize, usize)>| {
            chart_shape(
                &closes,
                line,
                line,
                None,
                ChartLine::Smooth,
                drag,
                None,
                colors(),
                bounds(&closes),
            )
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Rect { .. }))
            .count()
        };
        assert_eq!(rects(None), 0, "no drag: no band");
        assert_eq!(rects(Some((0, 2))), 1, "drag: one band");
        assert_eq!(rects(Some((2, 0))), 1, "order does not matter");
    }

    #[test]
    fn chart_shape_draws_the_analysis_overlay() {
        use rune::shape::Op;
        let candles = vec![
            oc(0, 100.0, 100.2, 95.0, 100.2), // hammer
            oc(1, 100.0, 100.2, 99.8, 100.0),
            oc(2, 102.0, 102.5, 99.0, 100.0),
            oc(3, 99.5, 103.0, 99.0, 102.5), // bullish engulfing
        ];
        let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
        let overlay = build_overlay(
            &candles,
            AnalysisToggles {
                levels: true,
                channel: true,
                patterns: true,
                chart_patterns: true,
                ..AnalysisToggles::default()
            },
            colors(),
        );
        assert_eq!(overlay.patterns.len(), 2, "{:?}", overlay.patterns);
        let line_ops = |overlay: Option<&AnalysisOverlay>| {
            chart_shape(
                &closes,
                Color::WHITE,
                Color::WHITE,
                None,
                ChartLine::Straight,
                None,
                overlay,
                colors(),
                plot_scale(&closes, &candles),
            )
            .ops
            .iter()
            .filter(|op| matches!(op, Op::Stroke { .. }))
            .count()
        };
        // Plain shape: the five gridlines plus the close line. With the
        // overlay: the channel's three rails plus one marker dot per pattern
        // candle come on top (four candles give no two-touch levels).
        assert_eq!(line_ops(None), GRID_LINES + 1);
        assert_eq!(line_ops(Some(&overlay)), GRID_LINES + 1 + 3 + 2);
    }

    #[test]
    fn the_analysis_menu_toggles_overlays() {
        let mut rt = Runtime::new(
            ChartState::new(None),
            window_view,
            (960.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.update(|s, _| {
            s.symbol = "AAPL".into();
            s.status = ChartStatus::Ready;
            s.candles = vec![
                oc(0, 100.0, 100.2, 95.0, 100.2), // hammer
                oc(1, 100.0, 100.2, 99.8, 100.0),
                oc(2, 102.0, 102.5, 99.0, 100.0),
                oc(3, 99.5, 103.0, 99.0, 102.5), // bullish engulfing
            ];
        });
        rt.frame(0.0);
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(
            texts.iter().any(|t| t == "Analysis"),
            "menu trigger rendered: {texts:?}"
        );
        assert!(
            !texts.iter().any(|t| t.contains("Hammer")),
            "all overlays off by default: {texts:?}"
        );
        assert!(!rt.state.analysis_menu_open, "the menu starts closed");

        // Opening the menu shows one checkbox item per analysis; toggling one
        // from the menu flips the state and the menu stays open.
        rt.update(|s, _| s.analysis_menu_open = true);
        rt.frame(0.0);
        let elements = rt.elements();
        let texts: Vec<String> = elements.iter().filter_map(|e| e.text.clone()).collect();
        for label in [
            "Support / Resistance",
            "Trend channel",
            "Candlestick patterns",
            "Chart patterns",
            "Fibonacci retracements",
            "Volume histogram",
            "Moving averages",
            "Bollinger bands",
            "Ichimoku cloud",
            "RSI (14)",
            "MACD (12, 26, 9)",
        ] {
            assert!(
                texts.iter().any(|t| t == label),
                "menu item {label}: {texts:?}"
            );
        }
        let patterns_item = elements
            .iter()
            .find(|e| e.text.as_deref() == Some("Candlestick patterns"))
            .expect("patterns menu item");
        let press = |rt: &mut Runtime<ChartState>, x: f32, y: f32| {
            rt.pointer_down(x, y);
            rt.frame(0.0);
            rt.pointer_up(x, y);
            rt.frame(0.0);
        };
        let [x, y, w, h] = patterns_item.rect;
        press(&mut rt, x + w / 2.0, y + h / 2.0);
        assert!(rt.state.analysis.patterns, "the menu item toggled the flag");
        assert!(
            rt.state.analysis_menu_open,
            "picking a checkbox item keeps the menu open"
        );

        // The toggled overlay shows in the footer right away.
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(
            texts.iter().any(|t| t.contains("Bullish engulfing")),
            "patterns listed after toggling: {texts:?}"
        );
    }

    #[test]
    fn volume_and_fibonacci_toggles_produce_their_overlay_data() {
        // An upswing with volume: the histogram carries one normalized entry
        // per candle and the Fibonacci grid is the dominant swing's.
        let mut candles = piecewise(&[(0, 90.0), (10, 110.0), (14, 104.0)]);
        for (i, candle) in candles.iter_mut().enumerate() {
            candle.volume = 1_000.0 * (i as f64 + 1.0);
        }
        let overlay = build_overlay(
            &candles,
            AnalysisToggles {
                volumes: true,
                fibonacci: true,
                ..AnalysisToggles::default()
            },
            colors(),
        );
        let volumes = overlay.volumes.expect("histogram data");
        assert_eq!(volumes.len(), candles.len());
        assert_eq!(volumes.last().map(|v| v.0), Some(1.0), "scaled to the max");
        let fib = overlay.fib.expect("fib grid");
        assert_eq!(fib.low, (0, 89.6));
        assert_eq!(fib.high, (10, 110.4));
        assert!(fib.up);

        // Toggled off: nothing computed.
        let overlay = build_overlay(&candles, AnalysisToggles::default(), colors());
        assert!(overlay.volumes.is_none() && overlay.fib.is_none());

        // A volume-less series (indices) yields an all-zero histogram.
        let flat: Vec<provider::Candle> = candles
            .iter()
            .map(|c| provider::Candle {
                volume: 0.0,
                ..c.clone()
            })
            .collect();
        let overlay = build_overlay(
            &flat,
            AnalysisToggles {
                volumes: true,
                ..AnalysisToggles::default()
            },
            colors(),
        );
        assert!(overlay.volumes.unwrap().iter().all(|(v, _)| *v == 0.0));
    }

    #[test]
    fn the_volume_histogram_draws_at_the_bottom_of_the_plot() {
        use rune::shape::Op;
        let mut candles = vec![
            oc(0, 100.0, 100.2, 99.8, 100.2), // up
            oc(1, 100.0, 100.2, 99.8, 99.9),  // down
            oc(2, 100.0, 100.2, 99.8, 100.0), // flat: reads up
        ];
        for (i, candle) in candles.iter_mut().enumerate() {
            candle.volume = 1_000.0 * (i as f64 + 1.0);
        }
        let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
        let overlay = build_overlay(
            &candles,
            AnalysisToggles {
                volumes: true,
                ..AnalysisToggles::default()
            },
            colors(),
        );
        let shape = chart_shape(
            &closes,
            Color::WHITE,
            Color::WHITE,
            None,
            ChartLine::Straight,
            None,
            Some(&overlay),
            colors(),
            bounds(&closes),
        );
        let rects: Vec<([f32; 4], f32)> = shape
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Rect { rect, color, .. } => Some((*rect, color.a)),
                _ => None,
            })
            .collect();
        assert_eq!(rects.len(), 3, "one bar per candle: {rects:?}");
        let bottom = PLOT_H - PLOT_PAD;
        let band_h = (PLOT_H - 2.0 * PLOT_PAD) * VOL_FRACTION;
        for (i, (rect, _)) in rects.iter().enumerate() {
            let expected_h = ((i as f64 + 1.0) / 3.0 * band_h as f64) as f32;
            assert!((rect[3] - expected_h.max(1.0)).abs() < 0.5, "{rect:?}");
            assert!(
                (rect[1] + rect[3] - bottom).abs() < 0.5,
                "sits on the floor"
            );
        }
    }

    #[test]
    fn the_fibonacci_lines_draw_across_the_plot() {
        use rune::shape::Op;
        let candles = piecewise(&[(0, 90.0), (10, 110.0), (14, 104.0)]);
        let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
        let overlay = build_overlay(
            &candles,
            AnalysisToggles {
                fibonacci: true,
                ..AnalysisToggles::default()
            },
            colors(),
        );
        let shape = chart_shape(
            &closes,
            Color::WHITE,
            Color::WHITE,
            None,
            ChartLine::Straight,
            None,
            Some(&overlay),
            colors(),
            plot_scale(&closes, &candles),
        );
        let strokes: Vec<([f32; 2], [f32; 2])> = shape
            .ops
            .iter()
            .filter_map(|op| match op {
                Op::Stroke { points, .. } if points.len() == 2 => Some((points[0], points[1])),
                _ => None,
            })
            .collect();
        // Three retracement lines (spanning the whole plot) beyond the plain
        // shape's gridlines and close line.
        let spanning: Vec<&([f32; 2], [f32; 2])> = strokes
            .iter()
            .filter(|(a, b)| a[0] == PLOT_PAD && b[0] == PLOT_W - PLOT_PAD)
            .collect();
        assert_eq!(spanning.len(), analysis::FIB_RATIOS.len() + GRID_LINES);
    }

    #[test]
    fn toggles_gate_their_own_overlay_data() {
        let candles = vec![
            oc(0, 100.0, 100.2, 95.0, 100.2), // hammer
            oc(1, 100.0, 100.2, 99.8, 100.0),
            oc(2, 102.0, 102.5, 99.0, 100.0),
            oc(3, 99.5, 103.0, 99.0, 102.5), // bullish engulfing
        ];
        // Only patterns: no channel, no levels.
        let overlay = build_overlay(
            &candles,
            AnalysisToggles {
                patterns: true,
                ..AnalysisToggles::default()
            },
            colors(),
        );
        assert_eq!(overlay.patterns.len(), 2);
        assert_eq!(overlay.channel, None);
        assert!(overlay.levels.is_empty());
        assert!(overlay.figures.is_empty());
        // Only the channel: no pattern markers.
        let overlay = build_overlay(
            &candles,
            AnalysisToggles {
                channel: true,
                ..AnalysisToggles::default()
            },
            colors(),
        );
        assert!(overlay.channel.is_some());
        assert!(overlay.patterns.is_empty());

        // Only chart patterns: the double top of this series shows up, the
        // other families stay empty.
        let candles = piecewise(&[
            (0, 19.5),
            (5, 20.0),
            (10, 16.0),
            (15, 20.2),
            (20, 14.0),
            (24, 14.5),
        ]);
        let overlay = build_overlay(
            &candles,
            AnalysisToggles {
                chart_patterns: true,
                ..AnalysisToggles::default()
            },
            colors(),
        );
        assert!(overlay.levels.is_empty());
        assert!(overlay.channel.is_none());
        assert!(overlay.patterns.is_empty());
        assert!(
            overlay
                .figures
                .iter()
                .any(|f| f.kind == analysis::ChartPattern::DoubleTop),
            "figures: {:?}",
            overlay.figures
        );

        // Price overlays: five moving averages with their cross detection,
        // Bollinger bands and Ichimoku when toggled.
        let overlay = build_overlay(
            &candles,
            AnalysisToggles {
                moving_averages: true,
                ..AnalysisToggles::default()
            },
            colors(),
        );
        assert_eq!(overlay.mas.len(), 5, "SMA 20/50/200 + EMA 12/26");
        assert!(overlay.bollinger.is_none() && overlay.ichimoku.is_none());
        let overlay = build_overlay(
            &candles,
            AnalysisToggles {
                bollinger: true,
                ichimoku: true,
                ..AnalysisToggles::default()
            },
            colors(),
        );
        assert!(overlay.mas.is_empty());
        assert!(overlay.bollinger.is_some() && overlay.ichimoku.is_some());
    }

    #[test]
    fn oscillator_toggles_produce_their_data() {
        // The double-top fixture has 25 candles: RSI is defined from index 14,
        // MACD's slow EMA needs 26 candles (so its line stays undefined here).
        let candles = piecewise(&[
            (0, 19.5),
            (5, 20.0),
            (10, 16.0),
            (15, 20.2),
            (20, 14.0),
            (24, 14.5),
        ]);
        let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
        let rsi = analysis::rsi(&closes, 14);
        assert_eq!(rsi[..14], vec![None; 14]);
        assert!(rsi[24].is_some(), "warm-up complete at the end");
        let macd = analysis::macd(&closes, 12, 26, 9);
        assert!(macd.line.iter().all(Option::is_none));
    }

    #[test]
    fn the_rsi_toggle_mounts_an_oscillator_pane() {
        let mut rt = Runtime::new(
            ChartState::new(None),
            window_view,
            (960.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.update(|s, _| {
            s.symbol = "AAPL".into();
            s.status = ChartStatus::Ready;
            s.candles = (0..30)
                .map(|i| candle(86_400 * i as i64, 100.0 + i as f64))
                .collect();
        });
        rt.frame(0.0);
        let canvases = |rt: &Runtime<ChartState>| {
            rt.elements()
                .iter()
                .filter(|e| {
                    e.key
                        .as_deref()
                        .is_some_and(|k| k.starts_with("chart-osc-"))
                })
                .count()
        };
        assert_eq!(canvases(&rt), 0, "no oscillator by default");

        rt.update(|s, _| s.analysis.rsi = true);
        rt.frame(0.0);
        assert_eq!(canvases(&rt), 1, "one pane for the RSI");
        rt.update(|s, _| s.analysis.macd = true);
        rt.frame(0.0);
        assert_eq!(canvases(&rt), 2, "RSI and MACD stack");
        rt.update(|s, _| s.analysis.rsi = false);
        rt.frame(0.0);
        assert_eq!(canvases(&rt), 1, "toggling off removes the pane");
    }

    /// Builds candles from a piecewise-linear close path `(index, close)`. The
    /// wicks straddle the path by a fixed margin, so the path's local
    /// extremes are the swing pivots.
    fn piecewise(anchor: &[(usize, f64)]) -> Vec<provider::Candle> {
        let n = anchor.last().expect("anchor").0 + 1;
        let mut closes = vec![0.0; n];
        for pair in anchor.windows(2) {
            let (i0, p0) = (pair[0].0, pair[0].1);
            let (i1, p1) = (pair[1].0, pair[1].1);
            let span = (i1 - i0) as f64;
            for (i, close) in closes.iter_mut().enumerate().take(i1 + 1).skip(i0) {
                *close = p0 + (i - i0) as f64 / span * (p1 - p0);
            }
        }
        closes
            .iter()
            .enumerate()
            .map(|(i, &close)| provider::Candle {
                time: 86_400 * i as i64,
                open: close,
                high: close + 0.4,
                low: close - 0.4,
                close,
                volume: 0.0,
            })
            .collect()
    }

    #[test]
    fn plot_scale_widens_to_the_wicks() {
        let candles = vec![
            oc(0, 100.0, 110.0, 90.0, 100.0),
            oc(1, 100.0, 105.0, 95.0, 101.0),
        ];
        let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
        assert_eq!(bounds(&closes), (100.0, 101.0, 1.0));
        let (min, max, _) = plot_scale(&closes, &candles);
        assert_eq!(min, 90.0, "the scale reaches the lowest wick");
        assert_eq!(max, 110.0, "the scale reaches the highest wick");
    }

    #[test]
    fn line_color_follows_the_trend() {
        let k = Kit::neutral(true);
        assert_eq!(chart_line_color(&closes(&[10.0, 11.0]), &k), k.c.success.fg);
        assert_eq!(chart_line_color(&closes(&[11.0, 10.0]), &k), k.c.danger.fg);
    }

    #[test]
    fn chart_geometry_tracks_size_and_keeps_position() {
        let mut state = ChartState::new(None);
        assert!(
            apply_geometry(&mut state, [1280, 800], 2.0, false),
            "first sample applies"
        );
        let window = state.window.expect("geometry recorded");
        assert_eq!(window.position, None, "geometry alone has no position");
        assert_eq!(window.size, [1280, 800]);
        assert_eq!(window.scale, 2.0);

        // A placement later recorded keeps its position through further samples.
        state.window = Some(persist::WindowBox {
            position: Some([100, 200]),
            ..window
        });
        assert!(
            !apply_geometry(&mut state, [1280, 800], 2.0, false),
            "an unchanged sample is ignored"
        );
        assert!(
            apply_geometry(&mut state, [1000, 700], 2.0, false),
            "resize applies"
        );
        assert_eq!(
            state.window.expect("kept").position,
            Some([100, 200]),
            "position survives a resize"
        );
    }

    #[test]
    fn restore_view_applies_the_saved_picker_state() {
        let mut state = ChartState::new(None);
        restore_view(&mut state, None);
        assert_eq!(state.range_index, 0, "no saved state: default 1D");

        restore_view(
            &mut state,
            Some(Restored {
                range_index: 4,
                custom: None,
                analysis: None,
            }),
        );
        assert_eq!(state.range_index, 4, "preset index restored");

        let from = time::days_from_civil(2026, 1, 5);
        let to = time::days_from_civil(2026, 1, 9);
        restore_view(
            &mut state,
            Some(Restored {
                range_index: 7,
                custom: Some(Range::Custom {
                    from_days: from,
                    to_days: to,
                }),
                analysis: None,
            }),
        );
        assert_eq!(state.range_index, 7);
        assert_eq!(
            state.custom,
            Some(Range::Custom {
                from_days: from,
                to_days: to,
            })
        );
        assert_eq!(state.custom_from.text, "2026-01-05", "date field restored");
        assert_eq!(state.custom_to.text, "2026-01-09");
        assert_eq!(
            state.analysis,
            AnalysisToggles::default(),
            "no saved overlays: the defaults"
        );
    }

    #[test]
    fn restore_view_applies_the_saved_overlays() {
        let mut state = ChartState::new(None);
        let analysis = AnalysisToggles {
            levels: true,
            volumes: true,
            ..AnalysisToggles::default()
        };
        restore_view(
            &mut state,
            Some(Restored {
                range_index: 0,
                custom: None,
                analysis: Some(analysis),
            }),
        );
        assert_eq!(state.analysis, analysis, "the saved overlays come back");
    }

    #[test]
    fn chart_state_resolves_its_active_range() {
        let mut state = ChartState::new(None);
        assert_eq!(state.active_range(), Some(Range::Day1));
        state.range_index = 6;
        assert_eq!(state.active_range(), Some(Range::Year5));
        state.range_index = 7;
        assert_eq!(state.active_range(), None, "custom needs an applied window");
        state.custom = Some(Range::Custom {
            from_days: 0,
            to_days: 1,
        });
        assert_eq!(
            state.active_range(),
            Some(Range::Custom {
                from_days: 0,
                to_days: 1
            })
        );
    }

    #[test]
    fn apply_custom_range_validates_and_applies() {
        let mut state = ChartState::new(None);
        state.symbol = "AAPL".into();
        state.custom_from = TextEdit::new("2026-01-05");
        state.custom_to = TextEdit::new("2026-01-09");
        state.apply_custom_range();
        assert_eq!(
            state.custom,
            Some(Range::Custom {
                from_days: time::days_from_civil(2026, 1, 5),
                to_days: time::days_from_civil(2026, 1, 9),
            })
        );
        assert_eq!(state.custom_error, None);

        state.custom_from = TextEdit::new("nope");
        state.apply_custom_range();
        assert_eq!(
            state.custom_error,
            Some("From must be YYYY-MM-DD".to_string())
        );

        state.custom_from = TextEdit::new("2026-02-01");
        state.apply_custom_range();
        assert_eq!(
            state.custom_error,
            Some("From must not be after To".to_string())
        );
    }

    #[test]
    fn axis_legend_maps_fractions_and_timestamps() {
        let candles: Vec<provider::Candle> = (0..5)
            .map(|i| candle(86_400 * i as i64, 100.0 + i as f64))
            .collect();
        let legend = axis_legend(
            &candles,
            bounds(&candles.iter().map(|c| c.close).collect::<Vec<_>>()),
        );
        assert_eq!(legend.y.len(), 5);
        // Y levels sit at uniform fractions (i + 0.5) / 5 of the full height.
        for (i, (top, _)) in legend.y.iter().enumerate() {
            assert!(
                (top - (i as f32 + 0.5) / GRID_LINES as f32).abs() < 1e-6,
                "level {i} at {top}"
            );
        }
        // Prices descend from near the maximum to near the minimum (the first
        // and last gridlines sit half a slice inside the plot, so they are not
        // exactly the extremes — the footer shows Low/High for that).
        let prices: Vec<f64> = legend.y.iter().map(|(_, p)| *p).collect();
        assert!(prices.iter().cloned().fold(f64::INFINITY, f64::min) > 99.0);
        assert!(prices.iter().cloned().fold(f64::NEG_INFINITY, f64::max) < 105.0);
        assert!(prices.windows(2).all(|w| w[0] > w[1]), "top = max");

        // X ticks at the candle indices nearest the five uniform positions.
        assert_eq!(legend.x, vec![0, 1, 2, 3, 4]);
    }

    #[test]
    fn axis_legends_render_on_the_first_frame() {
        let mut rt = Runtime::new(
            ChartState::new(None),
            window_view,
            (960.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.update(|s, _| {
            s.symbol = "AAPL".into();
            s.range_index = 2; // 1M: daily series, so the X legend shows dates
            s.status = ChartStatus::Ready;
            s.candles = (0..5)
                .map(|i| candle(86_400 * i as i64, 100.0 + i as f64))
                .collect();
        });
        rt.frame(0.0); // no layout round-trip: the labels are in equal slices
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        // Gridline prices at fractions 0.1..0.9 of the plot height (2 d.p.).
        for expected in ["103.70", "102.85", "102.00", "101.15", "100.30"] {
            assert!(
                texts.iter().any(|t| t == expected),
                "axis label {expected}: {texts:?}"
            );
        }
        for expected in ["1970-01-01", "1970-01-05"] {
            assert!(
                texts.iter().any(|t| t == expected),
                "x label {expected}: {texts:?}"
            );
        }
    }

    #[test]
    fn the_price_axis_sits_on_the_configured_side() {
        fn label_and_plot(sides: YAxisSide) -> (f32, f32) {
            let mut state = ChartState::new(None);
            state.symbol = "AAPL".into();
            state.y_axis = sides;
            state.status = ChartStatus::Ready;
            state.candles = (0..5)
                .map(|i| candle(86_400 * i as i64, 100.0 + i as f64))
                .collect();
            let mut rt = Runtime::new(state, window_view, (960.0, 600.0), Env::new(true, 1.0));
            rt.frame(0.0);
            let elements = rt.elements();
            let label = elements
                .iter()
                .find(|e| e.text.as_deref() == Some("102.00"))
                .expect("gridline label");
            let canvas = elements
                .iter()
                .find(|e| {
                    e.key
                        .as_deref()
                        .is_some_and(|k| k.starts_with("chart-canvas-"))
                })
                .expect("canvas");
            (label.rect[0], canvas.rect[0])
        }

        let (label_x, canvas_x) = label_and_plot(YAxisSide::Left);
        assert!(
            label_x < canvas_x,
            "left axis label at {label_x}, plot at {canvas_x}"
        );
        let (label_x, canvas_x) = label_and_plot(YAxisSide::Right);
        assert!(
            label_x > canvas_x,
            "right axis label at {label_x}, plot at {canvas_x}"
        );
    }

    #[test]
    fn the_chart_window_renders_its_symbol() {
        let mut state = ChartState::new(None);
        state.symbol = "AAPL".into();
        let mut rt = Runtime::new(state, window_view, (960.0, 600.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(texts.iter().any(|t| t == "AAPL"), "title: {texts:?}");
        assert!(
            texts.iter().any(|t| t == "Loading…"),
            "fetch in flight: {texts:?}"
        );

        rt.update(|s, _| {
            s.status = ChartStatus::Ready;
            s.candles = vec![candle(1_000, 100.0), candle(2_000, 110.0)];
        });
        rt.frame(0.0);
        let elements = rt.elements();
        let keys: Vec<Option<&str>> = elements.iter().map(|e| e.key.as_deref()).collect();
        assert!(keys.contains(&Some("chart-title")), "{keys:?}");
        assert!(
            keys.iter()
                .any(|k| k.is_some_and(|k| k.starts_with("chart-canvas-"))),
            "{keys:?}"
        );
        assert!(keys.contains(&Some("chart-axis")), "{keys:?}");
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(
            texts.iter().any(|t| t == "110.00"),
            "latest price: {texts:?}"
        );
    }

    #[test]
    fn the_crosshair_follows_the_pointer_and_clears_on_leave() {
        let mut rt = Runtime::new(
            ChartState::new(None),
            window_view,
            (960.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.update(|s, _| {
            s.symbol = "AAPL".into();
            s.status = ChartStatus::Ready;
            s.candles = (0..5)
                .map(|i| candle(1_000 + i, 100.0 + i as f64))
                .collect();
        });
        rt.frame(0.0);

        let canvas = rt
            .elements()
            .into_iter()
            .find(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("chart-canvas-"))
            })
            .expect("canvas mounted");
        let [x, y, w, h] = canvas.rect;
        rt.pointer_move(x + w * 0.9, y + h / 2.0);
        rt.frame(0.0);
        let hovered = rt.state.hover.expect("crosshair tracks the pointer");
        assert!(hovered >= 3, "90 % across a 5-point plot: {hovered}");
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(
            texts.iter().any(|t| t == "104.00"),
            "readout shows the hovered price: {texts:?}"
        );

        rt.pointer_leave();
        rt.frame(0.0);
        assert_eq!(
            rt.state.hover, None,
            "leaving the plot clears the crosshair"
        );
    }

    #[test]
    fn a_drag_selects_a_period_and_escape_restores_the_previous_one() {
        use rune::{Key, KeyEvent, Mods};
        let mut rt = Runtime::new(
            ChartState::new(None),
            window_view,
            (960.0, 600.0),
            Env::new(true, 1.0),
        );
        // The runtime test bypasses AppSpec: wire the app key handler by hand.
        rt.on_key = Some(chart_key);
        rt.update(|s, _| {
            s.symbol = "AAPL".into();
            s.range_index = 2; // 1M
            s.status = ChartStatus::Ready;
            s.candles = (0..5)
                .map(|i| candle(86_400 * i, 100.0 + i as f64))
                .collect();
        });
        rt.frame(0.0);
        let canvas = rt
            .elements()
            .into_iter()
            .find(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("chart-canvas-"))
            })
            .expect("canvas mounted");
        let [x, y, w, h] = canvas.rect;

        // Press at 20 % of the plot, drag to 60 %, release: a custom window applies.
        rt.pointer_down(x + w * 0.2, y + h / 2.0);
        rt.frame(0.0);
        rt.pointer_move(x + w * 0.6, y + h / 2.0);
        rt.frame(0.0);
        assert!(rt.state.drag.is_some(), "drag in progress");
        rt.pointer_up(x + w * 0.6, y + h / 2.0);
        rt.frame(0.0);
        assert_eq!(rt.state.drag, None, "drag finished");
        assert_eq!(
            rt.state.range_index,
            RANGE_LABELS.len() - 1,
            "Custom selected"
        );
        assert_eq!(
            rt.state.custom,
            Some(provider::Range::Window {
                from_ts: 86_400,
                to_ts: 86_400 * 2
            })
        );
        assert_eq!(rt.state.saved_view, Some((2, None)), "1M saved for ESC");

        // ESC restores the picker's mode; a second ESC is a no-op.
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(rt.state.range_index, 2);
        assert_eq!(rt.state.custom, None);
        assert_eq!(rt.state.saved_view, None);
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Mods::default(),
        });
        rt.frame(0.0);
        assert_eq!(rt.state.range_index, 2, "nothing left to restore");
    }

    #[test]
    fn errors_render_in_the_chart_window() {
        let mut rt = Runtime::new(
            ChartState::new(None),
            window_view,
            (960.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.update(|s, _| {
            s.symbol = "BOGUS".into();
            s.status = ChartStatus::Error("no data for BOGUS".into());
            s.range_index = 7;
        });
        rt.frame(0.0);
        let elements = rt.elements();
        let keys: Vec<Option<&str>> = elements.iter().map(|e| e.key.as_deref()).collect();
        assert!(keys.contains(&Some("custom-from")), "custom form: {keys:?}");
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(texts.iter().any(|t| t == "no data for BOGUS"), "{texts:?}");
    }
}
