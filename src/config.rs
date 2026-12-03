//! User-editable application configuration.
//!
//! The file lives at `$XDG_CONFIG_HOME/rustytrade/config.yaml` (or
//! `$HOME/.config/rustytrade/config.yaml`), overridable with `RUSTYTRADE_CONFIG` —
//! next to the state file, but separate from it: the state file is machine-written
//! (session persistence, D-010) while this one is hand-edited by the user and never
//! written by the app. A missing file means defaults; a file that exists but cannot
//! be read or parsed falls back to defaults with the reason on stderr, so a bad
//! setting never blocks the app from starting.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::theme::{self, Appearance};

/// Which side of the plot a chart's price axis (gridline labels) sits on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum YAxisSide {
    /// Left of the plot (the default).
    #[default]
    Left,
    /// Right of the plot.
    Right,
}

/// Which windowing backend to use: `auto` (default) or `x11`.
///
/// Wayland cannot observe (or set) window positions — the protocol exposes no
/// global coordinates to clients — so `x11` opts into XWayland, where window
/// placements are reportable and session persistence works fully.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    #[default]
    Auto,
    X11,
}

/// How a Market Watch panel arranges its panes (charts, news) inside the pane
/// area. One setting per panel window; the config file sets the default for new
/// panels, and the app menu switches a panel at runtime.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    /// A tab strip over one visible pane (one pane at a time).
    #[default]
    Tabs,
    /// Every pane visible at once in an even split tree.
    Tiled,
    /// Two columns of tab strips (two panes visible at once).
    Split,
}

/// How a chart's close-price line is drawn: a smoothed spline (default) or the
/// straight-segment polyline through the closes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChartLine {
    /// Catmull-Rom spline through the closes (the default).
    #[default]
    Smooth,
    /// Straight segments between the closes.
    Straight,
}

/// The whole application configuration. Unknown keys are ignored (forward
/// compatibility); missing keys keep their defaults.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct Config {
    /// Which side of the plot the chart's price axis sits on (default: left).
    #[serde(default)]
    pub chart_y_axis: YAxisSide,
    /// Windowing backend (default: auto — Wayland when available).
    #[serde(default)]
    pub backend: Backend,
    /// How the chart line is drawn (default: smooth).
    #[serde(default)]
    pub chart_line: ChartLine,
    /// Window appearance: palette and page translucency (default: auto).
    #[serde(default)]
    pub theme: ThemeConfig,
    /// How Market Watch panels arrange their panes (default: tabs).
    #[serde(default)]
    pub layout: Layout,
}

/// The config file's `theme:` block: which appearance the windows use and, for
/// `transparent`, the page fill's opacity (0.0–1.0, clamped). Converted into the
/// process-wide [`theme::Settings`] once at startup.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ThemeConfig {
    /// `auto` (follow the system), `light`, `dark` or `transparent`.
    #[serde(default)]
    pub appearance: Appearance,
    /// Page fill opacity for `transparent` windows.
    #[serde(default = "default_theme_opacity")]
    pub opacity: f64,
}

fn default_theme_opacity() -> f64 {
    f64::from(theme::DEFAULT_OPACITY)
}

impl Default for ThemeConfig {
    fn default() -> Self {
        ThemeConfig {
            appearance: Appearance::Auto,
            opacity: default_theme_opacity(),
        }
    }
}

impl From<ThemeConfig> for theme::Settings {
    fn from(config: ThemeConfig) -> Self {
        theme::Settings {
            appearance: config.appearance,
            opacity: config.opacity as f32,
        }
    }
}

/// The config file's path (`RUSTYTRADE_CONFIG` overrides the default config location).
fn path() -> PathBuf {
    if let Some(override_path) = std::env::var_os("RUSTYTRADE_CONFIG") {
        return PathBuf::from(override_path);
    }
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    config_dir.join("rustytrade").join("config.yaml")
}

