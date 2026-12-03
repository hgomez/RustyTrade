//! RustyTrade: a spreadsheet-style market quote viewer.
//!
//! The UI is workspace-based (MT4/Ninja style): one or more Market Watch panels
//! (`src/watch.rs`, tabbed quote lists) plus chart and news windows per symbol, all
//! persisted as named workspaces in the state file. This binary wires the modules,
//! applies the windowing backend and runs the primary Market Watch panel.

#![forbid(unsafe_code)]

mod analysis;
mod chart;
mod config;
mod descriptor;
mod icons;
mod lists;
mod news;
mod persist;
mod provider;
mod sheet;
mod theme;
mod time;
mod watch;
mod yahoo;

pub use lists::{Row, RowCell};

/// Symbols shown on first launch.
pub(crate) const DEFAULT_WATCHLIST: [&str; 8] = [
    "AAPL", "MSFT", "NVDA", "GOOGL", "AMZN", "TSLA", "^FCHI", "BTC-EUR",
];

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

    // Quote window: one app with its own state and poll-driven refresh. Chart
    // windows are opened on demand, one per symbol, through `rune::open_window`.
    if !is_headless(&args) {
        config::ensure_default_file();
    }
    // The primary Market Watch panel: the app's main window. It drives everything —
    // restored charts, news windows and secondary panels open from its first polls.
    let live = !is_headless(&args);
    let mut app = watch::app_for(watch::Panel::Primary, live);
    if live {
        let (_, saved_workspace) = persist::load_active().unwrap_or_else(|| {
            (
                persist::DEFAULT_WORKSPACE.to_string(),
                persist::Workspace::default(),
            )
        });
        if let Some(window) = saved_workspace.watchlist_window
            && !window.is_unset()
        {
            app = app.window_placement(window.as_placement());
        }
    }
    app.run();
}
