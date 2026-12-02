//! Window appearance: the palette every window resolves (`Kit::neutral`) and the
//! translucency of the page fill, from one setting.
//!
//! The setting comes from the config file (`theme:` block) and can be overridden on
//! the command line with `-theme` (or `--theme`), e.g. `rustytrade -theme dark`. The
//! resolved value is process-wide (`init` once in `main`, before any window opens):
//! `auto` follows the system's light/dark preference (the previous behavior),
//! `light`/`dark` force the palette and the native window chrome, and `transparent`
//! keeps the system palette but paints the page fill at the configured opacity, with
//! the window created as compositor-transparent.

use std::sync::OnceLock;

use rune::{Color, ColorScheme, WindowOptions};
use rune_kit::Kit;
use serde::Deserialize;

/// The page fill opacity for `transparent` windows when the config does not set one.
pub const DEFAULT_OPACITY: f32 = 0.85;

/// Which appearance the windows use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    /// Follow the system's light/dark preference (the default).
    #[default]
    Auto,
    /// Force the light palette (and light native chrome).
    Light,
    /// Force the dark palette (and dark native chrome).
    Dark,
    /// System palette over a translucent page fill: the desktop shows through.
    Transparent,
}

impl Appearance {
    /// Parses a CLI value (`auto`, `light`, `dark`, `transparent`), like the config
    /// file's deserialization but with a caller-chosen error.
    pub fn parse(value: &str) -> Option<Self> {
        serde_yaml::from_str(value).ok()
    }

    /// The lowercase name, as accepted in the config file and on the command line.
    pub fn as_str(self) -> &'static str {
        match self {
            Appearance::Auto => "auto",
            Appearance::Light => "light",
            Appearance::Dark => "dark",
            Appearance::Transparent => "transparent",
        }
    }
}

/// The `theme:` block of the config file, resolved into every decision the
/// windows need.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Settings {
    /// Which appearance the windows use (default: auto).
    pub appearance: Appearance,
    /// Page fill opacity for `transparent` windows, 0.0 (invisible) to 1.0
    /// (opaque); clamped into that range, default [`DEFAULT_OPACITY`].
    pub opacity: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            appearance: Appearance::Auto,
            opacity: DEFAULT_OPACITY,
        }
    }
}

impl Settings {
    /// Clamps the configured opacity into 0.0..=1.0.
    pub fn sanitized(mut self) -> Self {
        self.opacity = self.opacity.clamp(0.0, 1.0);
        self
    }

    /// Applies a CLI override: the given appearance, everything else unchanged.
    pub fn overridden(mut self, appearance: Option<Appearance>) -> Self {
        if let Some(appearance) = appearance {
            self.appearance = appearance;
        }
        self
    }

    /// Whether the palette is dark: the forced appearance, else `system_dark`.
    pub fn dark(&self, system_dark: bool) -> bool {
        match self.appearance {
            Appearance::Light => false,
            Appearance::Dark => true,
            Appearance::Auto | Appearance::Transparent => system_dark,
        }
    }

    /// Whether windows are created compositor-transparent.
    pub fn transparent(&self) -> bool {
        self.appearance == Appearance::Transparent
    }

    /// The page fill colour: the theme's page, at the configured opacity for
    /// `transparent` windows (alpha re-solved for the window's blend mode, like
    /// every kit colour), unchanged otherwise.
    pub fn page_fill(&self, k: &Kit) -> Color {
        if self.transparent() {
            k.alpha(k.c.page, self.opacity)
        } else {
            k.c.page
        }
    }

    /// Window creation options for every app: compositor transparency for
    /// `transparent` windows, default options otherwise.
    pub fn window_options(&self) -> WindowOptions {
        WindowOptions {
            transparent: self.transparent(),
            ..WindowOptions::default()
        }
    }

    /// The native window chrome's colour scheme for a forced palette (`None`:
    /// keep Rune's default, which follows the system).
    pub fn color_scheme(&self) -> Option<ColorScheme> {
        match self.appearance {
            Appearance::Light => Some(ColorScheme::Light),
            Appearance::Dark => Some(ColorScheme::Dark),
            Appearance::Auto | Appearance::Transparent => None,
        }
    }

