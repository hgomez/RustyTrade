//! The quote-sheet window: a named list of quotes backed by a YAML descriptor file.
//!
//! Opened from the watchlist's File menu (*New quote sheet…* or *Open descriptor…*).
//! Each window is an independent Rune app (`quote::app_for`): the same 30 s fetch cycle
//! as the watchlist, a File menu (Refresh / Save / Save as / Close), and its own state-
//! file entry so open sheets reopen at launch. Clicking a row opens that symbol's chart
//! window; right-clicking removes the symbol from the sheet (marking it unsaved).
//!
//! An untitled window (never saved) lives only for the session: closing it discards it
//! and nothing is written to the state file for it.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use rune::tok::type_;
use rune::{
    App, AppHandle, AppSpec, Cx, El, KeyEvent, PointerPress, TextEdit, Tx, WindowGeometry,
    WindowPlacement, col, row, text, text_input,
};
use rune_kit::{
    Button, ButtonVariant, Dialog, Kit, Menu, MenuItem, Placement, SortDir, Table, TableColumn,
    TableState, context_menu, root,
};

use crate::descriptor::{self, Descriptor};
use crate::persist;
use crate::provider;
use crate::theme;
use crate::time;
use crate::{Row, RowCell, open_solo_chart, sort_row_list, valid_symbol};

/// How often the sheet refreshes itself (same cycle as the watchlist).
const REFRESH_INTERVAL: Duration = Duration::from_secs(30);

/// Placement updates coalesce for this long before hitting the state file.
const PLACEMENT_DEBOUNCE: Duration = Duration::from_millis(500);

/// The quote-sheet window's File menu (the only menu it has).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SheetMenu {
    File,
}

/// One independent quote-sheet window.
pub struct QuoteState {
    /// The descriptor file backing this window (`None`: untitled, session-only).
    pub path: Option<PathBuf>,
    /// The descriptor's name, shown in the title bar.
    pub name: String,
    rows: Vec<Row>,
    table: TableState,
    input: TextEdit,
    /// Outstanding fetches for the current generation.
    pending: usize,
    /// Bumped on every refresh so late answers from an older cycle are dropped.
    generation: u64,
    last_refresh: Option<Instant>,
    /// Wall-clock time of the last completed refresh, formatted once.
    last_update_text: Option<String>,
    refresh_due: bool,
    /// The row context menu: `(symbol, pointer)` while open.
    menu: Option<(String, PointerPress)>,
    /// Which pull-down menu is open (`None`: none).
    open_menu: Option<SheetMenu>,
    /// The descriptor changed since the last save.
    pub dirty: bool,
    /// Latest window placement, for the state file (once the platform reports one).
    window: Option<persist::WindowBox>,
    window_at: Option<Instant>,
    /// Set by `on_quit` so `on_close` keeps the state-file entry when the app quits.
    quitting: bool,
    /// Last save/load error, shown in the status line.
    pub save_error: Option<String>,
    /// Symbols checked against Yahoo before their row is added.
    verifying: Vec<String>,
    /// Last symbol-check error, shown in the status line.
    add_error: Option<String>,
    /// Label-search suggestions awaiting a pick (`None`: no dialog).
    suggestions: Option<Vec<provider::SymbolMatch>>,
    /// The query the current suggestions answer (dialog title).
    suggestions_query: String,
    /// Bumped per label search so stale answers are dropped.
    suggestion_seq: u64,
    /// This app's own handle, used to land fetch results; `None` in tests.
    handle: Option<AppHandle<QuoteState>>,
}

impl QuoteState {
    /// A window for `descriptor`; `path` marks it saved, `None` leaves it untitled.
    fn new(
        handle: Option<AppHandle<QuoteState>>,
        path: Option<PathBuf>,
        descriptor: Descriptor,
    ) -> QuoteState {
        let mut state = QuoteState {
            path,
            name: descriptor.name,
            rows: descriptor
                .symbols
                .into_iter()
                .map(|symbol| Row {
                    symbol,
                    cell: RowCell::Loading,
                })
                .collect(),
            table: TableState::new(),
            input: TextEdit::new(""),
            pending: 0,
            generation: 0,
            last_refresh: None,
            last_update_text: None,
            refresh_due: true,
            menu: None,
            open_menu: None,
            dirty: false,
            window: None,
            window_at: None,
            quitting: false,
            save_error: None,
            verifying: Vec::new(),
            add_error: None,
            suggestions: None,
            suggestions_query: String::new(),
            suggestion_seq: 0,
            handle,
        };
        state.table.set_sort("symbol", SortDir::Ascending);
        sort_row_list(&mut state.rows, "symbol", SortDir::Ascending);
        state
    }

