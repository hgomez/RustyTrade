# RustyTrade

![RustyTrade](docs/RustyTrade.webp)

[![Rust CI](https://github.com/hgomez/RustyTrade/actions/workflows/ci.yml/badge.svg)](https://github.com/hgomez/RustyTrade/actions/workflows/ci.yml)
[![Plumber Score](https://score.getplumber.io/github.com/hgomez/RustyTrade.svg)](https://score.getplumber.io/github.com/hgomez/RustyTrade)

A simple, spreadsheet-style market quote viewer for desktop, built with the
[Rune](https://github.com/anomalyco/rune) GPU-rendered UI framework and live quotes
from [Yahoo Finance](https://finance.yahoo.com/).

![RustyTrade watchlist](docs/screenshot.png)

## Features

- **Spreadsheet-style watchlist**: sortable columns, resizable columns, zebra rows,
  keyboard navigation — powered by `rune_kit::Table` (virtualised, accessible).
- **One chart window per symbol**: press `g` on the selected (or arrow-navigated)
  row — or the row-leading chart glyph — and the symbol's chart opens as a **pane
  of the workspace window** (next to the news panes); plotting another quote adds
  another pane, and `g` on an already-plotted symbol brings its pane forward. Each chart has a
  smoothed close-price line with a gradient area fill (drawn on with an animation when
  data arrives), low/high and range-change footer, drawn on a Rune `canvas`. The
  crosshair snaps to the nearest candle with a halo dot, and the hovered price replaces
  the nearest axis label. Press and drag with the left button to select a period — a
  band shows the span, releasing zooms to it, and `Esc` restores the previous range.
  The line is smoothed by default (`chart_line: straight` in
  the config file restores straight segments). Ranges: `1D`, `5D`, `1M`, `6M`, `YTD`,
  `1Y`, `5Y`, or a custom
  period (`YYYY-MM-DD` from/to, granularity chosen from the span).
- **Price-action analyses**: an *Analysis* pull-down menu on each chart window, with one
  checkbox item per overlay — support/resistance levels (green below the price, red
  above, from clustered swing pivots), a regression trend channel, candlestick patterns
  (hammer, shooting star, bullish/bearish engulfing) marked on the plot with the latest
  ones listed and dated in a footer strip, and chart patterns — reversal figures (head
  and shoulders, double top/bottom) and continuation figures (ascending, descending and
  symmetrical triangles, flags, pennants, cup and handle) drawn as outlines with their
  neckline, also listed in the footer. Toggling an item applies it immediately without
  closing the menu. When levels, the channel, figures or the Fibonacci grid are on,
  the price scale widens to the wick extremes so they always fit the plot.
- **Volume histogram** (D-023): traded volume per candle as a bar chart at the bottom
  of the plot (green on an up close, red on a down close, scaled to the series'
  maximum), to gauge how much conviction backs a move; the footer shows the latest
  candle's volume relative to the series' average (`Vol ×2.3`). Series without volume
  data (indices, currencies) draw no bars.
- **Fibonacci retracements** (D-023): the 38.2 %, 50 % and 61.8 % ratios projected
  between the series' dominant swing (absolute low ↔ high, time-ordered so the trend
  direction is known), drawn as horizontal lines over the plot; the footer shows
  their prices.
- **Mathematical indicators** (D-022), in the same menu: moving averages (SMA 20/50/200
  + EMA 12/26, with golden/death cross markers on the SMA 50 × SMA 200 crossovers),
  Bollinger bands (20, ±2σ, envelope filled), Ichimoku Kinko Hyo (Tenkan, Kijun, cloud
  between the Senkou spans, Chikou) — all overlaid on the price plot; RSI (14) and MACD
  (12, 26, 9) get their own oscillator panes below the price plot (30/70 zones for RSI,
  histogram + signal line for MACD). A muted footer strip shows each enabled
  indicator's latest value.
- **Standalone chart runs** (debugging/snapshots): `cargo run -- --chart MSFT --snap
  chart.png` opens just that chart window.
- **Crosshair inspection** (Yahoo/Google-Finance style): move the pointer over the plot
  and a crosshair snaps to the nearest candle — hairlines, a highlighted dot, and a
  price/date readout in the header follow the cursor.
  ![Chart](docs/chart.png)
- **Live quotes from Yahoo Finance**: price, change, change %, day low/high, currency
  and name, via the public `v8/finance/chart` endpoint (no API key required). All
  market data (quotes, charts, news) flows through a single `MarketProvider` trait
  (`src/provider.rs`); Yahoo Finance is the current implementation (`src/yahoo.rs`)
  and further sources can be added behind the same seam.
- **Auto-refresh every 30 seconds**, with a manual *Refresh* toolbar icon and a status line
  showing the last update time.
- **Add and remove symbols**: type a ticker (e.g. `AAPL`, `^FCHI`, `BTC-EUR`) and press
  *Add* or Enter — the symbol is checked against Yahoo first, so a bogus code (e.g.
  `SGO`) is never added: you get a "did you mean" list instead (search by label works
  too — type "microsoft" and pick `MSFT`). Each row starts with chart and newspaper
  glyphs that open the symbol's chart and news windows. To remove symbols, select
  them in the table (or arrow onto one) and press `Delete` — a confirmation dialog
  asks before removing.
- **Workspace-based UI** (D-027/D-028/D-029, MT4/Ninja style): the app is a set of
  panels over named **workspaces**.
  - **Market Watch panels**: the primary panel hosts the built-in watchlist
    (permanent first tab) plus any number of descriptor-backed or untitled lists as
    tabs; the toolbar's `+` opens additional **Market Watch panels** — their own
    windows with their own tabs, geometry and open lists, persisted in the
    workspace. A shared registry keeps one chart window per symbol across panels.
  - **Toolbar**: *New Market Watch panel* (`+`), *Open descriptor…* (folder),
    *New chart…* (line chart), *Save list* (disk) and *Refresh now* (circular
    arrow), with a trailing *≡* menu: *Refresh now*, *New list*, *New Market Watch
    panel*, *Save list*, *Save list as…*, *Close list*, *Open/Delete workspace*,
    *Save workspace as…* and *Quit*. The add-symbol input targets the active tab;
    every list refreshes every 30 s; a dirty list shows a `•` on its tab.
    `Ctrl+S` saves the active list's descriptor, `Ctrl+Shift+S` saves it under a
    new name, `Ctrl+W` closes its tab (never the watchlist), `Ctrl+R` refreshes,
    `Ctrl+Q` quits (`Cmd` on macOS). The table owns the keyboard from launch:
    arrows move the row cursor, **`g`** plots the cursored row's chart, **`n`**
    opens its news window, **Delete** asks to remove it — no click needed, and
    the chart/news windows open without stealing the focus.
  - **List renaming**: double-click a tab (or *≡ → Rename list*) to rename the
    list in place. Descriptor-backed lists save their file immediately; the
    built-in watchlist's name persists in the workspace; untitled lists are
    session-only.
  - **Zoned pane area** (D-031): the window splits between the quote list, the
    **chart tiles** (one tile per chart, all visible — one column up to two
    charts, two columns beyond) and a **news column** (one article at a time,
    folding away when no news pane is open). The dividers are draggable and the
    zones' widths persist in the workspace.
  - **Named workspaces**: the `≡` menu lists *Open workspace: {name}* and *Delete
    workspace: {name}* items plus *Save workspace as…*. Switching snapshots the
    current panels, closes every chart/news/panel window, then restores the target
    workspace's panels — watchlist, open lists, panel windows, charts (with their
    ranges **and analysis overlays**, D-028) and news.
- **Descriptor-backed lists**: a descriptor is a named YAML file with a list of
  symbols (`name:`, `symbols:`). Open one with the toolbar's folder icon (XDG portal
  file chooser) or start an untitled list with the `+` icon and save it to a
  descriptor with the disk icon (asking where the first time). Open lists are saved
  to the session state and reopen as tabs at launch.
- **Configurable chart axis**: the price axis sits on the left by default; set
  `chart_y_axis: right` in the config file (see below) to move it to the right.
- **Persistent chart ranges**: each chart window remembers its selected range (and
  applied custom period) in the state file, so reopening the app restores the charts
  on the range they were last shown with.
- **News windows with an in-app reader**: press the newspaper glyph at the start of
  a watchlist row, or the *News* button in a chart window — a dedicated
  window lists the symbol's recent Yahoo Finance stories (title, publisher, UTC
  date/time). Clicking a headline opens the article **in the window** (readable text
  extracted from the page, scrollable) with *← Headlines* to go back and a *Browser*
  button when you want the original page. The list refreshes on open, on demand, and
  every five minutes. Open news windows are saved to the session state (with their
  position where the platform reports one) and reopen at launch.
- **Persistent session state (workspaces)**: the state file holds named workspaces,
  each remembering the watchlist, the primary panel's geometry, its open lists, the
  secondary Market Watch panels, the open chart windows (with position, range,
  custom period and overlays) and the news windows. The active workspace and its
  panels are restored at launch. The file lives at
  `$XDG_CONFIG_HOME/rustytrade/state.yaml` (or `$HOME/.config/rustytrade/state.yaml`,
  overridable with `RUSTYTRADE_STATE`); pre-workspace files migrate into a `Default`
  workspace on first load. On Wayland, compositors own window positions, so which
  windows were open is restored but positions are not.
- **Clear error reporting**: network or parse failures are shown inline on the row,
  never silently swallowed.
- Light and dark themes following the system preference (`Kit::neutral`), or a
  forced appearance — `light`, `dark` or `transparent` (with a configurable page
  opacity) — from the config file or `-theme` on the command line.

Default watchlist: `AAPL`, `MSFT`, `NVDA`, `GOOGL`, `AMZN`, `TSLA`, `^FCHI`, `BTC-EUR`.

## Configuration

`$XDG_CONFIG_HOME/rustytrade/config.yaml` (or `$HOME/.config/rustytrade/config.yaml`,
overridable with `RUSTYTRADE_CONFIG`) is created with commented-out defaults on the
first interactive launch and then hand-edited — the app never rewrites it, unlike the
session state file (`state.yaml`), which the app manages. Missing keys and
missing files mean defaults; an invalid file falls back to defaults with a note on
stderr.

To restore window positions on a Wayland desktop, change the backend line to
`backend: x11` (see the file's comments).

```yaml
# Which side of the plot a chart's price axis sits on: left (default) or right.
chart_y_axis: left

# Windowing backend: auto (default) or x11.
# Wayland cannot observe or set window positions (a protocol limitation), so
# `x11` runs the app under XWayland, where window positions are restored
# between sessions. Requires XWayland (DISPLAY).
backend: auto

# How a chart's close-price line is drawn: smooth (default) or straight.
chart_line: smooth

# Window appearance: auto (follow the system's light/dark preference, the
# default), light, dark, or transparent (system palette over a translucent
# page fill — the desktop shows through).
theme:
  appearance: auto
  # Page fill opacity for transparent windows, 0.0 (invisible) to 1.0 (opaque).
  opacity: 0.85
```

The same setting can be forced per run from the command line, overriding the
config file: `rustytrade -theme dark` (or `--theme`, with `=` or a space; the
opacity only comes from the config file).

## Requirements

- Rust (stable, edition 2024).
- Linux: `libxkbcommon-devel` and `libwayland-devel` (Fedora: `sudo dnf install
  libxkbcommon-devel wayland-devel`; Debian/Ubuntu: `apt-get install libxkbcommon-dev
  libwayland-dev`). A Vulkan driver (e.g. `mesa-vulkan-drivers`) for GPU rendering;
  headless `--snap` runs need neither a display nor XKB.

## Packages

Releases ship native Linux packages built from the same binaries as the tarballs:
`.deb` for Debian 12/13 and Ubuntu 24.04/26.04 LTS, `.rpm` for Fedora, RHEL 10+ and
openSUSE Tumbleweed / Leap 15.6+ (amd64/arm64). Grab them from the
[releases page](https://github.com/hgomez/RustyTrade/releases) and install with your
distro's package manager (`apt install ./rustytrade_*.deb`, `dnf install
./rustytrade-*.rpm` or `zypper install ./rustytrade-*.rpm`); the packages depend on
the Wayland/X11 runtime libraries they need. See [BUILD.md](BUILD.md) for details.

## Docker

Multi-arch container images (linux/amd64 + linux/arm64) are published on GHCR from
a `debian:13-slim` base:

```sh
docker run --rm ghcr.io/hgomez/rustytrade:latest   # latest release
# tags: X.Y.Z (per release), latest, edge (main branch)
```

The image runs the GUI app, so it needs a display: pass through your Wayland/X11
socket and a GPU device, e.g. on a Wayland host

```sh
docker run --rm \
  -e XDG_RUNTIME_DIR=/runtime -e WAYLAND_DISPLAY=$WAYLAND_DISPLAY \
  -v $XDG_RUNTIME_DIR/$WAYLAND_DISPLAY:/runtime/$WAYLAND_DISPLAY \
  --device /dev/dri \
  -v rustytrade-config:/config \
  ghcr.io/hgomez/rustytrade:latest
```

Configuration and state are read from `$XDG_CONFIG_HOME/rustytrade/`
(`/config` inside the image) — mount a volume there to persist the watchlist
across container restarts. Note that the image ships the release binary, which
does not include Rune's headless tooling: `--snap` runs are a debug-build
feature (see [Headless verification](#headless-verification)). The image is
built and published by [`.github/workflows/docker.yml`](.github/workflows/docker.yml)
(see [BUILD.md](BUILD.md) for building it locally).

## Build and release

See [BUILD.md](BUILD.md) for build prerequisites, the release checklist and the
GitHub release process.

## Build and run

```sh
cargo run
```

The first build compiles the Rune framework from the pinned git revision and takes a
few minutes.

## Headless verification

Debug builds include Rune's headless CLI. Render a PNG and dump the element tree
without opening a window:

```sh
cargo run -- --snap target/rustytrade.png --tree target/rustytrade.tree
```

## Tests

```sh
cargo test           # unit + headless runtime tests
cargo test -- --ignored   # includes live Yahoo Finance network tests
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

After dependency changes, clean the stale build artifacts cargo leaves in `target/`
with [`cargo-crush`](https://crates.io/crates/cargo-crush) (`cargo install cargo-crush
--locked`, then `cargo crush gc`; `cargo crush test`/`clippy` wrap those commands the
same way).

## Troubleshooting

- **Window positions are not restored (Wayland)**: the Wayland protocol exposes no
  global window coordinates to applications, so positions cannot be observed — window
  *sizes* and maximized state are still saved and restored. To get full position
  persistence, set `backend: x11` in the config file (the app re-executes itself under
  XWayland), or run it once with `env -u WAYLAND_DISPLAY cargo run`.
- **`first frame took … ms (setup …)` at startup** (debug builds only): a per-window
  startup-perf hint. Our `main` does almost nothing before `run` (a warm run shows a
  ~150 ms setup); a multi-second setup is a cold start after a build (page/font caches).
  The chart window is created hidden and shown on the first `g`/glyph press, so its
  first frame reports the time since launch. `RUNE_PERF_WARN=0` silences these messages.
- **`Tx::live_only … view built something else`**: means a view text changes on its own
  (clock-derived). Fixed by keeping the status line's last-update time as state set at
  refresh completion; if you add time-dependent view text, derive it from state, not
  from `Instant::elapsed()` at view time.

## Project layout

| Path | Purpose |
| --- | --- |
| `src/main.rs` | App state (quote lists + tabs), toolbar, view, refresh scheduling (`poll`), tests |
| `src/lists.rs` | The `List` model behind each tab (rows, descriptor save/load, sorting) |
| `src/icons.rs` | House-style stroke glyphs for the toolbar and tab icons |
| `src/config.rs` | User-editable YAML config file (`config.yaml`); defaults on invalid input |
| `src/theme.rs` | Window appearance (`auto`/`light`/`dark`/`transparent`) and `-theme` override |
| `src/provider.rs` | The `MarketProvider` trait and domain types (`Quote`, `Candle`, …) |
| `src/yahoo.rs` | Yahoo Finance implementation of `MarketProvider`, parsing + fixtures tests |
| `src/sheet.rs` | The `rune_kit::Table` spreadsheet view (the active tab's rows) |
| `src/descriptor.rs` | YAML quote-list descriptor files (name + symbols); load/save |
| `src/persist.rs` | YAML state file (watchlist, open lists, chart/news windows); save/load |
| `src/news.rs` | Per-symbol news windows with an in-app article reader |
| `src/chart.rs` | The chart window app (`--chart SYMBOL` runs it standalone) with the price-action overlays |
| `src/analysis.rs` | Pure price-action, chart-pattern and indicator analysis over a candle series |
| `src/time.rs` | UTC date helpers with round-trip tests |
| `Dockerfile`, `.dockerignore` | The two-stage container build on a digest-pinned `debian:13-slim` (D-025) |
| `.github/workflows/docker.yml` | Multi-arch (amd64/arm64) image build and GHCR publish |
| `docs/DECISIONS.md` | Architecture decision records |
| `AGENTS.md` | Conventions for coding agents working on this repo |

## Rune pin

Rune is pinned to the `dev` branch by commit SHA in `Cargo.toml`, together with the
`[patch.crates-io]` block required by Rune's own manifest (see
[Depending on Rune](https://github.com/anomalyco/rune/blob/dev/crates/rune/README.md#depending-on-rune)).
To bump: pick the new `dev` commit, set it on `rune`, `rune-kit` and every patch line,
then run `cargo check` and watch for "Patch … was not used" warnings.

## License

MIT. Rune is MIT © Anomaly; quotes are served by Yahoo Finance and are for
informational use only — not investment advice.
