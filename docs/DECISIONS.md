# Architecture Decision Records

Every entry records a decision, its context, the alternatives considered and the
consequences. Newest at the bottom. Update this file with every significant change.

## D-001 — UI framework: Rune (`anomalyco/rune`), pinned to the `dev` branch

**Date:** initial scaffold · **Status:** accepted

Rune is a native GPU-rendered Rust UI framework (macOS/Windows/Linux/iOS/web) with its
own renderer, text and layout stack, and a headless CLI (`--snap`, `--tree`) for
verifying UI without a display.

- **Pin strategy:** `rune` and `rune-kit` are git dependencies pinned to a specific
  commit of Rune's `dev` branch (never rewritten), and the workspace root `Cargo.toml`
  mirrors Rune's `[patch.crates-io]` table (winit, sctk-adwaita, parley_engine,
  wgpu-hal, naga, accesskit_*) at the same URL and rev. Cargo does not inherit patches
  from a dependency; omitting one breaks compilation (winit/sctk-adwaita) or
  accessibility/graphics behaviour.
- **Consequence:** bumps are explicit: new SHA on all 10 lines, then `cargo check`
  and check for "Patch … was not used" warnings.

## D-002 — Data source: Yahoo Finance `v8/finance/chart` endpoint

**Date:** initial scaffold · **Status:** accepted

Quotes come from `https://query1.finance.yahoo.com/v8/finance/chart/{symbol}?interval=1d&range=1d`.

- The newer `v7/finance/quote` batch endpoint requires cookie + crumb handshaking and
  frequently rejects unauthenticated clients; the chart endpoint serves live market
  metadata (price, previous close, day low/high, currency, name) with no
  authentication, verified experimentally.
- One request per symbol, in parallel background threads. A batch endpoint would be
  one request for all symbols but is not reliably accessible unauthenticated.
- Symbols are percent-encoded for the URL path (`^FCHI` → `%5EFCHI`).
- The endpoint is undocumented and unofficial; parsing is defensive (`Option` fields
  everywhere) and covered by unit tests with recorded fixtures. Live network tests are
  marked `#[ignore]` and run explicitly with `cargo test -- --ignored`.

## D-003 — Networking: blocking `ureq` on background threads + `AppHandle::update`

**Date:** initial scaffold · **Status:** accepted

Each refresh cycle spawns one thread per symbol; each thread calls the blocking
`ureq` client (10 s global timeout, shared `OnceLock<Agent>`) and lands its result on
the UI thread with `AppHandle::update`. A `generation` counter in state drops results
from superseded cycles.

- Alternatives considered: `rune::Latest` (rejected — it keeps only the *newest*
  answer, so N concurrent per-symbol fetches would drop all but the last), `tokio` +
  `reqwest` (rejected — an async runtime is overkill for one request per symbol per
  30 s, and `Latest`/threads are Rune's documented pattern for this), `std::sync::mpsc`
  worker channel (rejected — `AppHandle::update` already marshals to the UI thread and
  wakes the loop).
- **Consequence:** up to N short-lived threads per cycle (N = watchlist size, single
  digits); acceptable for this app's scale. Errors are returned as `String` values and
  rendered inline on the row, never unwrapped or swallowed.

## D-004 — Spreadsheet UI: `rune_kit::Table` + `TableState`

**Date:** initial scaffold · **Status:** accepted

The watchlist is a `rune_kit::Table` (virtualised, sortable, resizable, zebra rows,
keyboard navigation, ARIA `grid` roles) with `TableState` kept in app state.

- Sort order is owned by the app: `on_sort` re-sorts the `Vec<Row>` (`sort_rows`),
  text columns via `rune_kit::natural_cmp`, numeric columns via `partial_cmp` with
  missing values last. The table only displays the order the app holds.
- Row removal uses the kit's context-menu pattern: `El::on_secondary_press` on each
  mounted row stores `(symbol, PointerPress)` in state; `context_menu(..)` +
  `rune_kit::root(body, layer)` render the menu; selecting *Remove* drops the row.
- Kit builders take `'static` closures, so the `Kit` is cloned into the cell closure.
- Changes/decreases are coloured with the kit's semantic `success`/`danger` tokens so
  they follow the active theme.

## D-005 — Refresh scheduling: `Tx::wake_after` + `AppSpec::poll`

**Date:** initial scaffold · **Status:** accepted

`poll` runs at the start of each frame and on `wake_after` deadlines. When the watchlist
is idle (`pending == 0`) and 30 s have elapsed since the last cycle (or a button set
`refresh_due`), `poll` starts a refresh and re-arms `wake_after(30s)`; the completion
`update` also re-arms when the last result lands.

- Alternatives considered: a dedicated timer thread (rejected — Rune coalesces
  `wake_after` deadlines without a timer thread, per its docs), re-fetching inside
  `poll` directly (rejected — `poll` runs on the UI thread; blocking there is
  explicitly warned against by Rune).
- **Consequence:** zero polling while idle: the shell sleeps until the earliest
  deadline, and a poll that re-arms itself costs one poll per interval, not per frame.

## D-006 — Theme: `Kit::neutral` following the system appearance

**Date:** initial scaffold · **Status:** accepted

The UI uses `rune_kit::Kit::neutral(cx.system_dark())` — the kit's built-in neutral
theme — rather than the OpenCode theme crate.

- Keeps dependencies minimal (no `rune-theme-opencode` fonts/assets) while all
  components read semantic tokens (`k.c.text_muted`, `k.c.success.fg`, `k.radius.md`).
- A custom theme (e.g. a `Theme::from_json` palette) can be swapped in later without
  touching component code.
- **Consequence:** typography is the neutral type scale; window follows the system
  light/dark preference at startup.

## D-007 — Language: English-only UI and docs (i18n deferred)

**Date:** initial scaffold · **Status:** accepted

All code, comments, UI strings and documentation are in English. Internationalisation
is deliberately deferred: Rune ships an `rune-i18n` crate and the kit has localised
component scenes, so a later migration would introduce `rune-i18n` message lookup in
one pass without restructuring the view code.

## D-008 — Charts: canvas `Shape` drawing, preset + custom ranges

**Date:** chart feature · **Status:** accepted (superseded in part by D-009, D-016)

Clicking a watchlist row (or pressing Return/Space on it) opens the chart; the range
picker, custom period and crosshair are described in D-009.

- **Data:** the same chart endpoint serves series — preset ranges map to
  `range/interval` pairs (`1d/5m`, `5d/15m`, `1mo/1d`, `6mo/1d`, `ytd/1d`, `1y/1d`,
  `5y/1wk`, verified live); a custom period sends `period1`/`period2` (inclusive day
  bounds, days since the epoch) with the granularity chosen from the span
  (≤5 d → 15 m, ≤180 d → 1 d, else 1 wk). Points with a `null` close are dropped.
- **Rendering:** one `canvas(Shape)` with a 1000×400 view box stretched to the element:
  a translucent area fill under a 2 pt round-cap polyline. Colour follows the trend
  (kit `success`/`danger`). Min/max/first/last values live in a footer row — the canvas
  paints no text.
- **Dates without a date crate:** `src/time.rs` implements Hinnant's
  `days_from_civil`/`civil_from_days`, strict `YYYY-MM-DD` parsing and UTC axis
  formatting (`HH:MM` for intraday ranges, `YYYY-MM-DD` otherwise); round-trip unit
  tests cover leap years and epoch boundaries.
- **Stale answers:** each chart fetch bumps a `generation`; answers landing after a
  range switch or a close are dropped on the UI thread, mirroring the watchlist
  refresh (D-003, D-005).
- **Alternatives considered:** embedding a plotting crate (rejected — Rune's canvas is
  first-class and keeps the GPU pipeline single-stack); rendering the chart into a
  `Pixels` bitmap on the CPU (rejected — wasteful and blurry when scaled); a `Dialog`
  overlay (rejected — the request is a full screen, and the table stays mounted in the
  tree anyway when hidden).
## D-009 — Chart window: a second Rune window with a pointer-driven crosshair

**Date:** separate chart window · **Status:** accepted

The chart moved out of the watchlist view into its own window, and the chart gained a
Yahoo/Google-Finance-style crosshair.

- **One window per symbol:** the watchlist is the only factory window; each click opens
  a dedicated chart window through `rune::open_window(WindowSpec::from_app("chart-{SYMBOL}",
  chart::app_for(symbol)))` — one independent `App`/`ChartState` per symbol. The window
  key deduplicates: `open_window` skips a key that is already open, and the watchlist
  keeps the `WindowHandle`s so a repeated click calls `open()` (bring forward) instead.
  `AppSpec::new` takes a `&'static str` title, so each window leaks one short title
  string (bounded by the symbols plotted in a session). Closing behaviour: the event
  loop ends when the watchlist and all chart windows are closed.
- **Standalone chart mode:** `--chart SYMBOL` runs a single chart window directly; the
  flag is stripped from the arguments Rune parses, which keeps headless `--snap`
  verification working for charts (`rune::open_window` opens nothing in headless runs).
- **Why not one shared state:** Rune gives each window its own retained tree and app
  state; the handle-forwarding pattern is the documented way to share an application
  service across windows, keeps both views independent, and lets the chart outlive
  watchlist interactions.
- **Crosshair:** the canvas tracks `El::on_pointer_move_local` (element-local points,
  mapped onto the 1000×400 view box) and clears on `El::on_hover_change(false)`. The
  hovered x snaps to the nearest candle; the Shape gains a vertical and a horizontal
  hairline plus a highlighted dot, and the header readout (price, per-point change,
  timestamp) shows the hovered point, else the latest one — mirroring how Yahoo Finance
  updates its top readout while hovering.
- **Axis legends:** the canvas cannot draw text, so the legends are absolutely
  positioned text elements over the plot. `axis_legend` computes view-box fractions:
  five horizontal gridlines with their price labels on the right edge, and five
  timestamp ticks under the plot (`HH:MM` intraday, `YYYY-MM-DD` otherwise). The
  canvas's laid-out size arrives through `El::on_layout` one frame after mount, so
  labels render from the second frame; the chart frame reserves a 26 pt bottom band so
  the X labels are not clipped.
- **Stale-view heuristic (Rune debug):** a view must not contain text that changes by
  itself between rebuilds — the watchlist status originally derived "updated Ns ago"
  from `Instant::elapsed()` at view time, which tripped Rune's `Tx::live_only` check
  when any live-only event (pointer move over a menu) ran after a second had passed.
  The last-update time is now formatted once, when a refresh cycle completes, and kept
  in state.
- **Not implemented (deliberately):** pan/zoom of the plot (Rune's `Live` camera pattern
  is the natural follow-up) and a floating tooltip at the cursor (the header readout
  plus the axis legends cover the X/Y detail request). Drag-to-zoom landed later — see
  D-016's drag selection.

## D-010 — Session persistence: YAML state file, per-window save hooks

**Date:** session persistence · **Status:** accepted

The watchlist, the watchlist window's geometry and the open chart windows (with their
positions) are saved automatically and restored at launch.

