//! Stroke glyphs drawn in the house icon style (like the chart and news glyphs),
//! for the toolbar actions rune-kit's glyph set does not cover.

use rune::Icon;

/// The refresh glyph (circular arrow): refreshes the quotes now.
pub static REFRESH_ICON: Icon = Icon {
    name: "refresh",
    view: 24.0,
    body: r#"<path d="M21 12a9 9 0 1 1-9-9c2.52 0 4.93 1 6.74 2.74L21 8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/><path d="M21 3v5h-5" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// The save glyph (floppy disk): saves the active list's descriptor.
pub static SAVE_ICON: Icon = Icon {
    name: "save",
    view: 24.0,
    body: r#"<path d="M15.2 3a2 2 0 0 1 1.4.6l3.8 3.8a2 2 0 0 1 .6 1.4V19a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/><path d="M17 21v-7a1 1 0 0 0-1-1H8a1 1 0 0 0-1 1v7" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/><path d="M7 3v4a1 1 0 0 0 1 1h7" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// The overflow-menu glyph (three horizontal lines): opens the app menu.
pub static MENU_ICON: Icon = Icon {
    name: "menu",
    view: 24.0,
    body: r#"<path d="M4 6h16" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/><path d="M4 12h16" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/><path d="M4 18h16" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};

/// The quote-list glyph (rows with leading dots): a list's tab icon.
pub static LIST_ICON: Icon = Icon {
    name: "list",
    view: 24.0,
    body: r#"<path d="M8 6h13" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/><path d="M8 12h13" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/><path d="M8 18h13" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/><path d="M3 6h.01" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/><path d="M3 12h.01" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/><path d="M3 18h.01" stroke="currentColor" stroke-width="1.5" stroke-linecap="round"/>"#,
};