    /// Applies the appearance to an app: window options and, when the palette is
    /// forced, the native chrome's colour scheme.
    pub fn decorate<S>(&self, app: rune::App<S>) -> rune::App<S> {
        let app = app.window_options(self.window_options());
        match self.color_scheme() {
            Some(scheme) => app.color_scheme(scheme),
            None => app,
        }
    }
}

/// The resolved, process-wide appearance, installed by [`init`].
static THEME: OnceLock<Settings> = OnceLock::new();

/// Environment variable carrying the resolved appearance across the x11
/// backend's re-exec (`force_x11`): the child re-runs `main` without the CLI
/// flag (it was stripped from the arguments), so the parent hands it the
/// already-resolved appearance instead.
pub const ENV_VAR: &str = "RUSTYTRADE_THEME";

/// The appearance carried by [`ENV_VAR`] (set by the x11 re-exec), if valid.
pub fn env_override() -> Option<Appearance> {
    appearance_from_env(std::env::var(ENV_VAR).ok().as_deref())
}

/// [`env_override`]'s body, split out for tests (`forbid(unsafe_code)` keeps
/// the suite from mutating the process environment).
fn appearance_from_env(value: Option<&str>) -> Option<Appearance> {
    value.and_then(Appearance::parse)
}

/// Installs the process-wide appearance: the config file's `theme:` block with the
/// `-theme` CLI override applied, opacity clamped into 0.0..=1.0. Called once from
/// `main` before any window opens; until then (and in headless tests that never
/// call it) the default is `auto`.
pub fn init(settings: Settings, override_appearance: Option<Appearance>) {
    let _ = THEME.set(settings.overridden(override_appearance).sanitized());
}

/// The installed appearance (the default until `init`).
pub fn settings() -> Settings {
    THEME.get().copied().unwrap_or_default()
}

/// Whether the palette is dark (see [`Settings::dark`]).
pub fn dark(system_dark: bool) -> bool {
    settings().dark(system_dark)
}

/// The page fill colour (see [`Settings::page_fill`]).
pub fn page_fill(k: &Kit) -> Color {
    settings().page_fill(k)
}

/// Applies the installed appearance to an app (see [`Settings::decorate`]).
pub fn decorate<S>(app: rune::App<S>) -> rune::App<S> {
    settings().decorate(app)
}

