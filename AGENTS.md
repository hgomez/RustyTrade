# AGENTS.md — Conventions for coding agents

Guidelines for any coding agent (or human) working in this repository. Read this file
before making changes, and keep it accurate.

## Language and tone

- **Everything in English**: code, identifiers, comments, commit messages, UI strings
  and all documentation (`README.md`, `docs/DECISIONS.md`, this file).
  Internationalisation is deferred (see `docs/DECISIONS.md` D-007); do not introduce
  non-English strings.

## No implementation without the user's GO

- Before implementing anything (code, docs, configuration), present what you intend
  to do and **wait for the user's explicit GO**. Ask again whenever the request is
  ambiguous or a design choice needs settling. Only the user's explicit approval
  (“go”, “yes”, or an equivalent) unlocks implementation; this rule covers every
  change, including documentation and commit/push/PR steps (see also Git below).

## Documentation upkeep (mandatory)

Update the docs with **every** behaviour-changing commit:

- `README.md` — features, requirements, commands; keep it matching reality.
- `docs/DECISIONS.md` — append an ADR entry (D-00N, newest last) for any significant
  or non-obvious decision: framework pins, data sources, threading model, scheduling,
  theming. Update existing entries instead of adding near-duplicates.
- `AGENTS.md` — when conventions change or a new project-specific rule appears.

## Rune framework rules

- Rune is pinned by commit SHA of its `dev` branch in `Cargo.toml`, together with the
  mirrored `[patch.crates-io]` block (same URL, same rev, on every Rune line). When
  bumping, copy Rune's current `[patch.crates-io]` table at that rev, set all lines to
  the new rev, run `cargo check`, and confirm there are no
  "Patch … was not used in the crate graph" warnings.
- Do not add UI dependencies (egui, iced, slint, …); the UI is Rune + `rune-kit`.
- Follow Rune idioms: `#![forbid(unsafe_code)]` at crate root; `State` + `view(s, cx)`
  pattern; background work on threads landing via `AppHandle::update`; timers via
  `Tx::wake_after`; blocking work never inside `poll` or handlers (Rune warns above
  8 ms). Reference implementations live in Rune's `examples/` (`hello`, `todo`,
  `fetch`, and the `rune-kit` `table` example).

## Code standards

- Format with `cargo fmt`; keep `cargo clippy --all-targets -- -D warnings` and
  `cargo test` green before declaring any change done.
- No `unwrap()`/`expect()` outside tests; fallible code returns `Result` and errors
  are surfaced to the user (per-row error cells), never swallowed.
- No hardcoded secrets (none needed: the Yahoo endpoint is unauthenticated).
- Prefer the standard library; add dependencies only with a clear rationale and a
  `docs/DECISIONS.md` entry when the choice is architectural.
- **Clean stale build artifacts after dependency changes** with `cargo-crush`:
  cargo never deletes superseded units from `target/`, so every dependency bump,
  feature change or toolchain update leaves obsolete copies behind (this repo's
  `target/` easily reaches several GB). After any `Cargo.toml`/`Cargo.lock` change,
  run `cargo crush gc`; heavier commands can be wrapped instead (`cargo crush test`,
  `cargo crush clippy --all-targets`, …). Install once with
  `cargo install cargo-crush --locked` (Unix only, Rust ≥ 1.89 — matches CI's
  ubuntu runners and the pinned toolchain). `cargo crush analyze` additionally
  reports build-size warnings worth acting on.
- Tests accompany every behaviour change, including edge and error paths. Headless
  runtime tests use `rune::Runtime` with `Env::new(..)` and assert on
  `rt.elements()`; network tests are `#[ignore]`-marked and run explicitly.