    /// Adds the symbol from the input field, after Yahoo confirms it exists. A free-text
    /// query (not a symbol format) is looked up by label.
    fn add_symbol(&mut self) {
        let text = self.input.text.trim().to_string();
        if text.is_empty() {
            return;
        }
        let symbol = text.to_ascii_uppercase();
        if valid_symbol(&symbol) {
            if self.rows.iter().any(|r| r.symbol == symbol) {
                return;
            }
            self.input = TextEdit::new("");
            if self.handle.is_none() {
                // Headless tests: add immediately, no network verification.
                self.push_row(symbol);
                self.refresh_due = true;
                self.dirty = true;
                return;
            }
            self.verify_symbol(symbol);
        } else {
            self.input = TextEdit::new("");
            if self.handle.is_none() {
                return; // headless tests never touch the network
            }
            self.search_label(text);
        }
    }

    /// Pushes a row and keeps the sort order.
    fn push_row(&mut self, symbol: String) {
        self.rows.push(Row {
            symbol,
            cell: RowCell::Loading,
        });
        sort_row_list(&mut self.rows, "symbol", SortDir::Ascending);
    }

    /// Checks a symbol against Yahoo before it becomes a row; headless runs (handle
    /// `None`) skip the network. A failed check falls back to a label search.
    fn verify_symbol(&mut self, symbol: String) {
        let Some(handle) = self.handle.clone() else {
            return;
        };
        if self.verifying.iter().any(|v| v == &symbol) {
            return; // already being checked
        }
        self.verifying.push(symbol.clone());
        self.add_error = None;
        std::thread::spawn(move || match provider::provider().fetch_quote(&symbol) {
            Ok(_) => handle.update(move |s: &mut QuoteState, tx: &mut Tx| {
                s.land_verification(&symbol, Ok(()));
                tx.instant();
            }),
            Err(verify_error) => {
                let matches = provider::provider()
                    .search_symbols(&symbol)
                    .unwrap_or_default();
                handle.update(move |s: &mut QuoteState, tx: &mut Tx| {
                    s.land_failed_check(&symbol, verify_error, matches);
                    tx.instant();
                });
            }
        });
    }

    /// Landing of a symbol check: adds the row on success, records the error otherwise.
    fn land_verification(&mut self, symbol: &str, result: Result<(), String>) {
        self.verifying.retain(|v| v != symbol);
        match result {
            Ok(()) => {
                if !self.rows.iter().any(|r| r.symbol == symbol) {
                    self.push_row(symbol.to_string());
                    self.refresh_due = true;
                    self.dirty = true;
                }
            }
            Err(error) => self.add_error = Some(error),
        }
    }

    /// Landing of a failed check: suggestions when the label search found something.
    fn land_failed_check(
        &mut self,
        symbol: &str,
        verify_error: String,
        matches: Vec<provider::SymbolMatch>,
    ) {
        self.verifying.retain(|v| v != symbol);
        if matches.is_empty() {
            self.add_error = Some(verify_error);
        } else {
            self.add_error = None;
            self.suggestions = Some(matches);
            self.suggestions_query = symbol.to_string();
        }
    }

    /// Searches symbols by label (a free-text query) and opens the suggestions.
    fn search_label(&mut self, query: String) {
        let Some(handle) = self.handle.clone() else {
            return;
        };
        self.suggestion_seq += 1;
        let seq = self.suggestion_seq;
        std::thread::spawn(move || {
            let result = provider::provider().search_symbols(&query);
            handle.update(move |s: &mut QuoteState, tx: &mut Tx| {
                if s.suggestion_seq != seq {
                    return; // a newer search superseded this one
                }
                match result {
                    Ok(matches) if matches.is_empty() => {
                        s.add_error = Some(format!("No quote found for '{query}'"));
                    }
                    Ok(matches) => {
                        s.add_error = None;
                        s.suggestions = Some(matches);
                        s.suggestions_query = query;
                    }
                    Err(error) => s.add_error = Some(error),
                }
                tx.instant();
            });
        });
    }

