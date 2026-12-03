//! Named quote lists: the model behind the app's tabs.
//!
//! One [`List`] is one tab of the unified quote window. The first list is the
//! built-in watchlist (persisted in the state file, never closable); further lists
//! are backed by YAML descriptor files (see `descriptor.rs`) or are untitled
//! session-only lists. Every list owns its rows and its in-flight fetch cycle state.

use std::path::{Path, PathBuf};

use rune_kit::{SortDir, TableState};

use crate::descriptor::{self, Descriptor};
use crate::provider;

/// The cell content of one quote row.
pub enum RowCell {
    /// Request in flight; the previous quote, if any, stays on screen.
    Loading,
    Ready(provider::Quote),
    Error(String),
}

/// One quote row: the symbol plus its latest fetch outcome.
pub struct Row {
    pub symbol: String,
    pub cell: RowCell,
}

/// One named quote list: the model behind one tab of the quote window.
pub struct List {
    /// The tab's stable identity: `watchlist`, the descriptor path, or `untitled-N`.
    pub key: String,
    /// The list's display name (the descriptor's name, or *Untitled*).
    pub name: String,
    /// The descriptor file backing this list (`None`: the watchlist or an untitled list).
    pub path: Option<PathBuf>,
    /// The descriptor changed since the last save (untitled lists are always unsaved).
    pub dirty: bool,
    /// Shown in the status line when the descriptor failed to load at open time.
    pub load_error: Option<String>,
    pub rows: Vec<Row>,
    pub table: TableState,
    /// Outstanding fetches for the list's current refresh cycle.
    pub pending: usize,
    /// Bumped on every refresh so late answers from an older cycle are dropped.
    pub generation: u64,
}

impl List {
    /// The built-in first tab: the watchlist persisted in the state file, under
    /// `name` (renamable; the state file remembers it).
    pub fn watchlist_named(name: &str, symbols: Vec<String>) -> List {
        let mut list = List {
            key: "watchlist".to_string(),
            name: name.to_string(),
            path: None,
            dirty: false,
            load_error: None,
            rows: symbols
                .into_iter()
                .map(|symbol| Row {
                    symbol,
                    cell: RowCell::Loading,
                })
                .collect(),
            table: TableState::new(),
            pending: 0,
            generation: 0,
        };
        sort_row_list(&mut list.rows, "symbol", SortDir::Ascending);
        list
    }

    /// The built-in watchlist under its default name.
    pub fn watchlist(symbols: Vec<String>) -> List {
        List::watchlist_named("Watchlist", symbols)
    }

    /// A fresh untitled list (session-only until it is saved to a descriptor).
    pub fn untitled(index: u64) -> List {
        List {
            key: format!("untitled-{index}"),
            name: "Untitled".to_string(),
            path: None,
            dirty: false,
            load_error: None,
            rows: Vec::new(),
            table: TableState::new(),
            pending: 0,
            generation: 0,
        }
    }

    /// A tab for `descriptor`; `load_error` is set when its file could not be read.
    pub fn from_descriptor(
        path: PathBuf,
        descriptor: Descriptor,
        load_error: Option<String>,
    ) -> List {
        let name = if load_error.is_some() {
            // Fall back to the file name when the descriptor could not be read.
            file_stem(&path)
        } else {
            descriptor.name.clone()
        };
        let mut list = List {
            key: path.to_string_lossy().into_owned(),
            name,
            path: Some(path),
            dirty: false,
            load_error,
            rows: descriptor
                .symbols
                .into_iter()
                .map(|symbol| Row {
                    symbol,
                    cell: RowCell::Loading,
                })
                .collect(),
            table: TableState::new(),
            pending: 0,
            generation: 0,
        };
        sort_row_list(&mut list.rows, "symbol", SortDir::Ascending);
        list
    }

    /// The list's symbols in row order.
    pub fn symbols(&self) -> Vec<String> {
        self.rows.iter().map(|r| r.symbol.clone()).collect()
    }

    pub fn contains(&self, symbol: &str) -> bool {
        self.rows.iter().any(|r| r.symbol == symbol)
    }

    /// Pushes a row and keeps the sort order.
    pub fn push_row(&mut self, symbol: String) {
        self.rows.push(Row {
            symbol,
            cell: RowCell::Loading,
        });
        sort_row_list(&mut self.rows, "symbol", SortDir::Ascending);
    }