/// Extracts a `-theme`/`--theme` override from the command-line arguments and
/// returns it with the remaining arguments (the flag is consumed, so Rune and the
/// windowed/headless detection never see it). Both `-theme dark` / `--theme dark`
/// and `-theme=dark` / `--theme=dark` forms are accepted; an unknown value warns
/// on stderr and is ignored, leaving the config file's value in effect.
pub fn parse_override(argv: &[String]) -> (Option<Appearance>, Vec<String>) {
    fn record(appearance: &mut Option<Appearance>, value: &str) {
        match Appearance::parse(value) {
            Some(parsed) => *appearance = Some(parsed),
            None => eprintln!(
                "rustytrade: ignoring unknown -theme value {value:?} (auto, light, dark or transparent)"
            ),
        }
    }

    let mut appearance: Option<Appearance> = None;
    let mut rest: Vec<String> = Vec::with_capacity(argv.len());
    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        if let Some((flag, inline)) = arg.split_once('=')
            && (flag == "-theme" || flag == "--theme")
        {
            record(&mut appearance, inline);
        } else if arg == "-theme" || arg == "--theme" {
            i += 1;
            match argv.get(i) {
                Some(value) => record(&mut appearance, value),
                None => {
                    eprintln!("rustytrade: -theme needs a value (auto, light, dark or transparent)")
                }
            }
        } else {
            rest.push(arg.clone());
        }
        i += 1;
    }
    (appearance, rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| (*a).to_string()).collect()
    }

    #[test]
    fn appearance_values_round_trip() {
        assert_eq!(Appearance::parse("auto"), Some(Appearance::Auto));
        assert_eq!(Appearance::parse("light"), Some(Appearance::Light));
        assert_eq!(Appearance::parse("dark"), Some(Appearance::Dark));
        assert_eq!(
            Appearance::parse("transparent"),
            Some(Appearance::Transparent)
        );
        assert!(
            Appearance::parse("DARK").is_none(),
            "case sensitive, like the config"
        );
        assert_eq!(Appearance::parse("black"), None);
        assert_eq!(Appearance::parse(""), None);
        for (value, appearance) in [
            ("auto", Appearance::Auto),
            ("light", Appearance::Light),
            ("dark", Appearance::Dark),
            ("transparent", Appearance::Transparent),
        ] {
            assert_eq!(Appearance::parse(value), Some(appearance));
        }
    }

    #[test]
    fn the_theme_override_is_parsed_and_stripped_from_the_arguments() {
        // Every accepted form yields the same override and the same rest.
        for (args, value) in [
            (&["-theme", "dark"][..], "dark"),
            (&["--theme", "dark"][..], "dark"),
            (&["-theme=dark"][..], "dark"),
            (&["--theme=dark"][..], "dark"),
            (&["-theme", "transparent"][..], "transparent"),
            (&["--theme=transparent"][..], "transparent"),
        ] {
            let (override_appearance, rest) = parse_override(&argv(args));
            assert_eq!(override_appearance, Appearance::parse(value), "{args:?}");
            assert!(rest.is_empty(), "{args:?} -> {rest:?}");
        }
    }

    #[test]
    fn the_theme_flag_is_removed_wherever_it_sits() {
        let (override_appearance, rest) =
            parse_override(&argv(&["--snap", "out.png", "-theme", "light"]));
        assert_eq!(override_appearance, Some(Appearance::Light));
        assert_eq!(rest, argv(&["--snap", "out.png"]));

        let (override_appearance, rest) =
            parse_override(&argv(&["--chart", "AAPL", "--theme=dark"]));
        assert_eq!(override_appearance, Some(Appearance::Dark));
        assert_eq!(rest, argv(&["--chart", "AAPL"]));
    }

    #[test]
    fn arguments_without_a_theme_flag_pass_through() {
        let (override_appearance, rest) = parse_override(&argv(&["--chart", "AAPL"]));
        assert_eq!(override_appearance, None);
        assert_eq!(rest, argv(&["--chart", "AAPL"]));
        let (override_appearance, rest) = parse_override(&argv(&[]));
        assert_eq!(override_appearance, None);
        assert!(rest.is_empty());
        // An argument that merely contains the word is left alone.
        let (override_appearance, rest) =
            parse_override(&argv(&["--themeX=dark", "theme", "-themeX"]));
        assert_eq!(override_appearance, None);
        assert_eq!(rest, argv(&["--themeX=dark", "theme", "-themeX"]));
    }

    #[test]
    fn an_unknown_value_is_ignored_but_consumed() {
        // The flag and its value are consumed either way; the override stays None.
        let (override_appearance, rest) = parse_override(&argv(&["-theme", "black"]));
        assert_eq!(override_appearance, None);
        assert!(rest.is_empty());
        let (override_appearance, rest) =
            parse_override(&argv(&["-theme=black", "--snap", "o.png"]));
        assert_eq!(override_appearance, None);
        assert_eq!(rest, argv(&["--snap", "o.png"]));
    }

    #[test]
    fn a_dangling_theme_flag_is_tolerated() {
        let (override_appearance, rest) = parse_override(&argv(&["-theme"]));
        assert_eq!(override_appearance, None);
        assert!(rest.is_empty());
    }

    #[test]
    fn only_the_last_override_wins() {
        let (override_appearance, rest) =
            parse_override(&argv(&["--theme=light", "-theme", "dark"]));
        assert_eq!(override_appearance, Some(Appearance::Dark));
        assert!(rest.is_empty());
    }

    #[test]
    fn auto_follows_the_system() {
        let settings = Settings::default();
        assert!(!settings.dark(false));
        assert!(settings.dark(true));
        assert!(!settings.transparent());
        assert_eq!(
            settings.color_scheme(),
            None,
            "auto keeps the system chrome"
        );
        assert!(!settings.window_options().transparent);
        assert!(!settings.window_options().borderless, "the OS chrome stays");
        assert_eq!(settings.page_fill(&test_kit()), test_kit().c.page);
    }

    #[test]
    fn a_forced_palette_is_dark_or_light_on_any_system() {
        let dark = Settings {
            appearance: Appearance::Dark,
            ..Settings::default()
        };
        assert!(dark.dark(false), "forced dark is dark on a light system");
        assert!(dark.dark(true));
        assert_eq!(dark.color_scheme(), Some(ColorScheme::Dark));

        let light = Settings {
            appearance: Appearance::Light,
            ..Settings::default()
        };
        assert!(!light.dark(false));
        assert!(!light.dark(true), "forced light is light on a dark system");
        assert_eq!(light.color_scheme(), Some(ColorScheme::Light));
    }

    #[test]
    fn transparency_keeps_the_system_palette_and_translucent_page() {
        let kit = test_kit();
        let settings = Settings {
            appearance: Appearance::Transparent,
            opacity: 0.6,
        }
        .sanitized();
        assert!(settings.transparent());
        assert!(!settings.dark(false), "the palette follows the system");
        assert!(settings.dark(true));
        assert_eq!(
            settings.color_scheme(),
            None,
            "transparent keeps the system chrome"
        );
        assert!(settings.window_options().transparent);

        let fill = settings.page_fill(&kit);
        assert_eq!(fill.r, kit.c.page.r, "the colour is the page's");
        assert!(
            (fill.a - 0.6).abs() < 1e-6,
            "at the configured opacity: {}",
            fill.a
        );
    }

    #[test]
    fn the_opacity_is_clamped_into_0_1() {
        assert_eq!(
            Settings {
                appearance: Appearance::Transparent,
                opacity: 1.4,
            }
            .sanitized()
            .opacity,
            1.0
        );
        assert_eq!(
            Settings {
                appearance: Appearance::Transparent,
                opacity: -0.5,
            }
            .sanitized()
            .opacity,
            0.0
        );
        assert_eq!(Settings::default().opacity, DEFAULT_OPACITY);
    }

    #[test]
    fn the_override_wins_over_the_configured_appearance() {
        let settings = Settings {
            appearance: Appearance::Dark,
            opacity: 0.5,
        }
        .overridden(Some(Appearance::Light))
        .sanitized();
        assert!(
            !settings.dark(true),
            "the CLI override beats the config file"
        );
        assert_eq!(settings.opacity, 0.5, "the configured opacity is kept");
        assert_eq!(
            Settings::default().overridden(None).appearance,
            Appearance::Auto,
            "no override leaves the configured appearance"
        );
    }

    #[test]
    fn init_installs_a_clamped_overridden_setting() {
        init(
            Settings {
                appearance: Appearance::Dark,
                opacity: 2.0,
            },
            Some(Appearance::Light),
        );
        let installed = settings();
        assert_eq!(installed.appearance, Appearance::Light);
        assert_eq!(installed.opacity, 1.0, "clamped");
        assert!(!dark(true), "the installed palette is light");
        // OnceLock: a second init is ignored — the first one wins.
        init(Settings::default(), None);
        assert_eq!(settings().appearance, Appearance::Light);
    }

    #[test]
    fn the_environment_carries_the_resolved_appearance() {
        // The x11 re-exec passes the resolved appearance through RUSTYTRADE_THEME
        // (read-only here: `forbid(unsafe_code)` keeps the suite from mutating
        // the process environment).
        assert_eq!(appearance_from_env(Some("dark")), Some(Appearance::Dark));
        assert_eq!(appearance_from_env(Some("light")), Some(Appearance::Light));
        assert_eq!(appearance_from_env(Some("bogus")), None, "invalid: ignored");
        assert_eq!(appearance_from_env(None), None, "unset: no override");

        // CLI flag absent, env set by the re-exec parent: the env wins over the
        // config file.
        let (override_appearance, _) = parse_override(&argv(&["--chart", "AAPL"]));
        let resolved = Settings::default()
            .overridden(override_appearance.or(appearance_from_env(Some("light"))));
        assert_eq!(resolved.appearance, Appearance::Light);
    }

    /// A kit for the fill tests: `Kit::neutral` is a plain token resolution, no
    /// display or window needed.
    fn test_kit() -> Kit {
        Kit::neutral(true)
    }
}