    /// Adds a symbol picked from the suggestions.
    fn pick_suggestion(&mut self, symbol: String) {
        self.suggestions = None;
        if self.rows.iter().any(|r| r.symbol == symbol) {
            return;
        }
        self.push_row(symbol);
        self.refresh_due = true;
        self.dirty = true;
    }

    /// Removes a symbol from the sheet.
    fn remove_symbol(&mut self, symbol: &str) {
        self.rows.retain(|r| r.symbol != symbol);
        self.pending = self.pending.min(self.rows.len());
        self.refresh_due = true;
        self.dirty = true;
    }

    /// Starts a refresh cycle: one background fetch per symbol, results via `handle.update`.
    fn start_refresh(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.last_refresh = Some(Instant::now());
        self.refresh_due = false;

        let Some(handle) = self.handle.clone() else {
            return;
        };
        if self.rows.is_empty() {
            return;
        }

        let generation = self.generation;
        self.pending = self.rows.len();
        let symbols: Vec<String> = self.rows.iter().map(|r| r.symbol.clone()).collect();
        for symbol in symbols {
            let handle = handle.clone();
            std::thread::spawn(move || {
                let result = provider::provider().fetch_quote(&symbol);
                handle.update(move |s: &mut QuoteState, tx: &mut Tx| {
                    if s.generation != generation {
                        return; // a newer refresh cycle superseded this fetch
                    }
                    if let Some(row) = s.rows.iter_mut().find(|r| r.symbol == symbol) {
                        row.cell = match result {
                            Ok(quote) => RowCell::Ready(quote),
                            Err(error) => RowCell::Error(error),
                        };
                    }
                    s.pending = s.pending.saturating_sub(1);
                    if s.pending == 0 {
                        s.last_refresh = Some(Instant::now());
                        s.last_update_text = Some(now_hhmm());
                        tx.wake_after(REFRESH_INTERVAL);
                    }
                });
            });
        }
    }

    /// Saves the descriptor to its path (an untitled window asks where with a dialog).
    fn save(&mut self, tx: &mut Tx) {
        let Some(path) = self.path.clone() else {
            self.save_as(tx);
            return;
        };
        self.save_to(&path);
    }

    /// Opens a Save dialog and writes the descriptor where the user points.
    fn save_as(&mut self, tx: &mut Tx) {
        let options = rune::FileDialogOptions {
            title: "Save descriptor".into(),
            directory: Some(descriptor::ensure_default_dir()),
            file_name: Some(format!(
                "{}.yaml",
                slug(&self.name).unwrap_or_else(|| "sheet".to_string())
            )),
            ..rune::FileDialogOptions::default()
        };
        tx.save_file(
            options,
            |s: &mut QuoteState, result: rune::FileDialogResult, _| {
                if let Ok(Some(path)) = result {
                    s.path = Some(path.clone());
                    s.save_to(&path);
                }
            },
        );
    }

    /// Writes the descriptor file and clears the unsaved marker.
    fn save_to(&mut self, path: &std::path::Path) {
        let descriptor = Descriptor {
            name: self.name.clone(),
            symbols: self.rows.iter().map(|r| r.symbol.clone()).collect(),
        };
        match descriptor::save(path, &descriptor) {
            Ok(()) => {
                self.dirty = false;
                self.save_error = None;
                // A just-saved window becomes persistent: record it in the state file.
                if let Some(window) = self.window {
                    self.save_error = persist::upsert_sheet(&path.to_string_lossy(), window).err();
                }
            }
            Err(error) => self.save_error = Some(error),
        }
    }
}