    /// Removes a symbol; returns whether it was there.
    pub fn remove_symbol(&mut self, symbol: &str) -> bool {
        let before = self.rows.len();
        self.rows.retain(|r| r.symbol != symbol);
        self.pending = self.pending.min(self.rows.len());
        self.rows.len() != before
    }

    /// Lands a fetch result for `symbol` (a late answer for a removed row is dropped).
    pub fn land(&mut self, symbol: &str, result: Result<provider::Quote, String>) {
        if let Some(row) = self.rows.iter_mut().find(|r| r.symbol == symbol) {
            row.cell = match result {
                Ok(quote) => RowCell::Ready(quote),
                Err(error) => RowCell::Error(error),
            };
        }
    }

    /// The descriptor this list would save to (`name` + symbols).
    pub fn to_descriptor(&self) -> Descriptor {
        Descriptor {
            name: self.name.clone(),
            symbols: self.symbols(),
        }
    }

    /// Writes the list to its descriptor path; clears the unsaved marker on success.
    pub fn save_to(&mut self, path: &Path) -> Result<(), String> {
        match descriptor::save(path, &self.to_descriptor()) {
            Ok(()) => {
                self.dirty = false;
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
}

/// A file-system-friendly version of a list name ("My Sheet" → "my-sheet").
pub fn slug(name: &str) -> Option<String> {
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-').to_string();
    (!slug.is_empty()).then_some(slug)
}

/// The file name without extension (or the whole path when there is none).
fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

fn quote_of(row: &Row) -> Option<&provider::Quote> {
    match &row.cell {
        RowCell::Ready(quote) => Some(quote),
        _ => None,
    }
}

fn numeric(row: &Row, col: &str) -> Option<f64> {
    let quote = quote_of(row)?;
    match col {
        "price" => Some(quote.price),
        "change" => quote.change,
        "change_pct" => quote.change_pct,
        "low" => quote.day_low,
        "high" => quote.day_high,
        _ => None,
    }
}

fn text_of(row: &Row, col: &str) -> String {
    let quote = quote_of(row);
    match col {
        "symbol" => row.symbol.clone(),
        "name" => quote.map_or_else(String::new, |q| q.name.clone()),
        "currency" => quote.map_or_else(String::new, |q| q.currency.clone()),
        _ => String::new(),
    }
}

fn compare_floats(a: Option<f64>, b: Option<f64>) -> std::cmp::Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a.partial_cmp(&b).unwrap_or(std::cmp::Ordering::Equal),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

/// Sorts a row list by a table column id (shared by every list's table).
pub fn sort_row_list(rows: &mut [Row], col: &str, dir: SortDir) {
    let ord = |a: &Row, b: &Row| match col {
        "price" | "change" | "change_pct" | "low" | "high" => {
            compare_floats(numeric(a, col), numeric(b, col))
        }
        "symbol" | "name" | "currency" => rune_kit::natural_cmp(&text_of(a, col), &text_of(b, col)),
        _ => std::cmp::Ordering::Equal,
    };
    rows.sort_by(|a, b| dir.apply(ord(a, b)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(name: &str, symbols: &[&str]) -> Descriptor {
        Descriptor {
            name: name.into(),
            symbols: symbols.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    #[test]
    fn the_watchlist_sorts_its_symbols() {
        let list = List::watchlist(vec!["TSLA".into(), "AAPL".into()]);
        let symbols: Vec<&str> = list.rows.iter().map(|r| r.symbol.as_str()).collect();
        assert_eq!(symbols, vec!["AAPL", "TSLA"]);
        assert_eq!(list.key, "watchlist");
        assert!(!list.dirty);
    }

    #[test]
    fn a_descriptor_list_sorts_and_keeps_its_path() {
        let path = PathBuf::from("/tmp/crypto.yaml");
        let list = List::from_descriptor(
            path.clone(),
            descriptor("Crypto", &["BTC-EUR", "ETH-EUR"]),
            None,
        );
        let symbols: Vec<&str> = list.rows.iter().map(|r| r.symbol.as_str()).collect();
        assert_eq!(symbols, vec!["BTC-EUR", "ETH-EUR"]);
        assert_eq!(list.key, "/tmp/crypto.yaml");
        assert_eq!(list.name, "Crypto");
        assert!(!list.dirty);
    }

    #[test]
    fn a_failing_descriptor_falls_back_to_the_file_name() {
        let list = List::from_descriptor(
            PathBuf::from("/tmp/my-list.yaml"),
            Descriptor::default(),
            Some("permission denied".into()),
        );
        assert_eq!(list.name, "my-list");
        assert_eq!(list.load_error.as_deref(), Some("permission denied"));
    }

    #[test]
    fn add_and_remove_symbols_work_and_dedupe() {
        let mut list = List::untitled(1);
        list.push_row("ITM".into());
        list.push_row("AAPL".into());
        assert!(list.contains("ITM"));
        assert!(
            list.rows
                .iter()
                .map(|r| r.symbol.as_str())
                .eq(["AAPL", "ITM"]),
            "rows stay sorted"
        );
        assert!(list.remove_symbol("ITM"));
        assert!(!list.remove_symbol("ITM"), "removing twice does nothing");
        assert_eq!(list.rows.len(), 1);
    }

    #[test]
    fn landing_a_fetch_updates_the_row_and_drops_removed_ones() {
        let mut list = List::untitled(1);
        list.push_row("AAPL".into());
        let quote = provider::Quote {
            symbol: "AAPL".into(),
            name: "Apple Inc.".into(),
            currency: "USD".into(),
            exchange: "Test".into(),
            price: 100.0,
            previous_close: Some(99.0),
            change: Some(1.0),
            change_pct: Some(1.01),
            day_low: None,
            day_high: None,
        };
        list.land("AAPL", Ok(quote.clone()));
        assert!(matches!(list.rows[0].cell, RowCell::Ready(_)));
        list.land("MSFT", Ok(quote));
        assert!(list.rows.len() == 1, "unknown symbols are ignored");

        list.land("AAPL", Err("no data".into()));
        assert!(matches!(list.rows[0].cell, RowCell::Error(_)));
    }

    #[test]
    fn saving_writes_the_descriptor_and_clears_dirty() {
        let path =
            std::env::temp_dir().join(format!("rustytrade-list-save-{}.yaml", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut list = List::from_descriptor(path.clone(), descriptor("Saved", &["AAPL"]), None);
        list.dirty = true;
        list.save_to(&path).expect("save");
        assert!(!list.dirty, "saved");
        let loaded = descriptor::load(&path).expect("the file exists");
        assert_eq!(loaded, descriptor("Saved", &["AAPL"]));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn slug_turns_names_into_file_names() {
        assert_eq!(slug("My Sheet"), Some("my-sheet".to_string()));
        assert_eq!(slug("Crypto!"), Some("crypto".to_string()));
        assert_eq!(slug("   "), None);
    }

    #[test]
    fn sort_row_list_orders_numeric_and_text_columns() {
        let row = |symbol: &str, price: f64, change: f64| Row {
            symbol: symbol.to_string(),
            cell: RowCell::Ready(provider::Quote {
                symbol: symbol.to_string(),
                name: format!("{symbol} Inc."),
                currency: "USD".into(),
                exchange: "Test".into(),
                price,
                previous_close: Some(price - change),
                change: Some(change),
                change_pct: Some(change / (price - change) * 100.0),
                day_low: None,
                day_high: None,
            }),
        };
        let mut rows = vec![
            row("AAA", 100.0, 1.0),
            row("BBB", 300.0, -1.0),
            row("CCC", 200.0, 0.0),
        ];

        sort_row_list(&mut rows, "price", SortDir::Descending);
        let prices: Vec<f64> = rows
            .iter()
            .map(|r| match &r.cell {
                RowCell::Ready(q) => q.price,
                _ => f64::NAN,
            })
            .collect();
        assert_eq!(prices, vec![300.0, 200.0, 100.0]);

        sort_row_list(&mut rows, "change", SortDir::Ascending);
        let symbols: Vec<&str> = rows.iter().map(|r| r.symbol.as_str()).collect();
        assert_eq!(symbols, vec!["BBB", "CCC", "AAA"]);

        sort_row_list(&mut rows, "symbol", SortDir::Descending);
        let symbols: Vec<&str> = rows.iter().map(|r| r.symbol.as_str()).collect();
        assert_eq!(symbols, vec!["CCC", "BBB", "AAA"]);
    }
}