/// Reads a config file: defaults when it does not exist; a file that exists but
/// cannot be read or parsed falls back to defaults with the reason on stderr.
fn load_at(path: &Path) -> Config {
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_yaml::from_str::<Config>(&text) {
            Ok(config) => config,
            Err(error) => {
                eprintln!(
                    "rustytrade: ignoring invalid config file {}: {error}",
                    path.display()
                );
                Config::default()
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Config::default(),
        Err(error) => {
            eprintln!(
                "rustytrade: ignoring unreadable config file {}: {error}",
                path.display()
            );
            Config::default()
        }
    }
}

/// Reads the application configuration.
pub fn load() -> Config {
    load_at(&path())
}

/// A commented default config, written once when no file exists so the settings
/// are discoverable. Every key is commented out: an effective default is a
/// missing key.
const DEFAULT_TEMPLATE: &str = "\
# RustyTrade configuration. Hand-edited; the app never rewrites this file.\n\
# Delete a key (or comment it out) to fall back to its default.\n\
\n\
# Which side of the plot a chart's price axis sits on: left (default) or right.\n\
#chart_y_axis: left\n\
\n\
# Windowing backend: auto (default) or x11.\n\
# Wayland cannot observe or set window positions (a protocol limitation), so\n\
# `x11` runs the app under XWayland, where window positions are restored\n\
# between sessions. Requires XWayland (DISPLAY).\n\
#backend: auto\n\
\n\
# How a chart's close-price line is drawn: smooth (a spline through the\n\
# closes, the default) or straight (segments between the closes).\n\
# How Market Watch panels arrange their panes: tabs (one pane at a\n\
# time), tiled (all panes in a split tree) or split (two columns of\n\
# tab strips).\n\
#layout: tabs\n\
\n\
#chart_line: smooth\n\
\n\
# Window appearance: auto (follow the system's light/dark preference, the\n\
# default), light, dark, or transparent (system palette over a translucent\n\
# page fill — the desktop shows through).\n\
#theme:\n\
#  appearance: auto\n\
#  # Page fill opacity for transparent windows, 0.0 (invisible) to 1.0 (opaque).\n\
#  opacity: 0.85\n\
\n\
# The same setting can be forced per run from the command line, overriding the\n\
# config file: rustytrade -theme dark (or --theme, with `=` or a space).\n";

/// Writes [`DEFAULT_TEMPLATE`] to the config path when no file exists (a file
/// created in between is never clobbered). Errors surface on stderr, never
/// block the app: the config is optional by design.
pub fn ensure_default_file() {
    if let Err(error) = ensure_default_file_at(&path()) {
        eprintln!("rustytrade: {error}");
    }
}

/// The explicit-path body of [`ensure_default_file`].
fn ensure_default_file_at(path: &Path) -> Result<(), String> {
    use std::io::Write;

    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(file) => file,
        // The file exists (or was created in between): leave it alone.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Ok(()),
        Err(e) => {
            return Err(format!(
                "cannot create the default config {}: {e}",
                path.display()
            ));
        }
    };
    file.write_all(DEFAULT_TEMPLATE.as_bytes())
        .map_err(|e| format!("write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// One temp dir per test: the suite runs tests in parallel threads.
    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rustytrade-config-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create config dir");
        }
        fs::write(path, text).expect("write config");
    }

    #[test]
    fn defaults_apply_without_a_file() {
        let dir = temp_dir("missing");
        let path = dir.join("missing").join("config.yaml");
        assert_eq!(load_at(&path), Config::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_axis_side_is_configured_in_the_file() {
        let dir = temp_dir("configured");
        let path = dir.join("config.yaml");
        write(&path, "chart_y_axis: right\n");
        assert_eq!(load_at(&path).chart_y_axis, YAxisSide::Right);
        write(&path, "chart_y_axis: left\n");
        assert_eq!(load_at(&path).chart_y_axis, YAxisSide::Left);
        // The default is left, and unknown keys are tolerated.
        write(&path, "unknown_key: 1\n");
        assert_eq!(load_at(&path), Config::default());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_backend_is_configured_in_the_file() {
        let dir = temp_dir("backend");
        let path = dir.join("config.yaml");
        assert_eq!(load_at(&path).backend, Backend::Auto, "missing file: auto");
        write(&path, "backend: x11\n");
        assert_eq!(load_at(&path).backend, Backend::X11);
        write(&path, "backend: auto\n");
        assert_eq!(load_at(&path).backend, Backend::Auto);
        write(&path, "backend: macos\n");
        assert_eq!(
            load_at(&path).backend,
            Backend::Auto,
            "unknown value: default"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_chart_line_is_configured_in_the_file() {
        let dir = temp_dir("chart-line");
        let path = dir.join("config.yaml");
        assert_eq!(
            load_at(&path).chart_line,
            ChartLine::Smooth,
            "missing file: smooth"
        );
        write(&path, "chart_line: straight\n");
        assert_eq!(load_at(&path).chart_line, ChartLine::Straight);
        write(&path, "chart_line: zigzag\n");
        assert_eq!(
            load_at(&path).chart_line,
            ChartLine::Smooth,
            "unknown: default"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_pane_layout_is_configured_in_the_file() {
        let dir = temp_dir("layout");
        let path = dir.join("config.yaml");
        assert_eq!(load_at(&path).layout, Layout::Tabs, "missing file: tabs");
        write(&path, "layout: split\n");
        assert_eq!(load_at(&path).layout, Layout::Split);
        write(&path, "layout: tiled\n");
        assert_eq!(load_at(&path).layout, Layout::Tiled);
        write(&path, "layout: grid\n");
        assert_eq!(load_at(&path).layout, Layout::Tabs, "unknown: default");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_theme_block_is_configured_in_the_file() {
        let dir = temp_dir("theme");
        let path = dir.join("config.yaml");
        assert_eq!(
            load_at(&path).theme,
            ThemeConfig::default(),
            "missing file: auto at the default opacity"
        );
        write(&path, "theme:\n  appearance: dark\n");
        assert_eq!(load_at(&path).theme.appearance, Appearance::Dark);
        assert_eq!(
            load_at(&path).theme.opacity,
            ThemeConfig::default().opacity,
            "missing opacity: default"
        );
        write(&path, "theme:\n  appearance: transparent\n  opacity: 0.5\n");
        assert_eq!(load_at(&path).theme.appearance, Appearance::Transparent);
        assert_eq!(load_at(&path).theme.opacity, 0.5);
        write(&path, "theme:\n  opacity: 0.3\n");
        assert_eq!(
            load_at(&path).theme.appearance,
            Appearance::Auto,
            "missing appearance: auto"
        );
        assert_eq!(load_at(&path).theme.opacity, 0.3);
        write(&path, "theme:\n  appearance: black\n");
        assert_eq!(
            load_at(&path),
            Config::default(),
            "unknown appearance: the whole file falls back"
        );
        write(&path, "theme:\n  opacity: half\n");
        assert_eq!(load_at(&path), Config::default(), "non-numeric opacity");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_invalid_file_falls_back_to_defaults() {
        let dir = temp_dir("invalid");
        let path = dir.join("config.yaml");
        write(&path, "chart_y_axis: sideways\n");
        assert_eq!(load_at(&path), Config::default(), "unknown enum value");
        write(&path, "[not: valid: yaml\n");
        assert_eq!(load_at(&path), Config::default(), "unparseable file");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_default_template_is_created_once_and_never_clobbered() {
        let dir = temp_dir("template");
        let path = dir.join("nested").join("config.yaml");
        ensure_default_file_at(&path).expect("creates the parent dirs and the file");
        // The template is a valid, all-defaults config.
        assert_eq!(load_at(&path), Config::default());
        let written = fs::read_to_string(&path).expect("read template");
        assert!(written.contains("#chart_y_axis: left"), "{written}");
        // A second run leaves it untouched, and a user file is never clobbered.
        write(&path, "chart_y_axis: right\n");
        ensure_default_file_at(&path).expect("no error when the file exists");
        assert_eq!(load_at(&path).chart_y_axis, YAxisSide::Right);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_file_falls_back_to_defaults() {
        let dir = temp_dir("unreadable");
        let path = dir.join("no-such-dir").join("config.yaml");
        fs::create_dir_all(&path).expect("create a directory where the file should be");
        assert_eq!(load_at(&path), Config::default(), "path is a directory");
        fs::remove_dir_all(&dir).expect("cleanup");
    }
}