/// A file-system-friendly version of the descriptor's name ("My Sheet" → "my-sheet").
fn slug(name: &str) -> Option<String> {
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

/// App-level shortcuts: Ctrl+R refreshes, Ctrl+S saves, Ctrl+Shift+S saves as,
/// Ctrl+W closes the window (Cmd on macOS via `is_command`).
fn quote_key(s: &mut QuoteState, event: &KeyEvent, tx: &mut Tx) -> bool {
    if event.is_command('r') {
        s.refresh_due = true;
        return true;
    }
    if event.is_command('s') {
        if event.mods.shift {
            s.save_as(tx);
        } else {
            s.save(tx);
        }
        return true;
    }
    if event.is_command('w') {
        tx.close_window();
        return true;
    }
    false
}

/// Saves the window's placement to the state file, debounced through `poll`.
fn quote_placement(s: &mut QuoteState, placement: WindowPlacement, tx: &mut Tx) -> bool {
    s.window = Some(persist::WindowBox::from_placement(&placement));
    if s.window_at.is_none() {
        s.window_at = Some(Instant::now());
        tx.wake_after(PLACEMENT_DEBOUNCE);
    }
    false
}

/// Saves the window's size and scale when they change (the Wayland path: no
/// positions are observable there, so `on_placement` never fires).
fn quote_geometry(s: &mut QuoteState, geometry: WindowGeometry, tx: &mut Tx) -> bool {
    let size = [geometry.physical_size.0, geometry.physical_size.1];
    let updated = match s.window {
        Some(window) => window.with_geometry(size, geometry.scale_factor, geometry.maximized),
        None => persist::WindowBox::default().with_geometry(
            size,
            geometry.scale_factor,
            geometry.maximized,
        ),
    };
    if s.window.as_ref() == Some(&updated) {
        return false; // only the output changed; nothing to save
    }
    s.window = Some(updated);
    if s.window_at.is_none() {
        s.window_at = Some(Instant::now());
        tx.wake_after(PLACEMENT_DEBOUNCE);
    }
    false
}

/// Flushes a settled placement change; an untitled window has nothing to attach it to.
fn quote_poll(s: &mut QuoteState, _clock: f64, tx: &mut Tx) -> bool {
    let mut changed = false;

    if let Some(changed_at) = s.window_at {
        let elapsed = changed_at.elapsed();
        if elapsed < PLACEMENT_DEBOUNCE {
            tx.wake_after(PLACEMENT_DEBOUNCE - elapsed);
        } else {
            s.window_at = None;
            if let (Some(window), Some(path)) = (s.window, &s.path) {
                s.save_error = persist::upsert_sheet(&path.to_string_lossy(), window).err();
                changed = true;
            }
        }
    }

    if s.pending > 0 {
        return changed;
    }
    let elapsed = s
        .last_refresh
        .map(|t| t.elapsed())
        .unwrap_or(REFRESH_INTERVAL);
    if s.refresh_due || elapsed >= REFRESH_INTERVAL {
        s.start_refresh();
        tx.wake_after(REFRESH_INTERVAL);
        return true;
    }
    tx.wake_after(REFRESH_INTERVAL - elapsed);
    changed
}

/// The window closed: drop its state-file entry, unless the whole app is quitting —
/// then the sheet should reopen on the next launch. Untitled windows leave nothing.
fn quote_closed(s: &mut QuoteState, _tx: &mut Tx) {
    let Some(path) = s.path.as_ref() else {
        return;
    };
    if s.quitting || rune::quitting() {
        return;
    }
    s.save_error = persist::remove_sheet(&path.to_string_lossy()).err();
    persist::note_sheet_closed(&path.to_string_lossy());
}

/// Builds the quote-sheet app: `path` marks a saved descriptor, `None` an untitled one;
/// `load_error` is shown when the descriptor file could not be read at open time. With
/// `persist_state` the window's placement and open-ness are saved to the state file;
/// headless runs pass `false` so they never touch the user's state.
pub fn app_for(
    path: Option<PathBuf>,
    descriptor: Descriptor,
    load_error: Option<String>,
    persist_state: bool,
) -> App<QuoteState> {
    // AppSpec::new takes a `&'static str`: one small leak per sheet window (bounded by
    // the sheets a user opens in a session).
    let title: &'static str = Box::leak(
        format!(
            "RustyTrade — {}",
            if descriptor.name.is_empty() {
                "Quote sheet"
            } else {
                &descriptor.name
            }
        )
        .into_boxed_str(),
    );
    let spec = AppSpec {
        poll: Some(quote_poll),
        on_key: Some(quote_key),
        ..AppSpec::new(title, (960.0, 620.0), || unreachable!(), window_view)
    };
    let mut app = theme::decorate(App::new(spec));
    if persist_state {
        app = app
            .on_placement(quote_placement)
            .on_window_geometry(quote_geometry)
            .on_quit(|s: &mut QuoteState, _| s.quitting = true)
            .on_close(quote_closed);
    }
    let handle = app.handle();
    let init_handle = handle.clone();
    app.init(move || {
        let mut state = QuoteState::new(Some(init_handle), path, descriptor);
        state.save_error = load_error;
        state
    })
}