- **Format and location:** one YAML file,
  `$XDG_CONFIG_HOME/rustytrade/state.yaml` (or `$HOME/.config/...`), overridable with
  `RUSTYTRADE_STATE`. YAML keeps the file hand-editable (serde_yaml, D-002's
  "no date/config crates beyond need" spirit excepted by the explicit feature request);
  a corrupt or unreadable file falls back to an empty state with the reason on stderr
  rather than blocking launch. Geometry is stored as physical pixels plus the scale
  (`persist::WindowBox`), mirroring `rune::WindowPlacement`, which is not `Serialize`.
- **Who saves what:** the watchlist app saves its membership (on add/remove, flagged
  through `poll`, plus an authoritative save in `App::on_quit` so the file always
  reflects the last session, even when nothing changed during it) and its own window
  placement; each chart app saves its own entry —
  `App::on_placement` records the geometry, `App::on_close` removes the entry, and
  `App::on_quit` sets a flag so a close during app quit *keeps* the entry (the chart
  should reopen next launch; `rune::quitting()` covers hook ordering). The watchlist
  records a fresh chart entry as soon as it opens the window, so even Wayland persists
  which windows were open.
- **Wayland geometry:** the Wayland protocol exposes no global window coordinates to
  clients — winit's `outer_position` returns `Err`, so `App::on_placement` never fires
  there and positions cannot be observed at all. Every window therefore also registers
  `App::on_window_geometry`, which samples size, scale and maximized state (those work
  on Wayland) and merges them into the saved box, keeping any position (X11/macOS report
  both hooks; the samples agree). Restoring applies the saved size and maximized state
  even without a position. Full position persistence needs X11: run
  `env -u WAYLAND_DISPLAY cargo run` (XWayland) — winit then picks the X11 backend and
  `on_placement` reports moves.
- **Cross-window bookkeeping:** chart apps cannot reach the watchlist's state, so a
  user-closed chart pushes its symbol onto a queue (`persist::note_chart_closed`)
  that `poll` drains to drop the stale `WindowHandle` — otherwise a later click on
  that symbol would call `open()` on a closed window, which Rune keeps closed.
