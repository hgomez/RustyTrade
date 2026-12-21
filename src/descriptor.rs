//! Quote-sheet descriptors: named YAML files with a list of watched symbols.
//!
//! A descriptor backs a quote-sheet window (see `quote.rs`). Its format:
//!
//! ```yaml
//! name: Crypto
//! symbols:
//! - BTC-EUR
//! - ETH-EUR
//! ```

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Serializes a value to a YAML document; `serde-saphyr` exposes writers rather
/// than a `to_string` entry point, so the document is written into a `String`.
fn to_yaml_string<T: Serialize>(value: &T) -> Result<String, String> {
    let mut text = String::new();
    serde_saphyr::to_fmt_writer(&mut text, value).map_err(|e| e.to_string())?;
    Ok(text)
}

/// A named list of symbols a quote-sheet window shows.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Descriptor {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub symbols: Vec<String>,
}

/// Where *Save as* dialogs start: `XDG_CONFIG_HOME/rustytrade/descriptors` (or
/// `$HOME/.config/...`), created on demand so the dialog never opens in a folder that
/// does not exist. Falls back to the home directory when the folder cannot be created.
pub fn ensure_default_dir() -> PathBuf {
    ensure_dir(default_dir())
}

fn ensure_dir(dir: PathBuf) -> PathBuf {
    match std::fs::create_dir_all(&dir) {
        Ok(()) => dir,
        Err(error) => {
            eprintln!("rustytrade: cannot create {}: {error}", dir.display());
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
        }
    }
}

/// The default descriptors directory's path (without creating it).
fn default_dir() -> PathBuf {
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    config_dir.join("rustytrade").join("descriptors")
}

/// Reads a descriptor file.
pub fn load(path: &Path) -> Result<Descriptor, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    let descriptor: Descriptor =
        serde_saphyr::from_str(&text).map_err(|e| format!("parse {}: {e}", path.display()))?;
    Ok(descriptor)
}

/// Writes a descriptor file, creating parent directories as needed.
pub fn save(path: &Path, descriptor: &Descriptor) -> Result<(), String> {
    let text = to_yaml_string(descriptor).map_err(|e| format!("serialize descriptor: {e}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    std::fs::write(path, text).map_err(|e| format!("write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "rustytrade-descriptor-{}-{n}-{name}.yaml",
            std::process::id()
        ))
    }

    #[test]
    fn round_trips_through_yaml() {
        let path = temp_path("round-trip");
        let descriptor = Descriptor {
            name: "Crypto".into(),
            symbols: vec!["BTC-EUR".into(), "ETH-EUR".into()],
        };
        save(&path, &descriptor).expect("save");
        assert_eq!(load(&path).expect("load"), descriptor);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_minimal_file_loads_with_defaults() {
        let path = temp_path("minimal");
        std::fs::write(&path, "name: Empty\n").expect("write");
        let descriptor = load(&path).expect("load");
        assert_eq!(descriptor.name, "Empty");
        assert!(descriptor.symbols.is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_garbage_file_reports_an_error() {
        let path = temp_path("garbage");
        std::fs::write(&path, "\t[not: valid").expect("write");
        let error = load(&path).expect_err("parse fails");
        assert!(error.contains("parse"), "{error}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn ensure_creates_the_directory_and_falls_back_when_it_cannot() {
        let base = std::env::temp_dir().join(format!("rustytrade-desc-dir-{}", std::process::id()));
        let nested = base.join("a").join("descriptors");
        let created = ensure_dir(nested.clone());
        assert_eq!(created, nested);
        assert!(nested.is_dir(), "the directory was created");

        // A path blocked by an existing file cannot be created: fall back to home.
        let blocked = base.join("file");
        std::fs::write(&blocked, b"not a directory").expect("write");
        let fallback = ensure_dir(blocked.join("descriptors"));
        assert_eq!(
            fallback,
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_missing_file_reports_an_error() {
        let error = load(&temp_path("missing")).expect_err("read fails");
        assert!(error.contains("read"), "{error}");
    }

    #[test]
    fn save_creates_missing_directories() {
        let path = temp_path("nested");
        let nested = path.with_extension("dir").join("sheet.yaml");
        let descriptor = Descriptor {
            name: "Nested".into(),
            symbols: vec!["AAPL".into()],
        };
        save(&nested, &descriptor).expect("save creates dirs");
        assert_eq!(load(&nested).expect("load"), descriptor);
        let _ = std::fs::remove_file(&nested);
        let _ = std::fs::remove_dir(nested.parent().expect("parent"));
    }
}