/// Wall-clock `HH:MM` for the status line (UTC, no date crate).
fn now_hhmm() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    time::format_timestamp(secs, true)
}

fn status_line(s: &QuoteState) -> String {
    if let Some(error) = &s.save_error {
        return format!("Save failed: {error}");
    }
    if let Some(error) = &s.add_error {
        return error.clone();
    }
    if let Some((first, rest)) = s.verifying.split_first() {
        return match rest.first() {
            Some(_) => format!("Checking {} and {} more…", first, rest.len()),
            None => format!("Checking {first}…"),
        };
    }
    if s.pending > 0 {
        return format!("Fetching {} of {}…", s.rows.len() - s.pending, s.rows.len());
    }
    let saved = if s.dirty { " · unsaved" } else { "" };
    match &s.last_update_text {
        Some(at) => format!("{} symbols · updated {} UTC{saved}", s.rows.len(), at),
        None => format!("{} symbols{saved}", s.rows.len()),
    }
}

fn title_text(s: &QuoteState) -> String {
    if s.name.is_empty() {
        "Quote sheet".to_string()
    } else {
        s.name.clone()
    }
}

/// The quote-sheet window's whole view.
pub fn window_view(s: &QuoteState, cx: &mut Cx<QuoteState>) -> El {
    let k = Kit::neutral(theme::dark(cx.system_dark()));
    let mut layer = Vec::new();
    let [top, right, bottom, left] = cx.safe_area();
    let padded = |el: El| {
        col()
            .w_full()
            .h_full()
            .fill(theme::page_fill(&k)) // root fill: Rune's window clear color comes from here
            .pt(20.0 + top)
            .pr(20.0 + right)
            .pb(20.0 + bottom)
            .pl(20.0 + left)
            .child(el)
    };

    let dirty_mark = if s.dirty { " •" } else { "" };
    let title = text(format!("{}{dirty_mark}", title_text(s)))
        .key("sheet-title")
        .font(type_::TITLE)
        .color(k.c.text_base);
    let status = text(status_line(s))
        .key("sheet-status")
        .font(k.ty.text_small)
        .color(k.c.text_muted);

    let field = text_input(&s.input, k.ty.body)
        .key("sheet-symbol-input")
        .label("Symbol")
        .placeholder("Add a symbol (e.g. AAPL)", k.c.text_faint)
        .color(k.c.text_base)
        .grow(1.0)
        .h(36.0)
        .padding(10.0)
        .radius(k.radius.md)
        .fill(k.c.bg_base)
        .on_edit(|s: &mut QuoteState| &mut s.input)
        .on_submit(|s: &mut QuoteState, _| s.add_symbol());

    let add = Button::new("Add")
        .variant(ButtonVariant::Submit)
        .on_press(QuoteState::add_symbol)
        .build(&k);
    let refresh = Button::new("Refresh")
        .on_press(|s: &mut QuoteState| s.refresh_due = true)
        .build(&k);

    let body = col()
        .w_full()
        .h_full()
        .gap(10.0)
        .fill(theme::page_fill(&k))
        .child(sheet_menu_bar(s, &k, &mut layer))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(12.0)
                .child(title)
                .child(status),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(field)
                .child(add)
                .child(refresh),
        )
        .child(
            col()
                .key("sheet-frame")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .radius(k.radius.md)
                .border(1.0, k.c.border_muted)
                .fill(k.c.bg_base)
                .clip_rounded(k.radius.md)
                .child(sheet_table(s, &k)),
        );

    let body = padded(body);

    let body = if let Some((symbol, point)) = s.menu.as_ref() {
        let remove = symbol.clone();
        context_menu("sheet-row-menu", body, Some(*point))
            .item(
                MenuItem::new(format!("Remove {remove}")).on_select(move |s: &mut QuoteState| {
                    s.remove_symbol(&remove);
                    s.menu = None;
                }),
            )
            .on_close(|s: &mut QuoteState| s.menu = None)
            .build(&k, &mut layer)
    } else {
        body
    };

    if let Some(matches) = &s.suggestions {
        let mut dialog = Dialog::new(
            "sheet-suggestions",
            format!("No quote for '{}' — did you mean:", s.suggestions_query),
        )
        .fit()
        .open(true)
        .on_close(|s: &mut QuoteState| s.suggestions = None);
        for (i, suggestion) in matches.iter().enumerate() {
            let symbol = suggestion.symbol.clone();
            dialog = dialog.child(
                row()
                    .key(format!("sheet-suggestion{i}"))
                    .w_full()
                    .padding(8.0)
                    .gap(12.0)
                    .radius(k.radius.sm)
                    .on_press(move |s: &mut QuoteState| s.pick_suggestion(symbol.clone()))
                    .child(
                        text(&suggestion.symbol)
                            .font(k.ty.ui_medium)
                            .color(k.c.text_base),
                    )
                    .child(
                        text(&suggestion.name)
                            .font(k.ty.text_small)
                            .color(k.c.text_muted)
                            .wrap()
                            .grow(1.0)
                            .shrink(),
                    )
                    .child(
                        text(&suggestion.exchange)
                            .font(k.ty.text_small)
                            .color(k.c.text_muted),
                    ),
            );
        }
        dialog.build(&k, &mut layer);
    }

    root(body, layer)
}