## Verification checklist

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- --snap target/rustytrade.png --tree target/rustytrade.tree   # headless render + element dump
cargo crush gc   # after dependency changes: delete stale target/ units (see Code standards)
```

## Project layout

- `src/main.rs` — binary wiring: backend selection, theme init, and running the
  primary Market Watch panel.
- `src/watch.rs` — the Market Watch panel app: state (quote lists behind the
  window's tabs), icon toolbar and tab strip, view, scheduling, panel registry
  (`+` opens secondary panels) and tests.
- `src/chart.rs` — the chart window app (`--chart SYMBOL` runs it standalone) with
  the price-action overlays, and the shared open-chart registry (one chart window
  per symbol across all panels).
- `src/lists.rs` — the `List` model behind each tab (name, descriptor path, rows,
  per-list fetch state) with row sorting, descriptor save and unit tests.
- `src/icons.rs` — house-style stroke glyphs for the toolbar (refresh, save, menu)
  and the lists' tab icon.
- `src/config.rs` — user-editable YAML config file (`config.yaml`: chart axis side,
  windowing backend, chart line, theme); defaults on missing/invalid input, unit
  tests over explicit paths.
- `src/theme.rs` — window appearance: `auto|light|dark|transparent` palette setting
  with page opacity for transparent windows, `-theme`/`--theme` CLI override parsing,
  and the process-wide resolution every window uses (D-026), unit tested.
- `src/provider.rs` — the `MarketProvider` trait (the seam between the UI and the
  data source), domain types (`Quote`, `Candle` with OHLC, `Range`, `NewsItem`,
  `SymbolMatch`),
  the `provider()` accessor, and the source-agnostic article reader
  (`fetch_article`/`extract_article`) with unit tests.
- `src/yahoo.rs` — the Yahoo Finance implementation of `MarketProvider` (quotes +
  candle series via `v8/finance/chart`, symbol search and news via `v1/finance/search`)
  and parsing; fixtures-based unit tests.
- `src/sheet.rs` — the `rune_kit::Table` view of the active tab's rows: cells and the
  row-leading chart/news action glyphs.
- `src/descriptor.rs` — YAML quote-list descriptor files (name + symbols); load/save
  with unit tests.
- `src/persist.rs` — YAML state file: named workspaces (watchlist + the primary
  panel's geometry and open lists + secondary panels + open chart/news windows,
  with each chart's saved range/overlays); save/load with explicit-path internals
  covered by unit tests.
- `src/news.rs` — the shared `NEWS_ICON` newspaper glyph and per-symbol news windows
  with an in-app article reader.
- `src/chart.rs` — the `CHART_ICON` line-chart glyph and the chart window app, one per
  symbol (`--chart SYMBOL` runs it standalone), with the independently toggleable
  price-action overlays (supports/resistances, trend channel, candlestick patterns,
  D-020).
- `src/analysis.rs` — pure price-action, chart-pattern and indicator analysis over a
  candle series: swing pivots, support/resistance level clustering, linear-regression
  channel, candlestick patterns, reversal/continuation chart figures, and SMA/EMA,
  RSI, MACD, Bollinger, Ichimoku with crossover detection, Fibonacci retracements and
  relative volumes (D-020/D-021/D-022/D-023), with unit tests.
- `src/time.rs` — UTC date helpers with round-trip tests.
- `Dockerfile`, `.dockerignore` — the two-stage container build on a digest-pinned
  `debian:13-slim` (D-025); rustup-init checksums stay in sync with the release
  workflow's `build-linux` job.
- `.github/workflows/docker.yml` — multi-arch (amd64/arm64) image build and GHCR
  publish (`edge` from `main`, `X.Y.Z`+`latest` from `vX.Y.Z` tags).
- `docs/DECISIONS.md` — architecture decision records.

## Git

- Every change goes through a dedicated branch and a pull request — never commit
  directly to the default branch, even with prior agreement. Stacked PRs are fine when
  a change builds on an unmerged one (base the PR on the unmerged branch; GitHub
  retargets it to the default branch after the base merges).
- Conventional Commits (`feat:`, `fix:`, `docs:`, `chore:`), small and atomic; commit
  messages in English.
