//! The quote-list table built from `rune_kit::Table` (the active tab's rows).

use std::borrow::Cow;

use rune::{Align, Curve, Easing, El, Transition, icon, row};
use rune_kit::{Cell, Kit, Table, TableColumn};

use crate::chart;
use crate::lists::{Row, RowCell};
use crate::news;
use crate::watch::{State, open_chart, sort_active_rows};

/// Builds the watchlist table for the current state.
pub fn table(s: &State, k: &Kit) -> El {
    // Table builders take `'static` closures, so the kit is cloned into them.
    let cell_k = k.clone();
    Table::new(
        |s: &State| &s.lists[s.active].table,
        |s: &mut State| &mut s.lists[s.active].table,
        |s: &State| s.lists[s.active].rows.len(),
        |s: &State, i| Cow::Borrowed(s.lists[s.active].rows[i].symbol.as_str()),
    )
    .name(s.active().name.clone())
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
            .align(Align::End)
            .sortable(),
    )
    .column(
        TableColumn::new("change", "Change")
            .width(110.0)
            .min(90.0)
            .align(Align::End)
            .sortable(),
    )
    .column(
        TableColumn::new("change_pct", "Change %")
            .width(110.0)
            .min(90.0)
            .align(Align::End)
            .sortable(),
    )
    .column(
        TableColumn::new("low", "Low")
            .width(110.0)
            .min(90.0)
            .align(Align::End),
    )
    .column(
        TableColumn::new("high", "High")
            .width(110.0)
            .min(90.0)
            .align(Align::End),
    )
    .column(
        TableColumn::new("currency", "Currency")
            .width(100.0)
            .min(80.0)
            .sortable(),
    )
    .cell(move |s: &State, i, col| {
        if col == "actions" {
            let symbol = s.lists[s.active].rows[i].symbol.clone();
            let row_symbol = symbol.clone();
            actions_cell::<State>(&symbol, &cell_k, move |s: &mut State| {
                open_chart(s, row_symbol.clone())
            })
        } else {
            cell(&s.lists[s.active].rows[i], col, &cell_k)
        }
    })
    .row(|s: &State, i, el| {
        // Secondary press on a row opens its context menu; a click opens the chart.
        // Rows are keyed by symbol inside the table; the opacity transition gives
        // them a soft entrance/exit when symbols are added or removed.
        let symbol = s.lists[s.active].rows[i].symbol.clone();
        let chart_symbol = symbol.clone();
        el.transition(Transition::opacity())
            .transition_motion(
                Curve::tween(0.20, Easing::EASE_OUT),
                Curve::tween(0.18, Easing::EASE_OUT),
            )
            .on_press(move |s: &mut State| open_chart(s, chart_symbol.clone()))
            .on_secondary_press(move |s: &mut State, point, _| {
                s.menu = Some((symbol.clone(), point));
            })
    })
    .on_open(|s: &mut State, symbol, _| open_chart(s, symbol.to_string()))
    .on_sort(|s: &mut State, col, dir, _| sort_active_rows(s, col, dir))
    .zebra(true)
    .build(s, k)
    .grow(1.0)
    .min_h(0.0)
}

/// One table cell: shared by the watchlist and quote-sheet tables.
pub(crate) fn cell(row: &Row, col: &str, k: &Kit) -> Cell {
    let RowCell::Ready(quote) = &row.cell else {
        return match (&row.cell, col) {
            (RowCell::Error(error), "name") => {
                // Cell text truncates with a full-text tooltip, so long errors stay readable.
                Cell::text(error.clone()).color(k.c.danger.fg)
            }
            (_, "symbol") => Cell::text(&row.symbol),
            (_, "name") => Cell::text("Loading…").muted(),
            _ => Cell::text("—").muted(),
        };
    };
    match col {
        "symbol" => Cell::text(&quote.symbol),
        "name" => Cell::text(&quote.name).muted(),
        "price" => Cell::text(format!("{:.2}", quote.price)).mono(),
        "change" => signed(quote.change, |v| format!("{v:+.2}"), k),
        "change_pct" => signed(quote.change_pct, |v| format!("{v:+.2} %"), k),
        "low" => optional(quote.day_low, k),
        "high" => optional(quote.day_high, k),
        "currency" => Cell::text(&quote.currency).muted(),
        _ => Cell::text(""),
    }
}