/// The quote-sheet's menu bar: File (Refresh / Save / Save as / Close window).
fn sheet_menu_bar(s: &QuoteState, k: &Kit, layer: &mut Vec<El>) -> El {
    // A row keeps the trigger wrapper at its natural width: as a direct column child it
    // would stretch full width and clicks at its centre would miss the button.
    row().child(sheet_file_menu(s, k, layer))
}

fn sheet_file_menu(s: &QuoteState, k: &Kit, layer: &mut Vec<El>) -> El {
    let open = s.open_menu == Some(SheetMenu::File);
    let trigger = Button::new("File")
        .variant(ButtonVariant::Ghost)
        .expanded(open)
        .on_press(|st: &mut QuoteState| {
            st.open_menu = if st.open_menu == Some(SheetMenu::File) {
                None
            } else {
                Some(SheetMenu::File)
            };
        })
        .build(k);
    Menu::new("sheet-menu-file")
        .trigger(trigger)
        .placement(Placement::BottomStart)
        .open(open)
        .on_close(|st: &mut QuoteState| st.open_menu = None)
        .item(
            MenuItem::new("Refresh now")
                .shortcut("Ctrl+R")
                .on_select(|st: &mut QuoteState| {
                    st.open_menu = None;
                    st.refresh_due = true;
                }),
        )
        .item(
            MenuItem::new("Save descriptor")
                .shortcut("Ctrl+S")
                .on_select_tx(|st: &mut QuoteState, tx: &mut Tx| {
                    st.open_menu = None;
                    st.save(tx);
                }),
        )
        .item(
            MenuItem::new("Save descriptor as…")
                .shortcut("Ctrl+Shift+S")
                .on_select_tx(|st: &mut QuoteState, tx: &mut Tx| {
                    st.open_menu = None;
                    st.save_as(tx);
                }),
        )
        .separator()
        .item(
            MenuItem::new("Close window")
                .shortcut("Ctrl+W")
                .on_select_tx(|st: &mut QuoteState, tx: &mut Tx| {
                    st.open_menu = None;
                    tx.close_window();
                }),
        )
        .build(k, layer)
}