- **Debouncing:** placement events fire continuously during a drag; saves coalesce
  through a 500 ms quiet period (`tx.wake_after` + `poll`, D-005's pattern) instead of
  writing per event. Every save is a load-modify-write of the whole file under a
  global mutex, so concurrent writers (watchlist + several chart windows) cannot lose
  one another's entries.
- **Restore:** the watchlist app opens through `App::window_placement`; restored chart
  windows open from the first `poll` with `WindowSpec::window_placement` (or
  `options.physical_size` when no position was ever reported). Headless `--snap` runs
  and tests never write the state file (persistence is skipped when the app has no
  handle; tests exercise `persist` through explicit paths).
- **Save errors** surface in the watchlist status line ("State save failed: …"), never
  swallowed.
- **Alternatives considered:** JSON (rejected — less hand-editable; the schema is
  user-facing by design), one file per window (rejected — needless complexity at this
  scale), saving only at quit via `on_quit` (rejected — a crash would lose the whole
  session; incremental debounced saves are strictly more robust).

## D-011 — Menu bar: in-app kit `Menu` (Rune's native menus are macOS-only)

**Date:** in-app menu bar · **Status: accepted**

The watchlist shows a menu bar (File / View) above the title: a File menu with
*Quit RustyTrade* (`Tx::quit`) and a View menu with *Refresh now*. App-level keys
`Ctrl+Q` (quit) and `Ctrl+R` (refresh) work in every window via `AppSpec::on_key`
(`KeyEvent::is_command` matches Cmd on macOS, Ctrl elsewhere); the chart app binds
Ctrl+Q the same way.

- **Why not a native menu bar:** Rune's `App::set_menu`/`menu_item` return
  `MenuError::Unsupported` off macOS (checked in Rune's `native_menu` module), so a
  native menu bar is impossible on Linux/Windows today.
- **Pattern:** the kit's `Menu` with a `Button` trigger, controlled `open` state
  (`State.open_menu: Option<MenuBar>`, `Placement::BottomStart`), same as the
  kit-gallery menu stories and the existing row context menu. One menu open at a
  time; the modal layer takes the first click on another trigger (closes), the second
  opens it — headless runtime tests pin both behaviours and the shortcut handler.
- **Alternatives considered:** waiting for Rune's native menus on Linux (rejected —
  the user cannot close the app today); a custom titlebar with drawn close controls
  (rejected — replaces working native decorations instead of adding a menu).

## D-012 — Quote sheets: descriptor files, solo charts, native file dialogs

**Date:** descriptor-backed quote sheets · **Status:** accepted

Quote-sheet windows show a named list of quotes backed by a YAML *descriptor* file
(`name:`, `symbols:`; `src/descriptor.rs`). They are opened from the watchlist's File
menu (*New quote sheet* for an untitled session-only sheet, *Open descriptor…* through
Rune's XDG-portal file chooser with Rune's `native-file-dialog` feature, now enabled)
and restored at launch from the session state (`sheets:` entries with the descriptor
path plus geometry, same debounced placement pattern as charts).

- **One app per sheet:** `quote::app_for(path, descriptor, load_error, persist_state)`
  — the same fetch cycle as the watchlist (D-003/D-005), its own table (reusing
  `sheet::cell` and `sort_row_list`, extracted for the purpose), and its own File menu
  (Refresh `Ctrl+R`, Save `Ctrl+S`, Save as `Ctrl+Shift+S` via `Tx::save_file`, Close
  window `Ctrl+W`). A sheet saved for the first time becomes persistent (state-file
  entry written on save); an untitled window lives only for the session and closing it
  discards it.
- **Close bookkeeping:** the same cross-app pattern as charts (D-010) — the sheet's
  `on_close` removes its state-file entry and pushes its path onto a queue the
  watchlist drains to drop the stale `WindowHandle`; `on_quit` marks quitting so an
  app quit keeps the entry. Untitled sheets never touch the state file.
- **Solo charts:** *File → New chart…* opens a kit `Dialog` with a symbol field and
  opens the chart window without touching the watchlist (`open_solo_chart`): the
  chart's own app persists it, exactly like a row-opened chart. Row clicks in quote
  sheets open the same solo charts.
- **File dialogs:** Rune's native dialogs are opt-in (`native-file-dialog` feature);
  on Linux they go through the XDG desktop portal FileChooser (GNOME/KDE). Cancel and
  portal errors surface in the status line, never swallowed.
- **Alternatives considered:** embedding the sheet table in the watchlist window as
  tabs (rejected — the request is separate windows, and Rune's per-window state model
  already fits); storing sheet contents in the session state instead of descriptor
  files (rejected — the user asked for portable, hand-editable descriptor files).

## D-013 — Symbol verification: a quote is added only if Yahoo knows it

**Date:** verified symbol adds · **Status:** accepted

Adding a symbol (watchlist input, quote-sheet input, *New chart…* dialog) checks the
symbol against the live chart endpoint before it becomes a row or opens a window. On
success the row is added (sorted into place) and the session state is marked dirty; on
failure nothing is added and the error (e.g. "no data for SGO (unknown or delisted
symbol)") shows in the status line or the dialog, which stays open. While checking,
the status line shows "Checking SGO…". Rows restored from the state file or the
default watchlist are not re-verified. Headless runs (no app handle) and tests add
immediately and never touch the network; the landing logic
(`land_verification`) is factored so tests drive it directly.

- **Consequence:** adding a symbol now costs one round-trip (~200 ms); a network
  outage blocks adding symbols — the same trade-off as every network-first feature of
  this app. Re-checks of the same symbol while one is in flight are deduplicated.
- **Label fallback:** when the check fails (or the input is not a symbol format at
  all, e.g. "Apple Inc"), the search endpoint (`v1/finance/search`, quotesCount=10)
  suggests watchable matches (EQUITY/ETF/INDEX/CRYPTOCURRENCY/CURRENCY/MUTUALFUND;
  options and futures filtered out) in a "did you mean" dialog — symbol, name,
  exchange per row; picking one adds it directly (it exists by construction). A
  sequence counter drops stale answers when several searches race; no matches keep
  the original error ("No quote found for '…'"). Applies to the watchlist and
  quote-sheet inputs.

## D-014 — News windows: Yahoo search endpoint, per-symbol windows

**Date:** news windows · **Status:** accepted

News windows show the recent stories about one symbol, from Yahoo's public search
endpoint (`v1/finance/search?q={symbol}&newsCount=10`, same unauthenticated family as
the chart endpoint, D-002). Entries missing a title or link are dropped; a missing
publisher or timestamp degrades to an empty field (stderr note), never an error.

- **Entry points:** the watchlist row context menu (*News for {symbol}*), a *News*
  button in every chart window header, and the newspaper glyph leading each watchlist
  and quote-sheet row (with a line-chart glyph beside it that opens the symbol's
  chart). The glyphs are custom `Icon`s — no news or chart-line glyph exists in the
  Rune icon catalogs — defined as `NEWS_ICON` in `src/news.rs` and `CHART_ICON` in
  `src/chart.rs`, stroke-only SVG in the house icon style. One window per symbol, key
  `news-{symbol}`; a repeated open is a no-op.
- **Lifecycle:** `src/news.rs` follows the chart-window pattern (D-009/D-010):
  background fetch landing through `AppHandle::update`, a generation counter dropping
  stale answers, debounced placement saves, and `on_close`/`on_quit` bookkeeping in
  the state file (`news:` entries). A process-global registry of open symbols (shared
  across the watchlist and chart apps, which cannot see each other's state) keeps a
  repeated open from clobbering the saved geometry with a default entry — the same
  role the watchlist's handle maps play for charts. Reopening a closed window reuses
  its last saved placement.
- **Refresh:** on open, on demand, and every five minutes (`Tx::wake_after`, D-005).
- **In-app reading:** clicking a headline opens the article in the same window (a
  keyed `news-content` subtree swaps between list and reading view; Rune's tree diff
  keeps unkeyed swapped root children mounted during their exit animation, and
  `elements()` includes them, so tests wait it out). The page's paragraphs are fetched
  (2 MB read cap) and extracted heuristically (`quotes::extract_article`: strip tags,
  decode entities, drop navigation/boilerplate by length and keyword) — no HTML-parsing
  dependency. *Browser* remains available in the reading view's header
  (`Tx::open_url`); *← Headlines* closes the article. A fetch result for a stale link
  is dropped if another article was opened meanwhile.
- **Alternatives considered:** an RSS/Atom parser (rejected — a second dependency and
  a second data source when the search endpoint already serves curated per-symbol
  news); embedding headlines in the watchlist rows (rejected — the table has no room
  and the user asked for a window).

## D-015 — Provider abstraction: one `MarketProvider` trait, Yahoo as first implementation

**Date:** provider abstraction layer · **Status:** accepted

All market data (quotes, candle series, symbol search, news) flows through the
`MarketProvider` trait in `src/provider.rs`; `src/yahoo.rs` implements it (the former
`src/quotes.rs`, moved verbatim). The UI windows call `provider::provider()`, a
process-wide `OnceLock<Yahoo>` accessor — the single place to select or construct
another source later.

- **One trait, not four:** quotes, candles, search and news are one capability set
  that any market-data source plausibly covers; a source missing one capability
  returns `Err("not supported by {name}")` instead of panicking. Separate traits
  would only pay off if sources came à la carte, which is not the use case.
- **Domain types stay source-agnostic:** `Quote`, `Candle`, `Range`, `NewsItem`,
  `SymbolMatch` moved to `provider.rs` unchanged, so UI code never touches wire
  formats. `Range::is_intraday` (axis formatting) is generic; the range →
  `range/interval`/`period1/period2` mapping is Yahoo-specific and moved into
  `yahoo.rs`.
- **Article reading is not in the trait:** any headline is an HTTP link whose text
  can be extracted without knowing the source, so `fetch_article`/`extract_article`
  are free functions in `provider.rs` shared by every provider (D-014's heuristic
  extraction unchanged). The shared `ureq` agent (D-003) moved there too.
- **What did not change:** every call site keeps the same blocking-on-background-
  thread pattern and `String` errors; `verify_symbol` in the watchlist lost its
  `fn`-pointer parameter (it calls the provider directly). Parsing tests moved with
  their code; the provider-identity is pinned by a `provider().name()` test. Network
  tests stay `#[ignore]`-marked on `Yahoo` directly.
- **Alternatives considered:** dependency injection of `Arc<dyn MarketProvider>`
  through every window's state (rejected — the trait object is stateless and the
  threading model already passes only plain data into `AppHandle::update`; a global
  accessor keeps the diff minimal and one place to select a source); a
  `RUSTYTRADE_PROVIDER` environment variable (deferred — meaningless with a single
  implementation; the accessor is the only place to add it).
- **Consequence:** adding a source is one new module implementing `MarketProvider`
  (parsing + fixtures tests), one line in `provider()`, and no UI change.

## D-016 — Chart rendering: smoothed line, gradient fill, in-flow axis columns

**Date:** chart visual overhaul · **Status:** accepted

The chart canvas (and the watchlist around it) was visually rough: a straight-segment
polyline, a flat muddy area fill, and axis labels that only appeared one layout pass
after the data (absent from headless `--snap` stills).

- **Smoothed line:** a Catmull-Rom spline through the closes, emitted as cubic Béziers
  (`Path::cubic_to`) and stroked with `Shape::stroke_path` (`shapes` example idiom).
  Control points are clamped to the padded plot, so the Bézier convex hull cannot
  overshoot the scale. Configurable since D-017's file: `chart_line: smooth` (default)
  or `straight` (the original polyline), read per chart window at init like the axis
  side.
- **Gradient area fill:** `Shape` fills take flat colours only, so the area polygon is
  sliced into 14 horizontal bands (Sutherland–Hodgman clip, `clip_band`), each filled
  with a lower alpha — strongest under the curve, transparent at the bottom.
- **Draw-on transition:** the canvas carries `Transition::draw()`; the memo id carries
  the range and latest timestamp, so new data remounts the canvas and the line draws
  itself on (Reduce Motion draws it whole). The Shape is `memo`ized per
  (symbol, range, data, hover): unrelated rebuilds skip the tessellation.
- **Axis labels render on the first frame:** the absolute-pixel overlay (which waited
  for `on_layout`) is replaced by in-flow columns — a 56 pt Y-axis column whose five
  labels sit in equal `h_frac` slices, and an X strip of five `w_frac` cells under the
  plot. Gridlines moved to the matching uniform fractions `(i + 0.5) / 5` of the plot
  height, so lines and labels align exactly without measuring the canvas; the
  extremes are no longer labelled (the footer keeps Low/High). `plot_size` state and
  the `on_layout` hook are gone.
- **Crosshair:** the hovered point gets a halo + dot, and the hovered price replaces
  the Y label nearest the cursor (a chip in the axis column, Yahoo-style).
- **Chart header price** is a `rune_kit::RollingText`: digits roll on refresh instead
  of jumping (odometer example idiom).
- **Watchlist and quote sheets:** 20 pt outer padding, a 1 pt `border_muted` on the
  table card, and row presence animations (`Transition::opacity` + timed curves, todo
  example idiom) on the table's keyed rows.
- **Alternatives considered:** gradient `Shape` fills (unavailable in Rune), keeping
  the absolute overlay with a size estimate (fragile), animating only on range switch
  instead of every data arrival (the chart has no auto-refresh, so every arrival is a
  user action).
- **Drag selection (added after the initial overhaul):** pressing the left button on
  the plot starts a selection (`El::on_drag`, primary button only); while dragging, a
  translucent band between anchor and pointer and hairlines show the span, and the
  header readout follows the pointer. Releasing maps the two candle indices onto a new
  `Range::Window` (Unix-second bounds — day granularity cannot express an intraday
  selection), stores the previous picker state in `saved_view` and switches to the
  Custom segment; the state file gains the window (serde handled by `Range`). ESC
  cancels an in-progress selection, else restores the saved picker state (one-shot —
  the previous mode is the picker buttons' mode, D-013). A plain click (single candle)
  applies nothing. `Range::Window`'s Yahoo mapping reuses the `period1/period2` form
  with granularity from the span.

## D-017 — User configuration: hand-edited `config.yaml`, left price axis by default

**Date:** configurable chart axis · **Status:** accepted

The chart's price axis sits on the left by default and is configurable via
`$XDG_CONFIG_HOME/rustytrade/config.yaml` (or `$HOME/.config/...`, `RUSTYTRADE_CONFIG`
override) — `chart_y_axis: left|right`, parsed by the new `src/config.rs`.

- **Config file, not the state file:** `state.yaml` (D-010) is machine-written on a
  load-modify-write cycle; mixing hand-edited settings into it invites the app to
  clobber them. The config file is read-only for the app — settings survive without
  save hooks, and future preferences (refresh interval, default range…) slot in as
  new `Config` fields with `#[serde(default)]`.
- **Discoverability:** the app writes a commented-out default template once when no
  config file exists (`ensure_default_file`, interactive launches only — headless
  runs never write). `create_new` never clobbers a file that appeared in between,
  and the template parses to all-defaults, so creating it changes no behaviour.
- **Fail soft, like the state file:** a missing file means defaults silently; a file
  that exists but is unreadable or invalid falls back to defaults with the reason on
  stderr. Unknown keys and unknown enum values are ignored (forward compatibility),
  so a config written for a newer version never blocks an older binary.
- **`backend: x11`:** Wayland cannot observe (or set) window positions (the protocol
  exposes no global coordinates to clients), so the option re-execs the app without
  `WAYLAND_DISPLAY` before the event loop is built — winit then picks X11/XWayland,
  where `App::on_placement` reports moves and session persistence covers positions
  (see D-010). A guard flag (`RUSTYTRADE_BACKEND_FORCED`) keeps the re-exec
  single-shot; headless runs (any `--` flag) skip it, and a failed re-exec falls
  back to Wayland with a note on stderr. `#![forbid(unsafe_code)]` rules out
  scrubbing the current process's environment (unsafe in edition 2024), and Rune
  exposes no event-loop-builder hook to set winit's forced backend — hence the exec.
- **Who reads it:** each chart window's init loads the config once
  (`config::load()`); headless runtime tests construct `ChartState` directly with the
  default (left) and set `y_axis` explicitly, so tests never read the user's file.
  The standalone `--chart` debug run reads it too, so `--snap` verification renders
  the configured side (override with `RUSTYTRADE_CONFIG` per run).
- **Alternatives considered:** a runtime toggle in the chart's menu (rejected for
  now — no chart menu exists and the request was a file setting; a toggle would then
  persist through the same file), reusing the state file (rejected above).

## D-018 — Chart picker state persists in the state file

**Date:** persisted chart ranges · **Status:** accepted

Each chart window's range picker (index plus applied custom window) is saved to the
state file and restored with the window, so charts reopen on the range they were last
shown with instead of resetting to 1D.

- **Where:** `SavedChart` gains optional `range_index` and `custom` keys (skipped when
  unset), so files written by older versions load unchanged and new files stay clean.
  `Range` (a provider domain type) derives serde directly — its YAML form is
  `custom: {Custom: {from_days: …, to_days: …}}`, hand-editable.
- **Who saves what, unchanged (D-010):** the chart app saves its own picker state —
  `upsert_chart` now takes `window: Option<WindowBox>` (`None` keeps the saved
  geometry, for range-only changes) plus the picker fields; range changes save
  immediately (`save_view`, gated on the window's `persist_state` flag so headless
  and `--chart` debug runs never write), placement changes keep saving through the
  debounced `chart_poll` with the current picker state. A fresh window (row click,
  solo chart) resets its entry to 1D; a restored window re-records its saved range.
- **Restore:** the watchlist's pending chart queue carries the whole `SavedChart`, and
  `chart::app_for` takes the saved picker state to re-apply at init (custom date
  fields included, formatted via `time::format_date`).
- **Alternatives considered:** global "last used range" for every chart (rejected —
  per-window state matches the per-window placement model and costs one small YAML
  pair), storing the range in the config file (rejected — it is per-window session
  state, not a user preference).

## D-019 — GitHub Actions: CI (build/test/lint, audit) and the Plumber security gate

**Date:** continuous integration · **Status:** accepted

Two workflows (mirroring the hgomez/teddy setup):

- **`ci.yml`** — one job for format, build, tests and clippy
  (`cargo clippy --all-targets -- -D warnings`, the repo's checklist), one for the
  RustSec audit (`cargo audit`). Toolchain pinned to 1.100 via preinstalled rustup
  (no third-party toolchain action downloading from a mutable source);
  `libxkbcommon-dev`/`libwayland-dev` installed for the build (the documented Linux
  requirements — winit/xkbcommon dlopen at run time, the headers just keep
  pkg-config checks happy). The headless runtime tests need no display or GPU
  (`rune::Runtime` is CPU-rendered); live network tests are `#[ignore]`-marked and
  never run in CI.
- **`plumber.yml`** — the CI/CD security scan via the official
  `getplumber/plumber` action, gated at 90 points and publishing the live score
  badge (`score-push`); findings land in Code Scanning (SARIF). `.plumber.yaml`
  overlays the shipped baseline with an explicit allowlist of exactly the two
  third-party actions used (Swatinem/rust-cache, getplumber/plumber) — anything
  else outside `actions/*` fails the gate.

- **Pinning:** every third-party action is pinned by commit SHA (AGENTS.md rule);
  `actions/checkout` and `actions/upload-*` count as official
  (`trustGithubOfficialActions`).
- **Branch protection is part of the gate:** with an unprotected default branch,
  plumber reports a HIGH attack path (anyone with write access reaching code
  execution and the OIDC token) and scores 85 — below the 90-point gate. `main` is
  therefore protected: the three job names are required status checks, force pushes
  and deletions are blocked, and admins may bypass (solo project — direct pushes
  stay possible). With that, the score is 100 (grade A).
- **Permissions:** least-privilege per workflow (`contents: read`), with
  `security-events: write` and `id-token: write` only on the plumber job.
- **Alternatives considered:** third-party Rust actions (dtolnay/rust-toolchain —
  rejected, mutable-source toolchain download); running the audit inline in the
  build job (rejected — an advisory failure should not mask test results, and the
  install is slow enough to warrant a parallel job).
- **Release workflow** (tag → binaries/deb, as on teddy) deliberately deferred: it
  needs the packaging script and cross-build story settled first.

## D-020 — Chart price-action analysis: pure `analysis` module + per-analysis toggles

**Decision:** chart windows offer independently toggleable price-action
overlays through an *Analysis* pull-down menu (kit `Menu` with one checkbox
item per overlay — items stay open when picked, so several can be toggled in
one pass; all off by default):
horizontal support/resistance levels, a linear-regression trend channel (mid
line + rails at the extreme residuals), and a dot on each detected Japanese
candlestick pattern (hammer, shooting star, bullish/bearish engulfing), with
the most recent patterns listed in a footer strip. All heuristics live in a
new pure module, `src/analysis.rs` (swing pivots, pivot-price clustering,
regression fit, pattern scan), unit tested in isolation; `chart.rs` only maps
results onto the plot's view box.

- **OHLC, not closes only:** `provider::Candle` now carries `open/high/low`
  (Yahoo's chart endpoint serves them alongside `close`). Rows missing a close
  are still dropped; a missing/null `open`/`high`/`low` mirrors the close, so
  thin series degrade to dojis (no pattern) instead of skewing the scale.
- **Scale:** when levels or the channel are enabled, the plot's price scale
  widens to the wick extremes (they can sit outside the close range); the
  plain view keeps the close-only scale. Pattern markers sit on closes and
  need no widening.
- **Heuristic thresholds:** fractal pivots with a 5-candle lookback on each
  side; level clusters within 2 % of the cluster mean and at least two
  touches; wick/body comparisons with a `1e-9` epsilon (floating-point wick
  lengths on real series are never exactly equal). These are starting values,
  deliberately not configurable until there is a reason (see D-017's bar for
  config entries).
- **Ephemeral toggles:** the menu items are window state only — not persisted
  to the state file (D-010/D-018 persist picker state because it changes what
  data is fetched; the overlays are a pure view of the same series).

## D-021 — Chart-pattern figures: reversal and continuation detection

**Decision:** the analysis family grows a second overlay, *Chart patterns*:
geometric figures traced by the price, detected in `src/analysis.rs` next to
the price-action heuristics (D-020) and drawn as outline polylines (plus a
fainter secondary line for necklines and triangle boundaries).

- **Reversal figures from swing pivots** (same fractal swings as D-020):
  *double top / double bottom* — two consecutive swing highs (lows) within
  `DOUBLE_EXTREME_TOLERANCE_PCT` (2 %) whose valley (rim) sits at least
  `DOUBLE_VALLEY_DEPTH_PCT` (3 %) away; *head and shoulders / inverse* — three
  consecutive swings with the middle clearing the shoulders' mean by 1 % and
  the shoulders within 3 % of each other, the neckline running through the two
  opposite extremes between them.
- **Continuation figures from the close path:** *triangles* — the swing-high
  and swing-low lines (first-to-last fit, three swings minimum) classified by
  their total change: converging both = symmetrical, flat highs + rising lows
  = ascending, falling highs + flat lows = descending (a line moving less
  than `TRIANGLE_LINE_TOLERANCE_PCT`, 3 %, is "flat"); *flags / pennants* — a
  pole (5–20 candles moving ≥ 5 %, anchored on its local extreme) followed by
  a narrow consolidation (3–15 candles, range ≤ half the pole's move) that
  converges (pennant) or drifts against the pole by less than a quarter of
  the pole's slope (flag); *cup and handle* — a ≥ 5 % rounded slide and
  recovery (12–80 candles, rims within 2 %, bottom in the middle half, falling
  then rising) followed by a ≥ 1 % pullback within 10 candles.
- **Overlap is allowed:** real charts legitimately match several figures at
  once (a triangle's flat top is also a double top); each detector runs
  independently and the footer merges the latest candlestick patterns and
  figures, newest first, colour-coded bullish/bearish/neutral (triangles are
  direction-neutral, drawn in the info colour).
- **Extensibility:** the pattern joins `AnalysisToggles` as one more field,
  one more checkbox item in the *Analysis* menu, one more branch in
  `build_overlay`/`draw_overlay` — the canvas memo picks the change up
  through the toggle struct in its key.

## D-022 — Mathematical indicators: overlays on the price plot and oscillator panes

**Decision:** the chart's Analysis menu grows a *Price indicators* group
(moving averages, Bollinger bands, Ichimoku cloud) and an *Oscillators* group
(RSI 14, MACD 12/26/9). All computations live in `src/analysis.rs` as pure,
unit-tested functions; `chart.rs` only maps results onto the view box.

- **Moving averages:** SMA 20/50/200 and EMA 12/26 drawn over the price plot
  (period longer = more opaque; EMAs fainter than SMAs). The classic SMA
  50 × SMA 200 crossovers are detected (`ma_crosses`): a *golden cross* (fast
  closes above slow) or *death cross* gets a marker dot on the plot and a
  footer event. EMA seeds with the SMA of the first `period` samples and
  smooths with `2 / (period + 1)`.
- **Bollinger bands:** 20-period SMA ± 2 population standard deviations; the
  envelope is filled faintly and the three lines stroked.
- **Ichimoku:** Tenkan (9) and Kijun (26) range midpoints, Senkou spans A/B
  and Chikou displaced by 26. Simplification: the spans are drawn at the
  index they are computed for minus the 26-candle displacement (the cloud's
  *future* projection beyond the last candle is not rendered, since the plot
  maps exactly the fetched series), and Chikou is the close pulled 26 candles
  back. The cloud area between spans A and B is filled faintly.
- **Oscillator panes:** RSI and MACD are not price-scaled, so each gets its
  own canvas below the price plot (fixed 96 pt height, same x alignment and
  padding as the price canvas, memoized per toggle + series identity). RSI
  uses Wilder's smoothing (flat series read 50, one-way moves 100/0) with
  30/70 zone lines; MACD draws the histogram around a zero line (green
  positive, red negative) plus MACD and signal lines on a symmetric scale.
- **Readouts:** a second footer strip (mono, muted) shows the latest value of
  every enabled indicator (`SMA 20 …`, `RSI …`, `MACD … / …`); crosses join
  the event footer as *Golden cross* / *Death cross*.
- **RSI edge cases:** `loss == 0` reads 100 (overbought), a perfectly flat
  series 50; both are unit-tested along Wilder's smoothing by hand.

## D-023 — Chart volume histogram and Fibonacci retracements

**Decision:** two more chart analyses behind the existing per-analysis
toggles (D-020): a volume histogram at the bottom of the price plot and a
Fibonacci retracement grid over the series' dominant swing. The computation
stays in `src/analysis.rs` (pure, unit-tested); `chart.rs` only maps the
results onto the view box.

- **Volume as data:** `Candle` grows a `volume: f64` field, parsed from the
  chart endpoint's `indicators.quote[0].volume` series; a missing or null
  sample reads `0.0` (indices and currencies carry no volume, and a
  volume-less series simply draws no bars and no readout). Volumes are not
  price-scaled, so the histogram is drawn in the bottom 20 % of the price
  plot's view box instead of a separate pane — it shares the x alignment
  exactly, and reserving an oscillator pane for it would cost vertical space
  for a signal that only needs to be compared, not read precisely.
- **Histogram drawing:** one bar per candle (60 % of the x step, minimum
  1 pt), green on an up close, red on a down close, scaled to the series'
  maximum, drawn under the close line at 35 % alpha.
- **Fibonacci retracements:** the dominant swing is the span between the
  absolute lowest low and highest high of the fetched series, time-ordered
  (`up` when the high came after the low). The 38.2 % / 50 % / 61.8 % levels
  (`FIB_RATIOS`) are measured back from the swing's end extreme; they are
  drawn as full-width horizontal lines in the channel hue (the 50 % line
  slightly stronger). The grid rides the *widens scale* set, since the
  anchors are wick extremes.
- **Readouts:** with the histogram on, the indicator strip shows the latest
  candle's volume relative to the series' mean (`Vol ×2.3`) — the
  credibility signal for breakouts; with the grid on it shows the three
  level prices (`Fib 38.2 % … · 50 % … · 61.8 % …`).
- **Menu placement:** *Volume histogram* and *Fibonacci retracements* join
  the *Price action* group of the Analysis menu, as plain checkbox items.

## D-024 — Native Linux packages: `.deb` and `.rpm` in the release workflow

**Decision:** the release workflow packages the Linux binaries as native
packages alongside the tarballs, from the same prebuilt binaries (no
`cargo-deb`/`cargo-generate-rpm` dependency, no rebuild):

- **DEB** (Debian 12/13, Ubuntu 24.04 LTS, 26.04 LTS; amd64/arm64), built
  with `dpkg-deb` from a plain control file. `Depends` covers glibc and the
  libraries winit `dlopen()`s at runtime (Wayland and X11 backends:
  `libwayland-client0`, `libwayland-cursor0`, `libxkbcommon0`,
  `libxkbcommon-x11-0`, `libx11-6`, `libxcursor1`, `libxrandr2`, `libxi6`),
  so `apt install ./rustytrade_*.deb` pulls a complete runtime.
- **RPM** (Fedora, RHEL 10+, openSUSE Tumbleweed / Leap 15.6+;
  x86_64/aarch64), built with `rpmbuild` from a minimal spec wrapping the
  prebuilt binary. Automatic dependency processing records the glibc symbols
  actually referenced; the `dlopen()`ed GUI libraries are declared as
  `Recommends` under both the Fedora (`libxkbcommon`,
  `libwayland-client`, …) and openSUSE (`libxkbcommon-x11-0`,
  `libwayland-client0`, …) package names — one RPM per architecture
  installs on all three families, and dnf/zypper resolve the weak
  dependencies per distro.
- **glibc baseline:** the Linux targets now build inside a `debian:12`
  container instead of on the Ubuntu 24.04 runners, so the binaries are
  linked against glibc 2.36 — the floor of the oldest supported distro
  (Debian 12). This is why the same `.deb`/`.rpm`/tarball runs on Debian 12
  through Ubuntu 26.04; RHEL 9 (glibc 2.34) is below the baseline and not
  supported.
- **Workflow shape:** the Linux builds move to a dedicated `build-linux` job
  (container + apt bootstrap of Rust 1.100 and `rpm`); the `release` job
  needs both jobs and uploads everything unchanged (all artifacts land in
  the same `dist/` layout with sibling `.sha256` files).
- The packaging steps were exercised end-to-end in a local `debian:12`
  container before merging (dpkg-deb control metadata, rpmbuild requires /
  recommends / file list).

## D-025 — Docker images: multi-arch GHCR publishing on a pinned `debian:13-slim`

**Decision:** the app is distributed as a multi-arch container image
(`ghcr.io/hgomez/rustytrade`, linux/amd64 + linux/arm64) built by a dedicated
`docker.yml` workflow, on the same principles as the native releases (D-024):

- **One pinned base, two stages.** Both stages of the `Dockerfile` use the
  same `debian:13-slim` base, pinned by the digest of its manifest list (like
  the `debian:12` build container in the release workflow), so the binary is
  compiled against exactly the glibc its runtime image ships. The build stage
  installs the same toolchain as the release workflow (Rust 1.100 via
  checksum-verified `rustup-init`, same SHA-256 values — the Dockerfile and
  `release.yml` must be bumped together); the runtime stage carries the
  binary plus the Wayland/X11 libraries winit `dlopen()`s — the same list as
  the `.deb` `Depends` (D-024) — and `ca-certificates` for the Yahoo HTTPS
  endpoints.
- **Native per-arch builds, manifest merge.** Each architecture builds on its
  own native runner (`ubuntu-24.04`, `ubuntu-24.04-arm`) — no QEMU emulation,
  which would make a Rust LTO build take an hour or more. Each job pushes its
  image to GHCR under a per-arch staging tag (`build-amd64`/`build-arm64`)
  and records its digest; the `publish` job merges the two digests into the
  final multi-arch manifest with `docker buildx imagetools create`. Tagging
  scheme: `X.Y.Z` + `latest` for a `vX.Y.Z` tag push, `edge` for a push to
  `main`. (Backfill: a manual `workflow_dispatch` with a `version` input
  tags the built image as that version + `latest`; a guard step refuses to
  build if `src/`/`Cargo.toml`/`Cargo.lock` differ from the matching
  `vX.Y.Z` tag — used to produce images for releases predating the
  workflow, without re-tagging or re-running the release workflow.)
- **Non-root runtime with persisted state.** The image runs as a dedicated
  user and points `XDG_CONFIG_HOME` at `/config`, so the existing
  config/state locations (src/config.rs, src/persist.rs) are mountable as a
  single volume. The image ships the release binary *without* Rune's
  `tooling` feature (D-019's headless CLI is a debug-build feature), so
  `--snap` runs are not available inside the container; CI therefore smoke
  tests the pushed image by resolving every shared library against the
  dynamic loader (`ld-linux --list`), the strongest display-free check.
- **Build cache.** The Docker build uses BuildKit cache mounts for the cargo
  registry/git/target directories and the workflow exports layers to the GHA
  build cache, so pushes to `main` only recompile what changed.
- **Security gate untouched.** The workflow uses only official GitHub
  actions (checkout, artifact upload/download) plus the preinstalled Docker
  CLI, so the Plumber allowlist (D-019) needed no change; GHCR login goes
  through `docker login --password-stdin` with the job's own token.

## D-026 — Window appearance: a `theme` setting (auto/light/dark/transparent) with a CLI override

**Decision:** the palette every window resolves is no longer hard-wired to the
system's light/dark preference: a `theme:` block in the config file
(`appearance: auto|light|dark|transparent` plus an `opacity: 0.0–1.0` for the
transparent case), overridable per run with `-theme`/`--theme` on the command
line:

- **One process-wide resolution.** `src/theme.rs` holds the
  `Appearance`/`Settings` types, the CLI parsing and the process-wide
  `OnceLock` installed once in `main` before any window opens (config value +
  CLI override, opacity clamped into 0.0..=1.0). The decision logic lives as
  pure functions on `Settings` (`dark`, `transparent`, `page_fill`,
  `window_options`, `color_scheme`), so unit tests cover every appearance
  without touching the global; only the `init` semantics (first install wins)
  is tested through it.
- **`auto` is exactly the previous behavior** (`cx.system_dark()`, Rune's
  portal/gsettings/KDE/GTK detection on Linux); `light`/`dark` force the
  palette *and* the native window chrome (`App::color_scheme`);
  `transparent` keeps the system palette (chrome follows the system) and
  paints the page fill at the configured opacity over a compositor-transparent
  window (`WindowOptions { transparent: true }`). Every window (watchlist,
  charts, news, quote sheets) goes through one `theme::decorate` helper so the
  options stay consistent, and every `Kit::neutral(cx.system_dark())` call
  site resolves through `theme::dark`.
- **The CLI flag is consumed by the app, not by Rune.** Rune's `--theme` flag
  is developer tooling: it is parsed from the command line only in debug
  builds (D-025), never in the release binary. The app therefore parses its
  own `-theme`/`--theme` (both `=value` and space forms) and strips the flag
  from the argument list before Rune and the windowed/headless detection see
  it; an unknown value warns on stderr and leaves the config value in effect
  (same fail-soft policy as the config file itself). The opacity is only
  configurable in the file.
- **Fills, not themes.** Only the page fill (the window's clear colour) goes
  translucent; every other surface keeps its theme colour, so `transparent`
  windows stay readable over any desktop — the desktop shows through the
  padding and the page, rows and panels keep their own translucent-on-page
  look. Composite transparency needs a compositor (on X11, a compositing
  window manager).

## D-027 — One quote window with tabs: the watchlist and quote sheets merge

**Date:** 2026-06 (approx.)

**Context.** The app had two window kinds showing the same kind of content: the
watchlist (one permanent window, symbols in the state file) and quote sheets
(one window per descriptor file, each a separate Rune app with its own fetch
cycle, menu bar and state-file entry). The duplication showed in the code
(`quote.rs` mirrored `main.rs`'s fetch/sort/add/remove logic) and in the UX
(many windows to place and restore, a text menu bar on each). Every mainstream
trading platform (TradingView, TWS, thinkorswim, Yahoo Finance, MetaTrader,
Bloomberg MON) models multiple watchlists as named lists switched by tabs or a
selector inside one panel — never as separate windows.

**Decision.**

- **One window, one concept "quote list".** `src/main.rs`'s `State` holds
  `lists: Vec<List>` + `active: usize`; `src/lists.rs` (new) defines `List`
  (name, descriptor path, rows, per-list fetch generation/pending) and the row
  model + sorting helpers both windows used to duplicate. The built-in
  watchlist is `lists[0]` (tab key `watchlist`, never closable, symbols
  persisted in the state file as before); further lists are descriptor-backed
  (tab key = descriptor path, deduplicated on open) or untitled and
  session-only until saved. `src/quote.rs` is deleted.
- **An icon toolbar replaces the menu bars.** A `rune_kit::Toolbar` with
  `IconButton`s — new list, open descriptor, new chart, save list, refresh —
  and a trailing `≡` pull-down (`Menu`) for the remaining global actions
  (refresh, save, save as, close list, quit). House-style stroke glyphs for
  what rune-kit's set lacks live in `src/icons.rs` (`REFRESH_ICON`,
  `SAVE_ICON`, `MENU_ICON`, `LIST_ICON`); the tab strip uses
  `rune_kit::shell::TabStrip` (horizontal, one tab per list, `•` marks a dirty
  list, close buttons on every tab but the watchlist's).
- **One refresh cycle for every list.** `start_refresh` walks all lists; each
  keeps its own `generation`/`pending` so late answers from an older cycle or
  a closed list are dropped; the 30 s timer re-arms when the last fetch of the
  cycle lands (total pending back to zero). The add-symbol input and row
  context menu target the active tab; the *New chart…* dialog and the
  suggestions dialog are unchanged (charts stay their own windows).
- **Persistence stays format-compatible.** The state file's `sheets` entries
  become "open lists" (just the descriptor path; the per-sheet `WindowBox`
  geometry is dropped — old files still load, unknown keys ignored, and a test
  pins that). `persist::set_open_lists(paths)` replaces the set on any
  tab-open/close/save-as (single dirty flag for both the watchlist symbols and
  the open-list set); the cross-app "sheet window closed" queue
  (`note_sheet_closed`/`take_closed_sheets`) disappears with the sheets'
  windows, and `on_quit` writes an authoritative full snapshot as before.

**Consequences.** One window to place and restore; no more duplicated
fetch/add/save logic between two state types; the sheet-per-descriptor window
geometry is gone (tabs share the one window's geometry); Rune's multi-window
machinery remains only for charts and news. The descriptor YAML format and the
state file's `watchlist`/`charts`/`news` sections are unchanged.

## D-028 — Named workspaces (MT4/Ninja style)

**Date:** 2026-06

**Context.** After unifying the quote windows (D-027), the app still had a single
implicit "session state". Trading platforms model a trading session as a
**workspace**: panels + layout + context, saveable and switchable by name.

**Decision.**

- The state file becomes `{ active, workspaces: { name → Workspace } }`, where
  `Workspace` is the former flat shape (watchlist, window geometry, open lists,
  charts, news). Pre-workspace flat files migrate into a `Default` workspace on
  load; a `Default` workspace always exists once the file is written.
- Every incremental save (`modify_on`) edits the **active** workspace; workspace
  management (upsert/set-active/delete) rewrites the whole file under the same
  save lock. Explicit-path `*_at` variants keep the functions unit-testable.
- Switching: snapshot the active workspace's panels in memory, close every
  chart/news window (and secondary panel), and let `poll` finalize when all the
  close hooks have drained — the closing windows' `remove_chart`/`remove_news`
  only ever touch the old (still active) workspace, whose slot is then rewritten
  from the snapshot — before the target workspace's panels reopen. This ordering
  makes the close hooks harmless without a global "switching" flag.
- Chart panels now save their `AnalysisToggles` with the range (immediately on
  toggle), so a workspace restores symbols, timeframes **and** indicators.

**Consequences.** Workspaces are cheap copies of panel sets; the app menu gains
Open/Delete/Save-as. Multi-screen layouts are remembered wherever the platform
reports placements (X11/macOS; Wayland still reports none).

## D-029 — Multiple Market Watch panels; shared window registries

**Date:** 2026-06

**Context.** In the workspace model, quotes live in *Market Watch* panels. The
toolbar's `+` (D-027's "new list") becomes "new panel", matching how traders run
several quote grids across screens.

**Decision.**

- `src/watch.rs` owns the Market Watch app, instantiable as the **primary**
  panel (the process's main window; hosts the workspace's watchlist and open
  lists) or **secondary** panels (own window, own tabs, own geometry). The
  primary drives restoration: its first polls open the workspace's charts, news
  windows and secondary panels; it is not closable (closing it would orphan the
  secondaries, whose apps Rune drives from the same event loop).
- Secondary panels persist as `Workspace.quotes: [{ id, window, lists }]`,
  writing by stable id (`watch-N`); closing one removes its entry (unless the
  app is quitting or a workspace switch is in flight). Their list edits save the
  entry's list set; the watchlist symbols stay written by the primary only.
- Window registries move to the modules that own the windows: charts get a
  global `HashMap<symbol, WindowHandle>` in `chart.rs` (so a symbol has exactly
  one chart window across all panels; the `CLOSED_CHARTS` queue dies — close
  hooks unregister directly), news keeps its registry and gains `close_all()`,
  panels keep theirs in `watch.rs`.

**Consequences.** One symbol = one chart window wherever the click came from;
workspace switches tear down and rebuild the full panel set; the descriptor
format and per-list behaviour are unchanged.

## D-030 — List renaming

**Date:** 2026-06

**Context.** Quote lists had fixed names: descriptor files carried their name,
the built-in watchlist was hard-coded to "Watchlist", untitled lists were
"Untitled".

**Decision.** Double-clicking a tab (or the app menu's *Rename list*) swaps the
title for an inline editor (rune-kit's `TabItem::editor`), prefilled and
committed on Enter; selecting another tab cancels. Persistence follows the
list's kind: a descriptor-backed list saves its file immediately (the name is
the descriptor's `name` field), the built-in watchlist persists a new
`Workspace.watchlist_name` (absent = the default, keeping old files valid), and
untitled lists stay session-only (nothing to persist until *Save as*). An empty
name cancels.

**Consequences.** Renames are crash-safe for descriptors and the watchlist; the
tab title, the panel's title row and the table's accessible name all derive
from `List.name`.

## D-031 — Charts and news as panes inside the workspace window

**Date:** 2026-06

**Context.** Charts and news opened one OS window per symbol (D-027 kept them
windowed); the user asked for them inside the workspace window, in a tiling or
tabbed layout, configurable per window.

**Decision.** Three-phase migration to embedded panes, one Rune window holding
everything (a Rune app has one state per window, so the host panel owns the
panes' sub-states):

1. **News as panes** (this entry's step 1): `news.rs` becomes a pane model +
   routed view — `NewsState` drops its window app (handle, placement hooks,
   poll), background fetches land through a `NewsHost` seam implemented by the
   host window, and the view routes its actions through `NewsRoutes<S>`
   closures, keeping the module decoupled from the host's state type. The
   panel's body splits (`SplitPane`, draggable divider, ratio in memory until
   the layout step) between the quote list and a pane area: a `TabStrip` of
   panes over the shown one, one pane per symbol (a repeated open activates).
   The primary panel persists its pane set in `Workspace.news` (symbols only);
   secondary panels' panes are session-only until the layout step. Chart
   windows' *News* button queues `news::request_open`, drained by the primary's
   poll.
2. **Charts as panes** (done): the same treatment for `chart.rs` — a
   `ChartHost` seam (candle fetches land through an `Arc`'d host), a
   `ChartProject<S>` projector re-routing every interaction (canvas
   drag-select, crosshair, range picker, custom period, Analysis menu overlay
   mounted in the host's layer, Escape on the pane root) through the host's
   state type, with a detached fallback state absorbing events for panes
   closed mid-interaction. The chart window registry is gone; the standalone
   `--chart` window keeps its own identity-project view.
3. **Functional zones** (done, replacing the three per-window layout modes
   planned here): the pane area splits between **chart tiles** (one tile per
   chart, all visible — one column up to two charts, two columns beyond, each
   column a vertical `SplitPane` stack) and a **news column** (tab strip over
   one visible article, folding away when no news pane is open). The dividers
   are draggable; the two ratios (`list` share, `charts` share of the panes
   side) persist in the workspace (`pane_ratios`, primaries) and in each
   secondary's `quotes[]` entry. The Tabs/Tiled/Split modes and the
   `config.yaml` `layout:` key sketched here were dropped — the zoned layout
   covers their use cases better.

**Consequences.** One window per workspace again; the close-and-wait machinery
of workspace switches shrinks to charts-while-they-are-windows and secondary
panels; window geometry for charts/news is replaced by pane layout (ratios,
tab order) once the layout step lands; `--chart SYMBOL` stays for debugging.