/// The row-leading action glyphs: chart, then news. Pressing either opens the
/// symbol's window; the rest of the row keeps its own click behaviour. Shared by the
/// watchlist and quote-sheet tables; `S` is the window's state type and `open_chart`
/// the window's own chart opener (the watchlist tracks its chart windows, the quote
/// sheet opens them standalone).
pub(crate) fn actions_cell<S: 'static>(
    symbol: &str,
    k: &Kit,
    open_chart: impl Fn(&mut S) + Clone + 'static,
) -> Cell {
    let news_symbol = symbol.to_string();
    Cell::el(
        row()
            .gap(8.0)
            .center_y()
            .child(
                icon(&chart::CHART_ICON, 16.0)
                    .key(format!("chart-{symbol}"))
                    .color(k.c.icon_muted)
                    .on_press(open_chart),
            )
            .child(
                icon(&news::NEWS_ICON, 16.0)
                    .key(format!("news-{symbol}"))
                    .color(k.c.icon_muted)
                    .on_press(move |_: &mut S| news::open_window(news_symbol.clone(), None)),
            ),
    )
}

fn signed(value: Option<f64>, format: impl Fn(f64) -> String, k: &Kit) -> Cell {
    match value {
        Some(v) if v > 0.0 => Cell::text(format(v)).mono().color(k.c.success.fg),
        Some(v) if v < 0.0 => Cell::text(format(v)).mono().color(k.c.danger.fg),
        Some(v) => Cell::text(format(v)).mono().muted(),
        None => Cell::text("—").muted(),
    }
}

fn optional(value: Option<f64>, _k: &Kit) -> Cell {
    match value {
        Some(v) => Cell::text(format!("{v:.2}")).mono(),
        None => Cell::text("—").muted(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::Quote;

    fn quote(symbol: &str, price: f64, change: f64) -> Quote {
        Quote {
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
        }
    }

    struct TestState {
        rows: Vec<Row>,
        table: rune_kit::TableState,
    }

    fn view(s: &TestState, _cx: &mut rune::Cx<TestState>) -> El {
        let k = Kit::neutral(true);
        let cell_k = k.clone();
        Table::new(
            |s: &TestState| &s.table,
            |s: &mut TestState| &mut s.table,
            |s: &TestState| s.rows.len(),
            |s: &TestState, i| Cow::Borrowed(s.rows[i].symbol.as_str()),
        )
        .column(TableColumn::new("symbol", "Symbol").width(90.0))
        .column(TableColumn::new("name", "Name").width(90.0))
        .column(
            TableColumn::new("price", "Price")
                .width(90.0)
                .align(Align::End),
        )
        .column(
            TableColumn::new("change", "Change")
                .width(90.0)
                .align(Align::End),
        )
        .cell(move |s: &TestState, i, col| cell(&s.rows[i], col, &cell_k))
        .build(s, &k)
    }

    fn render_texts(rows: Vec<Row>) -> Vec<String> {
        use rune::{Env, Runtime};

        let state = TestState {
            rows,
            table: rune_kit::TableState::new(),
        };
        let mut rt = Runtime::new(state, view, (400.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.elements().into_iter().filter_map(|e| e.text).collect()
    }

    #[test]
    fn ready_rows_render_values() {
        let rows = vec![Row {
            symbol: "UP".into(),
            cell: RowCell::Ready(quote("UP", 110.0, 10.0)),
        }];
        let texts = render_texts(rows);
        assert!(texts.iter().any(|t| t == "UP"), "symbol cell: {texts:?}");
        assert!(texts.iter().any(|t| t == "110.00"), "price cell: {texts:?}");
        assert!(
            texts.iter().any(|t| t == "+10.00"),
            "change cell: {texts:?}"
        );
    }

    #[test]
    fn loading_and_error_rows_render_placeholders() {
        let rows = vec![
            Row {
                symbol: "NEW".into(),
                cell: RowCell::Loading,
            },
            Row {
                symbol: "BAD".into(),
                cell: RowCell::Error("request failed".into()),
            },
        ];
        let texts = render_texts(rows);
        assert!(
            texts.iter().any(|t| t == "NEW"),
            "loading symbol: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "Loading…"),
            "loading placeholder: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "—"),
            "dash placeholders: {texts:?}"
        );
        assert!(
            texts.iter().any(|t| t == "request failed"),
            "error cell: {texts:?}"
        );
    }
}