/// The quote table: same columns as the watchlist; a click opens the symbol's chart.
fn sheet_table(s: &QuoteState, k: &Kit) -> El {
    let cell_k = k.clone();
    Table::new(
        |s: &QuoteState| &s.table,
        |s: &mut QuoteState| &mut s.table,
        |s: &QuoteState| s.rows.len(),
        |s: &QuoteState, i| std::borrow::Cow::Borrowed(s.rows[i].symbol.as_str()),
    )
    .name("Quote sheet")
    .column(TableColumn::new("actions", "").width(56.0).min(48.0))
    .column(
        TableColumn::new("symbol", "Symbol")
            .width(100.0)
            .min(80.0)
            .sortable(),
    )
    .column(
        TableColumn::new("name", "Name")
            .flex(2.0)
            .min(140.0)
            .sortable(),
    )
    .column(
        TableColumn::new("price", "Price")
            .width(110.0)
            .min(90.0)
            .align(rune::Align::End)
            .sortable(),
    )
    .column(
        TableColumn::new("change", "Change")
            .width(110.0)
            .min(90.0)
            .align(rune::Align::End)
            .sortable(),
    )
    .column(
        TableColumn::new("change_pct", "Change %")
            .width(110.0)
            .min(90.0)
            .align(rune::Align::End)
            .sortable(),
    )
    .column(
        TableColumn::new("low", "Low")
            .width(110.0)
            .min(90.0)
            .align(rune::Align::End),
    )
    .column(
        TableColumn::new("high", "High")
            .width(110.0)
            .min(90.0)
            .align(rune::Align::End),
    )
    .column(
        TableColumn::new("currency", "Currency")
            .width(100.0)
            .min(80.0)
            .sortable(),
    )
    .cell(move |s: &QuoteState, i, col| {
        if col == "actions" {
            let symbol = s.rows[i].symbol.clone();
            crate::sheet::actions_cell::<QuoteState>(
                &s.rows[i].symbol,
                &cell_k,
                move |_: &mut QuoteState| open_solo_chart(symbol.clone()),
            )
        } else {
            crate::sheet::cell(&s.rows[i], col, &cell_k)
        }
    })
    .row(|s: &QuoteState, i, el| {
        let symbol = s.rows[i].symbol.clone();
        let chart_symbol = symbol.clone();
        el.on_press(move |_: &mut QuoteState| open_solo_chart(chart_symbol.clone()))
            .on_secondary_press(move |s: &mut QuoteState, point, _| {
                s.menu = Some((symbol.clone(), point));
            })
    })
    .on_open(|_: &mut QuoteState, symbol, _| open_solo_chart(symbol.to_string()))
    .on_sort(|s: &mut QuoteState, col, dir, _| sort_row_list(&mut s.rows, col, dir))
    .zebra(true)
    .build(s, k)
    .grow(1.0)
    .min_h(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{Env, Key, Mods, Runtime};

    fn descriptor(name: &str, symbols: &[&str]) -> Descriptor {
        Descriptor {
            name: name.into(),
            symbols: symbols.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    #[test]
    fn a_new_sheet_sorts_and_marks_its_state() {
        let state = QuoteState::new(None, None, descriptor("Test", &["TSLA", "AAPL"]));
        let symbols: Vec<&str> = state.rows.iter().map(|r| r.symbol.as_str()).collect();
        assert_eq!(symbols, vec!["AAPL", "TSLA"]);
        assert!(state.refresh_due, "the initial fetch runs");
        assert!(!state.dirty, "a freshly loaded sheet is saved");
        assert_eq!(state.path, None, "no path: untitled");
    }

    #[test]
    fn add_and_remove_symbols_mark_the_sheet_dirty() {
        let mut state = QuoteState::new(None, None, descriptor("Test", &["AAPL"]));
        state.refresh_due = false;

        state.input = TextEdit::new("itm");
        state.add_symbol();
        assert!(state.dirty, "an added symbol is unsaved");
        assert!(state.rows.iter().any(|r| r.symbol == "ITM"));

        state.dirty = false;
        state.remove_symbol("ITM");
        assert!(state.dirty, "a removed symbol is unsaved");
        assert!(!state.rows.iter().any(|r| r.symbol == "ITM"));
    }

    #[test]
    fn slug_turns_names_into_file_names() {
        assert_eq!(slug("My Sheet"), Some("my-sheet".to_string()));
        assert_eq!(slug("Crypto!"), Some("crypto".to_string()));
        assert_eq!(slug("   "), None);
    }

    #[test]
    fn saving_writes_the_descriptor_and_clears_dirty() {
        let path =
            std::env::temp_dir().join(format!("rustytrade-quote-save-{}.yaml", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut state = QuoteState::new(None, Some(path.clone()), descriptor("Saved", &["AAPL"]));
        state.dirty = true;
        state.save_to(&path);
        assert!(!state.dirty, "saved");
        assert_eq!(state.save_error, None);
        let loaded = descriptor::load(&path).expect("the file exists");
        assert_eq!(loaded, descriptor("Saved", &["AAPL"]));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_failed_symbol_check_adds_nothing_and_reports_the_error() {
        let mut state = QuoteState::new(None, None, descriptor("T", &[]));
        state.verifying.push("SGO".to_string());

        state.land_verification("SGO", Err("no data for SGO".into()));
        assert!(!state.rows.iter().any(|r| r.symbol == "SGO"));
        assert!(!state.dirty, "nothing changed");
        assert_eq!(state.add_error.as_deref(), Some("no data for SGO"));
        assert!(
            status_line(&state).contains("no data for SGO"),
            "{}",
            status_line(&state)
        );
    }

    #[test]
    fn a_successful_symbol_check_adds_the_row_and_marks_the_sheet_dirty() {
        let mut state = QuoteState::new(None, None, descriptor("T", &[]));
        state.refresh_due = false;
        state.verifying.push("ITM".to_string());

        state.land_verification("ITM", Ok(()));
        assert!(state.rows.iter().any(|r| r.symbol == "ITM"));
        assert!(state.refresh_due);
        assert!(state.dirty);
    }

    #[test]
    fn the_sheet_window_renders_its_name_and_rows() {
        let mut rt = Runtime::new(
            QuoteState::new(None, None, descriptor("Crypto", &["BTC-EUR"])),
            window_view,
            (960.0, 620.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        assert!(texts.iter().any(|t| t == "Crypto"), "title: {texts:?}");
        assert!(texts.iter().any(|t| t == "BTC-EUR"), "row: {texts:?}");
        assert!(texts.iter().any(|t| t == "File"), "menu bar: {texts:?}");
    }

    #[test]
    fn every_row_leads_with_chart_and_news_icons() {
        let mut rt = Runtime::new(
            QuoteState::new(None, None, descriptor("T", &["BTC-EUR"])),
            window_view,
            (960.0, 620.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let icons: Vec<_> = rt
            .elements()
            .into_iter()
            .filter(|e| e.role == "icon")
            .collect();
        for key in ["chart-BTC-EUR", "news-BTC-EUR"] {
            assert!(
                icons.iter().any(|e| e.key.as_deref() == Some(key)),
                "row {key} icon: {icons:?}"
            );
        }
    }

    #[test]
    fn ctrl_r_refreshes_through_the_sheet_key_handler() {
        let mut rt = Runtime::new(
            QuoteState::new(None, None, descriptor("T", &[])),
            window_view,
            (960.0, 620.0),
            Env::new(true, 1.0),
        );
        rt.on_key = Some(quote_key);
        rt.frame(0.0);
        rt.update(|s, _| s.refresh_due = false);
        rt.frame(0.0);
        assert!(!rt.state.refresh_due);
        rt.key(KeyEvent {
            key: Key::Command('r'),
            mods: Mods::default(),
        });
        rt.frame(0.0);
        assert!(rt.state.refresh_due, "Ctrl+R schedules a refresh");
    }
}

#[cfg(test)]
mod menu_tests {
    use super::*;
    use rune::{Env, Runtime};

    #[test]
    fn the_file_menu_opens_and_lists_the_save_actions() {
        let mut rt = Runtime::new(
            QuoteState::new(
                None,
                None,
                Descriptor {
                    name: "T".into(),
                    symbols: vec![],
                },
            ),
            window_view,
            (960.0, 620.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let (x, y) = rt.find("sheet-menu-file-trigger").expect("File trigger");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(rt.state.open_menu, Some(SheetMenu::File));
        let texts: Vec<String> = rt
            .elements()
            .iter()
            .filter_map(|e| e.text.clone())
            .collect();
        for expected in [
            "Refresh now",
            "Save descriptor",
            "Save descriptor as\u{2026}",
            "Close window",
        ] {
            assert!(texts.iter().any(|t| t == expected), "{expected}: {texts:?}");
        }
    }

    #[test]
    fn refresh_now_from_the_menu_schedules_a_refresh() {
        let mut rt = Runtime::new(
            QuoteState::new(
                None,
                None,
                Descriptor {
                    name: "T".into(),
                    symbols: vec![],
                },
            ),
            window_view,
            (960.0, 620.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt.update(|s, _| {
            s.refresh_due = false;
            s.open_menu = Some(SheetMenu::File);
        });
        rt.frame(0.0);
        let (x, y) = rt.find("sheet-menu-file-item0").expect("Refresh now item");
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert!(rt.state.refresh_due, "the menu item scheduled a refresh");
        assert_eq!(rt.state.open_menu, None, "the menu closed");
    }
}
