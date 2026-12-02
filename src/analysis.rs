//! Price-action analysis: pure functions over a candle series, no UI.
//!
//! This is the seam between the chart window and the market-structure
//! heuristics: swing pivots (fractal highs/lows), support/resistance levels
//! (clustered pivot prices), a linear-regression trend channel and Japanese
//! candlestick patterns (hammer, shooting star, engulfing). Everything is
//! deterministic and unit-tested here; `chart.rs` only maps the results onto
//! the plot's view box.

use crate::provider::Candle;

/// Candles required on each side of a pivot for it to count as a swing.
pub const PIVOT_LOOKBACK: usize = 5;

/// Cluster tolerance for pivot prices, as a fraction of the cluster's mean
/// price (2 %: a €100 level and a €101.5 touch are the same zone).
pub const LEVEL_TOLERANCE_PCT: f64 = 0.02;

/// Pivots a level must gather before it is reported (a single touch is noise).
pub const MIN_TOUCHES: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwingKind {
    High,
    Low,
}

/// A swing point: the local extreme of a window of `2 * PIVOT_LOOKBACK + 1`
/// candles (a fractal pivot).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Swing {
    pub index: usize,
    pub price: f64,
    pub kind: SwingKind,
}

/// Swing highs and lows across the series. The first and last `lookback`
/// candles cannot be pivots (an incomplete window); production uses
/// [`PIVOT_LOOKBACK`] (see [`levels`]).
pub fn swings_with_lookback(candles: &[Candle], lookback: usize) -> Vec<Swing> {
    let mut out = Vec::new();
    if candles.len() < 2 * lookback + 1 {
        return out;
    }
    for i in lookback..candles.len() - lookback {
        let window = &candles[i - lookback..=i + lookback];
        let high = candles[i].high;
        let low = candles[i].low;
        let is_high = window
            .iter()
            .enumerate()
            .all(|(j, c)| j == lookback || c.high < high);
        let is_low = window
            .iter()
            .enumerate()
            .all(|(j, c)| j == lookback || c.low > low);
        if is_high {
            out.push(Swing {
                index: i,
                price: high,
                kind: SwingKind::High,
            });
        }
        if is_low {
            out.push(Swing {
                index: i,
                price: low,
                kind: SwingKind::Low,
            });
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LevelKind {
    /// Below the latest close: price historically bounced off it.
    Support,
    /// Above the latest close: price historically stalled there.
    Resistance,
}

/// A horizontal support/resistance zone: the mean of a cluster of pivot
/// prices within [`LEVEL_TOLERANCE_PCT`] of each other, with its touch count.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Level {
    pub price: f64,
    pub kind: LevelKind,
    pub touches: usize,
}

/// Support/resistance levels from the series' swing pivots, nearest to the
/// latest close last. Levels are classified against the latest close; a level
/// sitting exactly at the close counts as support (it is holding the price).
pub fn levels(candles: &[Candle]) -> Vec<Level> {
    levels_with_lookback(candles, PIVOT_LOOKBACK)
}

/// [`levels`] with an explicit pivot lookback (tests use small windows).
pub fn levels_with_lookback(candles: &[Candle], lookback: usize) -> Vec<Level> {
    let Some(last_close) = candles.last().map(|c| c.close) else {
        return Vec::new();
    };
    let mut prices: Vec<f64> = swings_with_lookback(candles, lookback)
        .into_iter()
        .map(|s| s.price)
        .collect();
    prices.sort_by(|a, b| a.total_cmp(b));

    // Greedy clustering over the sorted prices.
    let mut clusters: Vec<Vec<f64>> = Vec::new();
    for price in prices {
        match clusters.last_mut() {
            Some(cluster)
                if (price - cluster_mean(cluster)).abs()
                    <= LEVEL_TOLERANCE_PCT * cluster_mean(cluster) =>
            {
                cluster.push(price);
            }
            _ => clusters.push(vec![price]),
        }
    }

    let mut out: Vec<Level> = clusters
        .into_iter()
        .filter(|cluster| cluster.len() >= MIN_TOUCHES)
        .map(|cluster| {
            let price = cluster_mean(&cluster);
            Level {
                price,
                kind: if price <= last_close {
                    LevelKind::Support
                } else {
                    LevelKind::Resistance
                },
                touches: cluster.len(),
            }
        })
        .collect();
    out.sort_by(|a, b| {
        (a.price - last_close)
            .abs()
            .total_cmp(&(b.price - last_close).abs())
    });
    out
}

fn cluster_mean(cluster: &[f64]) -> f64 {
    cluster.iter().sum::<f64>() / cluster.len() as f64
}

/// A linear-regression trend channel over the close series: a mid line (the
/// least-squares fit) with upper and lower rails at the extreme residuals of
/// the closes from that line. `None` when fewer than two closes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Channel {
    pub slope: f64,
    pub intercept: f64,
    /// Largest amount a close sits *above* the mid line (≥ 0).
    pub upper_dev: f64,
    /// Largest amount a close sits *below* the mid line (≥ 0).
    pub lower_dev: f64,
}

impl Channel {
    /// The mid line's value at candle index `x`.
    pub fn mid(&self, x: f64) -> f64 {
        self.intercept + self.slope * x
    }

    pub fn upper(&self, x: f64) -> f64 {
        self.mid(x) + self.upper_dev
    }

    pub fn lower(&self, x: f64) -> f64 {
        self.mid(x) - self.lower_dev
    }
}

pub fn channel(closes: &[f64]) -> Option<Channel> {
    let n = closes.len();
    if n < 2 {
        return None;
    }
    let mean_x = (n - 1) as f64 / 2.0;
    let mean_y = closes.iter().sum::<f64>() / n as f64;
    let mut cov = 0.0;
    let mut var = 0.0;
    for (x, &y) in closes.iter().enumerate() {
        let dx = x as f64 - mean_x;
        cov += dx * (y - mean_y);
        var += dx * dx;
    }
    if var == 0.0 {
        return None;
    }
    let slope = cov / var;
    let intercept = mean_y - slope * mean_x;
    let mut upper_dev = 0.0_f64;
    let mut lower_dev = 0.0_f64;
    for (x, &y) in closes.iter().enumerate() {
        let residual = y - (intercept + slope * x as f64);
        upper_dev = upper_dev.max(residual);
        lower_dev = lower_dev.max(-residual);
    }
    Some(Channel {
        slope,
        intercept,
        upper_dev,
        lower_dev,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternKind {
    /// Small body at the top of the range, long lower wick: sellers pushed
    /// down, buyers took it back.
    Hammer,
    /// Small body at the bottom of the range, long upper wick: the mirror image.
    ShootingStar,
    /// A bullish body that swallows the previous bearish body.
    BullishEngulfing,
    /// A bearish body that swallows the previous bullish body.
    BearishEngulfing,
}

impl PatternKind {
    pub fn label(&self) -> &'static str {
        match self {
            PatternKind::Hammer => "Hammer",
            PatternKind::ShootingStar => "Shooting star",
            PatternKind::BullishEngulfing => "Bullish engulfing",
            PatternKind::BearishEngulfing => "Bearish engulfing",
        }
    }

    pub fn is_bullish(&self) -> bool {
        matches!(self, PatternKind::Hammer | PatternKind::BullishEngulfing)
    }
}

/// A candlestick pattern detected at candle `index`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pattern {
    pub index: usize,
    pub kind: PatternKind,
}

/// Scans the series for classic reversal candlestick patterns, in order of
/// appearance. Doji-shaped candles (zero body, which includes rows whose
/// OHLC fields were mirrored from the close by the parser) never match.
pub fn patterns(candles: &[Candle]) -> Vec<Pattern> {
    let mut out = Vec::new();
    for i in 0..candles.len() {
        let kind = single_pattern(&candles[i]).or_else(|| {
            i.checked_sub(1)
                .and_then(|prev_index| candles.get(prev_index))
                .and_then(|prev| engulfing(prev, &candles[i]))
        });
        if let Some(kind) = kind {
            out.push(Pattern { index: i, kind });
        }
    }
    out
}

/// Wicks/body metrics of one candle.
struct Anatomy {
    body: f64,
    upper_wick: f64,
    lower_wick: f64,
}

fn anatomy(candle: &Candle) -> Anatomy {
    let (top, bottom) = if candle.close >= candle.open {
        (candle.close, candle.open)
    } else {
        (candle.open, candle.close)
    };
    Anatomy {
        body: top - bottom,
        upper_wick: candle.high - top,
        lower_wick: bottom - candle.low,
    }
}

/// Tolerance for wick/body comparisons: wick lengths and bodies differ by
/// sub-cent amounts on real series, so equalities get a hair of slack.
const EPS: f64 = 1e-9;

fn single_pattern(candle: &Candle) -> Option<PatternKind> {
    let a = anatomy(candle);
    if a.body <= EPS {
        return None; // doji: no pressure to read
    }
    if a.lower_wick >= 2.0 * a.body && a.upper_wick <= a.body + EPS {
        Some(PatternKind::Hammer)
    } else if a.upper_wick >= 2.0 * a.body && a.lower_wick <= a.body + EPS {
        Some(PatternKind::ShootingStar)
    } else {
        None
    }
}

fn engulfing(prev: &Candle, candle: &Candle) -> Option<PatternKind> {
    let (prev_bear, cur_bull) = (prev.close < prev.open, candle.close > candle.open);
    let (prev_body, cur_body) = (
        (prev.close - prev.open).abs(),
        (candle.close - candle.open).abs(),
    );
    if prev_body <= EPS || cur_body <= prev_body + EPS {
        return None;
    }
    // A bullish body swallows the previous bearish one from below; a bearish
    // body swallows the previous bullish one from above.
    let swallows = if cur_bull {
        candle.open <= prev.close + EPS && candle.close >= prev.open - EPS
    } else {
        candle.open >= prev.close - EPS && candle.close <= prev.open + EPS
    };
    if !swallows {
        return None;
    }
    if prev_bear && cur_bull {
        Some(PatternKind::BullishEngulfing)
    } else if !prev_bear && !cur_bull {
        Some(PatternKind::BearishEngulfing)
    } else {
        None
    }
}

// --- Chart patterns (figures) -------------------------------------------------

/// Reversal and continuation figures traced by the price (chart patterns).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChartPattern {
    HeadAndShoulders,
    InverseHeadAndShoulders,
    DoubleTop,
    DoubleBottom,
    AscendingTriangle,
    DescendingTriangle,
    SymmetricalTriangle,
    BullishFlag,
    BearishFlag,
    BullishPennant,
    BearishPennant,
    CupAndHandle,
}

impl ChartPattern {
    pub fn label(&self) -> &'static str {
        match self {
            ChartPattern::HeadAndShoulders => "Head and shoulders",
            ChartPattern::InverseHeadAndShoulders => "Inverse head and shoulders",
            ChartPattern::DoubleTop => "Double top",
            ChartPattern::DoubleBottom => "Double bottom",
            ChartPattern::AscendingTriangle => "Ascending triangle",
            ChartPattern::DescendingTriangle => "Descending triangle",
            ChartPattern::SymmetricalTriangle => "Symmetrical triangle",
            ChartPattern::BullishFlag => "Bullish flag",
            ChartPattern::BearishFlag => "Bearish flag",
            ChartPattern::BullishPennant => "Bullish pennant",
            ChartPattern::BearishPennant => "Bearish pennant",
            ChartPattern::CupAndHandle => "Cup and handle",
        }
    }

    pub fn is_bullish(&self) -> bool {
        matches!(
            self,
            ChartPattern::InverseHeadAndShoulders
                | ChartPattern::DoubleBottom
                | ChartPattern::AscendingTriangle
                | ChartPattern::BullishFlag
                | ChartPattern::BullishPennant
                | ChartPattern::CupAndHandle
        )
    }

    pub fn is_bearish(&self) -> bool {
        matches!(
            self,
            ChartPattern::HeadAndShoulders
                | ChartPattern::DoubleTop
                | ChartPattern::DescendingTriangle
                | ChartPattern::BearishFlag
                | ChartPattern::BearishPennant
        )
    }
}

/// Two tops/bottoms within this relative tolerance form a double top/bottom.
pub const DOUBLE_EXTREME_TOLERANCE_PCT: f64 = 0.02;
/// The valley between a double top's peaks (the rim between a double bottom's
/// lows) must sit at least this far from the extremes.
pub const DOUBLE_VALLEY_DEPTH_PCT: f64 = 0.03;
/// H&S: the head must clear the shoulders' mean by this much.
pub const HEAD_DEPTH_PCT: f64 = 0.01;
/// H&S: the shoulders stay within this tolerance of each other.
pub const SHOULDER_TOLERANCE_PCT: f64 = 0.03;
/// A triangle boundary line whose total change stays within this is "flat".
pub const TRIANGLE_LINE_TOLERANCE_PCT: f64 = 0.03;
/// Flag/pennant: pole length bounds (candles) and minimal move.
pub const POLE_MIN: usize = 5;
pub const POLE_MAX: usize = 20;
pub const POLE_MOVE_PCT: f64 = 0.05;
/// Flag/pennant: consolidation length bounds (candles) and max range as a
/// fraction of the pole's move.
pub const FLAG_MIN: usize = 3;
pub const FLAG_MAX: usize = 15;
pub const FLAG_RANGE_FRACTION: f64 = 0.5;
/// Flag: the consolidation's drift per candle stays within this fraction of
/// the pole's slope, so slow reversals (recoveries) are not read as flags.
pub const FLAG_DRIFT_FRACTION: f64 = 0.25;
/// Pennant: the second half's range must be at least this much smaller than
/// the first half's for the consolidation to converge.
pub const PENNANT_CONVERGENCE: f64 = 1.3;
/// Cup and handle: cup window length bounds and shape thresholds.
pub const CUP_MIN: usize = 12;
pub const CUP_MAX: usize = 80;
pub const CUP_DEPTH_PCT: f64 = 0.05;
pub const CUP_RIM_TOLERANCE_PCT: f64 = 0.02;
pub const CUP_HANDLE_DEPTH_PCT: f64 = 0.01;
pub const CUP_HANDLE_MAX: usize = 10;

/// A detected chart pattern: its outline as `(candle index, price)` points in
/// drawing order, an optional secondary line (neckline, triangle boundary)
/// and the candle span it covers.
#[derive(Debug, Clone, PartialEq)]
pub struct FigureMatch {
    pub kind: ChartPattern,
    pub points: Vec<(usize, f64)>,
    pub secondary: Vec<(usize, f64)>,
    pub start: usize,
    pub end: usize,
}

/// Scans the series for chart patterns (reversal figures from swing pivots,
/// continuation figures from the close path), ordered by start index.
pub fn chart_patterns(candles: &[Candle]) -> Vec<FigureMatch> {
    chart_patterns_with_lookback(candles, PIVOT_LOOKBACK)
}

/// [`chart_patterns`] with an explicit pivot lookback (tests use small windows).
pub fn chart_patterns_with_lookback(candles: &[Candle], lookback: usize) -> Vec<FigureMatch> {
    let swings = swings_with_lookback(candles, lookback);
    let mut out = Vec::new();
    out.extend(double_extremes(&swings, candles, SwingKind::High));
    out.extend(double_extremes(&swings, candles, SwingKind::Low));
    out.extend(head_and_shoulders(&swings, candles, false));
    out.extend(head_and_shoulders(&swings, candles, true));
    out.extend(triangles(&swings, candles));
    out.extend(flags_and_pennants(candles));
    out.extend(cups_and_handles(candles));
    out.sort_by_key(|f| f.start);
    out
}

/// Double tops or double bottoms: two consecutive swing extremes within
/// [`DOUBLE_EXTREME_TOLERANCE_PCT`], with the move between them (valley or
/// rebound) at least [`DOUBLE_VALLEY_DEPTH_PCT`] away.
fn double_extremes(swings: &[Swing], candles: &[Candle], kind: SwingKind) -> Vec<FigureMatch> {
    let pattern = if kind == SwingKind::High {
        ChartPattern::DoubleTop
    } else {
        ChartPattern::DoubleBottom
    };
    let extremes: Vec<&Swing> = swings.iter().filter(|s| s.kind == kind).collect();
    let mut out = Vec::new();
    for pair in extremes.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let mean = (a.price + b.price) / 2.0;
        if (a.price - b.price).abs() > DOUBLE_EXTREME_TOLERANCE_PCT * mean {
            continue;
        }
        // The move between the extremes: lowest low (tops) or highest high
        // (bottoms) of the span.
        let (mid_index, mid_price) = candles[a.index..=b.index]
            .iter()
            .enumerate()
            .map(|(k, c)| {
                let price = if kind == SwingKind::High {
                    c.low
                } else {
                    c.high
                };
                (a.index + k, price)
            })
            .reduce(|a, b| if cmp_extreme(a.1, b.1, kind) { a } else { b })
            .unwrap_or((a.index, a.price));
        let far_enough = if kind == SwingKind::High {
            mid_price <= mean * (1.0 - DOUBLE_VALLEY_DEPTH_PCT)
        } else {
            mid_price >= mean * (1.0 + DOUBLE_VALLEY_DEPTH_PCT)
        };
        if !far_enough {
            continue;
        }
        out.push(FigureMatch {
            kind: pattern,
            points: vec![
                (a.index, a.price),
                (mid_index, mid_price),
                (b.index, b.price),
            ],
            secondary: Vec::new(),
            start: a.index,
            end: b.index,
        });
    }
    out
}

/// `true` when `a` is the more extreme of the two prices for `kind`.
fn cmp_extreme(a: f64, b: f64, kind: SwingKind) -> bool {
    if kind == SwingKind::High {
        a <= b
    } else {
        a >= b
    }
}

/// Head and shoulders (or the inverse): three consecutive swing extremes
/// where the middle one clears the shoulders' mean by [`HEAD_DEPTH_PCT`] and
/// the shoulders stay within [`SHOULDER_TOLERANCE_PCT`]. The secondary line
/// is the neckline through the two opposite extremes between them.
fn head_and_shoulders(swings: &[Swing], candles: &[Candle], inverse: bool) -> Vec<FigureMatch> {
    let want = if inverse {
        SwingKind::Low
    } else {
        SwingKind::High
    };
    let pattern = if inverse {
        ChartPattern::InverseHeadAndShoulders
    } else {
        ChartPattern::HeadAndShoulders
    };
    let extremes: Vec<&Swing> = swings.iter().filter(|s| s.kind == want).collect();
    let mut out = Vec::new();
    for triple in extremes.windows(3) {
        let (left, head, right) = (triple[0], triple[1], triple[2]);
        let shoulders_mean = (left.price + right.price) / 2.0;
        let head_clears = if inverse {
            head.price <= shoulders_mean * (1.0 - HEAD_DEPTH_PCT)
        } else {
            head.price >= shoulders_mean * (1.0 + HEAD_DEPTH_PCT)
        };
        if !head_clears
            || (left.price - right.price).abs() > SHOULDER_TOLERANCE_PCT * shoulders_mean
        {
            continue;
        }
        // Neckline anchors: the opposite extremes between the shoulders and
        // the head.
        let opposite = |span: (usize, usize)| {
            candles[span.0..=span.1]
                .iter()
                .enumerate()
                .map(|(k, c)| {
                    let price = if inverse { c.high } else { c.low };
                    (span.0 + k, price)
                })
                .reduce(|a, b| if cmp_extreme(a.1, b.1, want) { a } else { b })
                .unwrap_or((span.0, head.price))
        };
        let v1 = opposite((left.index, head.index));
        let v2 = opposite((head.index, right.index));
        out.push(FigureMatch {
            kind: pattern,
            points: vec![
                (left.index, left.price),
                (head.index, head.price),
                (right.index, right.price),
            ],
            secondary: vec![v1, v2],
            start: left.index,
            end: right.index,
        });
    }
    out
}

/// Triangles: the boundaries traced by the swing highs and the swing lows
/// (each fitted by its first and last point, needing three swings at least).
/// Flat highs with rising lows make an ascending triangle; falling highs with
/// flat lows a descending one; converging both a symmetrical one.
fn triangles(swings: &[Swing], _candles: &[Candle]) -> Vec<FigureMatch> {
    let highs: Vec<&Swing> = swings
        .iter()
        .filter(|s| s.kind == SwingKind::High)
        .collect();
    let lows: Vec<&Swing> = swings.iter().filter(|s| s.kind == SwingKind::Low).collect();
    if highs.len() < 3 || lows.len() < 3 {
        return Vec::new();
    }
    let (h_first, h_last) = (highs[0], highs[highs.len() - 1]);
    let (l_first, l_last) = (lows[0], lows[lows.len() - 1]);
    if h_last.price <= 0.0 || l_last.price <= 0.0 {
        return Vec::new();
    }
    let high_change = (h_last.price - h_first.price) / h_first.price;
    let low_change = (l_last.price - l_first.price) / l_first.price;
    let tol = TRIANGLE_LINE_TOLERANCE_PCT;
    let flat = |change: f64| change.abs() < tol;
    let kind = if high_change <= -tol && low_change >= tol {
        ChartPattern::SymmetricalTriangle
    } else if flat(high_change) && low_change >= tol {
        ChartPattern::AscendingTriangle
    } else if high_change <= -tol && flat(low_change) {
        ChartPattern::DescendingTriangle
    } else {
        return Vec::new();
    };
    vec![FigureMatch {
        kind,
        points: vec![(h_first.index, h_first.price), (h_last.index, h_last.price)],
        secondary: vec![(l_first.index, l_first.price), (l_last.index, l_last.price)],
        start: h_first.index.min(l_first.index),
        end: h_last.index.max(l_last.index),
    }]
}

/// Flags and pennants: a strong move (the pole) followed by a short, narrow
/// consolidation against the pole (flag) or converging (pennant). Scans left
/// to right and resumes after each match so consolidations do not stack.
fn flags_and_pennants(candles: &[Candle]) -> Vec<FigureMatch> {
    let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
    let n = closes.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i + POLE_MIN < n {
        match flag_at(&closes, i) {
            Some(m) => {
                i = m.end;
                out.push(m);
            }
            None => i += 1,
        }
    }
    out
}

/// Finds a flag/pennant whose pole starts at candle `i`, if any. The pole is
/// anchored on the local extreme within [`POLE_MAX`] candles (not just the
/// first candle clearing the move threshold), and the consolidation follows
/// that extreme.
fn flag_at(closes: &[f64], i: usize) -> Option<FigureMatch> {
    let n = closes.len();
    for pole_len in POLE_MIN..=POLE_MAX {
        let candidate = i + pole_len;
        if candidate >= n {
            break;
        }
        let base = closes[i];
        if base <= 0.0 {
            continue;
        }
        let motion = (closes[candidate] - base) / base;
        if motion.abs() < POLE_MOVE_PCT {
            continue;
        }
        // Anchor the pole on its extreme (highest high for a rally, lowest
        // low for a sell-off) within the scan window.
        let scan_end = (i + POLE_MAX).min(n - 1);
        let (pole_end, extreme) = closes[i..=scan_end]
            .iter()
            .enumerate()
            .map(|(k, &c)| (i + k, c))
            .reduce(|a, b| {
                if (b.1 - a.1).signum() == motion.signum() {
                    b
                } else {
                    a
                }
            })?;
        let motion = (extreme - base) / base;
        if motion.abs() < POLE_MOVE_PCT {
            continue;
        }
        let max_range = FLAG_RANGE_FRACTION * motion.abs() * base;
        let pole_slope = (extreme - base) / (pole_end - i) as f64;
        for end in (pole_end + FLAG_MIN)..=(pole_end + FLAG_MAX).min(n - 1) {
            let window = &closes[pole_end..=end];
            let (wmin, wmax) = window_range(window);
            if wmax - wmin > max_range {
                continue;
            }
            // Pennant when the consolidation converges; a flag when it drifts
            // gently against the pole.
            let mid = window.len() / 2;
            let (first_min, first_max) = window_range(&window[..mid]);
            let (second_min, second_max) = window_range(&window[mid..]);
            let bull = motion > 0.0;
            let kind = if (second_max - second_min) * PENNANT_CONVERGENCE < first_max - first_min {
                if bull {
                    ChartPattern::BullishPennant
                } else {
                    ChartPattern::BearishPennant
                }
            } else {
                let points: Vec<(f64, f64)> = window
                    .iter()
                    .enumerate()
                    .map(|(k, &y)| (k as f64, y))
                    .collect();
                let drift = slope_of(&points);
                if drift == 0.0
                    || drift.signum() != -motion.signum()
                    || drift.abs() > FLAG_DRIFT_FRACTION * pole_slope.abs()
                {
                    continue;
                }
                if bull {
                    ChartPattern::BullishFlag
                } else {
                    ChartPattern::BearishFlag
                }
            };
            return Some(FigureMatch {
                kind,
                points: vec![(i, base), (pole_end, extreme), (end, closes[end])],
                secondary: Vec::new(),
                start: i,
                end,
            });
        }
    }
    None
}

/// Cups and handles: a rounded bottom (close falls at least
/// [`CUP_DEPTH_PCT`], bottoms out in the middle of the window and recovers to
/// near the left rim) followed by a shallow pullback (the handle). Scans left
/// to right and resumes after each match.
fn cups_and_handles(candles: &[Candle]) -> Vec<FigureMatch> {
    let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
    let n = closes.len();
    let mut out = Vec::new();
    let mut s = 0;
    while s + CUP_MIN < n {
        match cup_at(&closes, s) {
            Some(m) => {
                s = m.end;
                out.push(m);
            }
            None => s += 1,
        }
    }
    out
}

/// Finds a cup whose left rim sits at candle `s`, if any.
fn cup_at(closes: &[f64], s: usize) -> Option<FigureMatch> {
    let n = closes.len();
    for w in CUP_MIN..=CUP_MAX {
        let e = s + w;
        if e >= n {
            break;
        }
        let start = closes[s];
        if start <= 0.0 {
            continue;
        }
        let end = closes[e];
        if (end - start).abs() > CUP_RIM_TOLERANCE_PCT * start {
            continue;
        }
        // The bottom must sit in the middle half of the window.
        let (mid_lo, mid_hi) = (s + w / 4, s + 3 * w / 4);
        let Some((mi, mval)) = closes[mid_lo..=mid_hi]
            .iter()
            .enumerate()
            .min_by(|a, b| a.1.total_cmp(b.1))
            .map(|(k, v)| (mid_lo + k, *v))
        else {
            continue;
        };
        if (start - mval) / start < CUP_DEPTH_PCT {
            continue;
        }
        // Rounded: fall into the cup, climb out of it.
        let pts = |span: (usize, usize)| {
            closes[span.0..=span.1]
                .iter()
                .enumerate()
                .map(|(k, &y)| (k as f64, y))
                .collect::<Vec<_>>()
        };
        if slope_of(&pts((s, mi))) >= 0.0 || slope_of(&pts((mi, e))) <= 0.0 {
            continue;
        }
        // The handle: a shallow pullback right after the cup.
        let Some(k) = (e + 1..=(e + CUP_HANDLE_MAX).min(n - 1))
            .find(|&k| closes[k] <= end * (1.0 - CUP_HANDLE_DEPTH_PCT))
        else {
            continue;
        };
        return Some(FigureMatch {
            kind: ChartPattern::CupAndHandle,
            points: vec![(s, start), (mi, mval), (e, end), (k, closes[k])],
            secondary: Vec::new(),
            start: s,
            end: k,
        });
    }
    None
}

fn window_range(values: &[f64]) -> (f64, f64) {
    let min = values.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = values.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    (min, max)
}

/// Least-squares slope of `(x, y)` points.
fn slope_of(points: &[(f64, f64)]) -> f64 {
    let n = points.len();
    if n < 2 {
        return 0.0;
    }
    let mean_x = points.iter().map(|p| p.0).sum::<f64>() / n as f64;
    let mean_y = points.iter().map(|p| p.1).sum::<f64>() / n as f64;
    let mut cov = 0.0;
    let mut var = 0.0;
    for (x, y) in points {
        let dx = x - mean_x;
        cov += dx * (y - mean_y);
        var += dx * dx;
    }
    if var == 0.0 { 0.0 } else { cov / var }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candle(time: i64, open: f64, high: f64, low: f64, close: f64) -> Candle {
        Candle {
            time,
            open,
            high,
            low,
            close,
        }
    }

    /// Builds a series from `(open, high, low, close)` rows; time is the row index.
    macro_rules! series {
        [$(($open:expr, $high:expr, $low:expr, $close:expr)),* $(,)?] => {{
            vec![
                $(candle(0, $open, $high, $low, $close)),*
            ]
        }};
    }

    // --- Chart patterns (figures) --------------------------------------------

    /// A series from close values; wicks mirror the close (doji candles).
    fn path(closes: &[f64]) -> Vec<Candle> {
        closes
            .iter()
            .enumerate()
            .map(|(i, &c)| candle(i as i64, c, c, c, c))
            .collect()
    }

    fn one(figures: &[FigureMatch], kind: ChartPattern) -> FigureMatch {
        let found: Vec<&FigureMatch> = figures.iter().filter(|f| f.kind == kind).collect();
        assert_eq!(found.len(), 1, "expected one {kind:?}: {figures:?}");
        found[0].clone()
    }

    #[test]
    fn detects_a_double_top_and_a_double_bottom() {
        // M shape: peaks 20 / 20.1, valley 16 (20 % below).
        let figures = chart_patterns_with_lookback(&path(&[15.0, 20.0, 16.0, 20.1, 15.0]), 1);
        let top = one(&figures, ChartPattern::DoubleTop);
        assert_eq!(
            top.points,
            vec![(1, 20.0), (2, 16.0), (3, 20.1)],
            "the outline traces the M"
        );
        assert!(ChartPattern::DoubleTop.is_bearish());

        // W shape: lows 10 / 10.05, rebound 14.
        let figures = chart_patterns_with_lookback(&path(&[15.0, 10.0, 14.0, 10.05, 15.0]), 1);
        let bottom = one(&figures, ChartPattern::DoubleBottom);
        assert_eq!(bottom.points[0], (1, 10.0));
        assert!(ChartPattern::DoubleBottom.is_bullish());
    }

    #[test]
    fn rejects_a_double_top_without_a_deep_enough_valley() {
        // Peaks 20 / 20.1 but the valley only 1 % below: not a double top.
        let figures = chart_patterns_with_lookback(&path(&[19.0, 20.0, 19.8, 20.1, 19.5]), 1);
        assert!(figures.iter().all(|f| f.kind != ChartPattern::DoubleTop));
    }

    #[test]
    fn detects_head_and_shoulders_and_its_inverse() {
        // Shoulders 19 / 19.2, head 21, neckline through 17 / 17.5.
        let figures =
            chart_patterns_with_lookback(&path(&[15.0, 19.0, 17.0, 21.0, 17.5, 19.2, 16.0]), 1);
        let hs = one(&figures, ChartPattern::HeadAndShoulders);
        assert_eq!(
            hs.points,
            vec![(1, 19.0), (3, 21.0), (5, 19.2)],
            "left shoulder, head, right shoulder"
        );
        assert_eq!(hs.secondary, vec![(2, 17.0), (4, 17.5)], "neckline");
        assert!(ChartPattern::HeadAndShoulders.is_bearish());

        // Inverse: lows 17 / 17.05, head at 15.
        let figures =
            chart_patterns_with_lookback(&path(&[18.0, 17.0, 19.0, 15.0, 19.2, 17.05, 17.5]), 1);
        one(&figures, ChartPattern::InverseHeadAndShoulders);
        assert!(ChartPattern::InverseHeadAndShoulders.is_bullish());
    }

    #[test]
    fn detects_the_three_triangles() {
        // Converging highs and lows: symmetrical.
        let figures = chart_patterns_with_lookback(
            &path(&[15.0, 20.0, 10.5, 19.0, 11.3, 18.0, 12.1, 13.0]),
            1,
        );
        let t = one(&figures, ChartPattern::SymmetricalTriangle);
        assert_eq!(t.points, vec![(1, 20.0), (5, 18.0)], "upper boundary");
        assert_eq!(t.secondary, vec![(2, 10.5), (6, 12.1)], "lower boundary");
        assert!(!ChartPattern::SymmetricalTriangle.is_bullish());
        assert!(!ChartPattern::SymmetricalTriangle.is_bearish());

        // Flat highs, rising lows: ascending (a double top also matches here:
        // the two close peaks are within tolerance).
        let figures = chart_patterns_with_lookback(
            &path(&[19.0, 20.0, 18.0, 20.1, 18.6, 20.05, 19.2, 19.5]),
            1,
        );
        one(&figures, ChartPattern::AscendingTriangle);
        assert!(ChartPattern::AscendingTriangle.is_bullish());

        // Falling highs, flat lows: descending.
        let figures = chart_patterns_with_lookback(
            &path(&[16.0, 20.0, 12.0, 19.0, 12.05, 18.2, 12.1, 13.0]),
            1,
        );
        one(&figures, ChartPattern::DescendingTriangle);
        assert!(ChartPattern::DescendingTriangle.is_bearish());
    }

    #[test]
    fn detects_flags_and_pennants() {
        // +10 % pole, then a narrow drift against it: bullish flag.
        let figures = chart_patterns(&path(&[
            100.0, 101.0, 102.0, 103.0, 104.0, 110.0, 109.5, 109.8, 109.2, 109.5,
        ]));
        one(&figures, ChartPattern::BullishFlag);
        assert!(ChartPattern::BullishFlag.is_bullish());

        // The mirror image: bearish flag.
        let figures = chart_patterns(&path(&[
            100.0, 99.0, 98.0, 97.0, 96.0, 90.0, 90.5, 90.2, 90.8, 90.5,
        ]));
        one(&figures, ChartPattern::BearishFlag);
        assert!(ChartPattern::BearishFlag.is_bearish());

        // A converging consolidation after the pole: pennant, not flag.
        let figures = chart_patterns(&path(&[
            100.0, 101.0, 102.0, 103.0, 104.0, 110.0, 109.0, 109.8, 109.1, 109.5,
        ]));
        one(&figures, ChartPattern::BullishPennant);
        assert!(ChartPattern::BullishPennant.is_bullish());
    }

    #[test]
    fn a_smooth_trend_is_not_a_consolidation() {
        // A steady 1 %/candle climb keeps moving: no flag, no pennant.
        let trend: Vec<f64> = (0..20).map(|i| 100.0 * (1.0 + 0.01 * i as f64)).collect();
        let figures = chart_patterns(&path(&trend));
        assert!(
            figures.iter().all(|f| !matches!(
                f.kind,
                ChartPattern::BullishFlag | ChartPattern::BullishPennant
            )),
            "{figures:?}"
        );
    }

    #[test]
    fn detects_a_cup_and_handle() {
        // 12-candle slide to 94, 12-candle recovery to 99.6, shallow handle.
        let mut closes: Vec<f64> = (0..=12).map(|i| 100.0 - 0.5 * i as f64).collect();
        closes.extend((1..=12).map(|i| 94.0 + 0.466_7 * i as f64));
        closes.push(98.4); // the handle
        let figures = chart_patterns(&path(&closes));
        let cup = one(&figures, ChartPattern::CupAndHandle);
        assert_eq!(cup.start, 0);
        assert_eq!(cup.end, 25, "the handle ends the pattern");
        assert_eq!(cup.points[1], (12, 94.0), "the cup's bottom");
        assert!(ChartPattern::CupAndHandle.is_bullish());
    }

    #[test]
    fn chart_patterns_are_sorted_by_start() {
        let figures =
            chart_patterns_with_lookback(&path(&[15.0, 20.0, 16.0, 20.1, 15.0, 16.5, 17.0]), 1);
        assert!(
            figures.windows(2).all(|w| w[0].start <= w[1].start),
            "{figures:?}"
        );
    }

    #[test]
    fn swings_need_a_full_window_on_both_sides() {
        // lookback 1 for brevity: pivot needs one candle each side.
        let candles = series![
            (10.0, 10.0, 8.0, 9.0),
            (9.0, 12.0, 9.0, 11.0), // swing high at 12
            (11.0, 11.0, 7.0, 8.0), // swing low at 7
            (8.0, 9.0, 7.5, 8.0),   // neither: 7 is lower, 11 is higher
            (6.5, 7.0, 6.0, 7.0),
        ];
        let found = swings_with_lookback(&candles, 1);
        assert_eq!(
            found,
            vec![
                Swing {
                    index: 1,
                    price: 12.0,
                    kind: SwingKind::High
                },
                Swing {
                    index: 2,
                    price: 7.0,
                    kind: SwingKind::Low
                },
            ]
        );
        assert!(
            swings_with_lookback(&candles, PIVOT_LOOKBACK).is_empty(),
            "the default lookback of 5 needs 11 candles"
        );
    }

    #[test]
    fn swings_handle_short_and_flat_series() {
        assert!(swings_with_lookback(&[], 5).is_empty());
        assert!(swings_with_lookback(&[candle(0, 1.0, 1.0, 1.0, 1.0)], 5).is_empty());
        let flat: Vec<Candle> = (0..20).map(|i| candle(i, 5.0, 5.0, 5.0, 5.0)).collect();
        assert!(
            swings_with_lookback(&flat, 5).is_empty(),
            "a flat series has no strict local extremes"
        );
    }

    #[test]
    fn levels_cluster_nearby_pivots_and_classify_against_the_close() {
        // Two peaks around 20 and two troughs around 10 (lookback-1 pivots);
        // the close sits between the two clusters.
        let rows: [(f64, f64, f64); 9] = [
            (20.0, 12.0, 15.0), // edge: cannot be a pivot
            (18.0, 11.0, 15.0), // swing low at 11.0 (single touch: dropped)
            (20.1, 11.5, 15.0), // swing high at 20.1
            (16.0, 10.0, 15.0), // swing low at 10.0
            (17.0, 10.5, 15.0),
            (18.5, 11.0, 15.0),
            (20.0, 11.5, 15.0), // swing high at 20.0
            (19.0, 9.95, 15.0), // swing low at 9.95
            (16.0, 12.0, 14.5), // edge; the close classifies the levels
        ];
        let candles: Vec<Candle> = rows
            .iter()
            .enumerate()
            .map(|(i, &(high, low, close))| candle(i as i64, close, high, low, close))
            .collect();
        let found = levels_with_lookback(&candles, 1);
        assert_eq!(found.len(), 2, "{found:?}");
        // Nearest the close first.
        assert_eq!(found[0].kind, LevelKind::Support);
        assert!((found[0].price - 9.975).abs() < 1e-6, "{:?}", found[0]);
        assert_eq!(found[0].touches, 2);
        assert_eq!(found[1].kind, LevelKind::Resistance);
        assert!((found[1].price - 20.05).abs() < 1e-6, "{:?}", found[1]);
        assert_eq!(found[1].touches, 2);
    }

    #[test]
    fn levels_ignore_single_touches_and_empty_series() {
        assert!(levels_with_lookback(&[], 1).is_empty());
        // Every pivot here is touched once: no level survives the threshold.
        let rows: [(f64, f64, f64); 5] = [
            (20.0, 12.0, 15.0),
            (18.0, 11.0, 15.0),
            (20.1, 11.5, 15.0),
            (16.0, 10.0, 15.0),
            (17.0, 10.5, 15.0),
        ];
        let candles: Vec<Candle> = rows
            .iter()
            .enumerate()
            .map(|(i, &(high, low, close))| candle(i as i64, close, high, low, close))
            .collect();
        assert!(
            levels_with_lookback(&candles, 1).is_empty(),
            "one touch is noise"
        );
    }

    #[test]
    fn channel_fits_a_linear_series_exactly() {
        let closes: Vec<f64> = (0..10).map(|i| 100.0 + 2.0 * i as f64).collect();
        let ch = channel(&closes).expect("a rising fit");
        assert!((ch.slope - 2.0).abs() < 1e-9);
        // Every close sits on the line: no deviation.
        assert_eq!(ch.upper_dev, 0.0);
        assert_eq!(ch.lower_dev, 0.0);
        assert!((ch.mid(9.0) - 118.0).abs() < 1e-9);
    }

    #[test]
    fn channel_rails_reach_the_extreme_closes() {
        // A palindromic wiggle around a flat trend: zero slope, rails hugging
        // the outliers.
        let closes = vec![90.0, 110.0, 90.0, 110.0, 90.0];
        let ch = channel(&closes).expect("a fit");
        assert!(ch.slope.abs() < 1e-9);
        assert!(
            (ch.upper(2.0) - 110.0).abs() < 1e-9,
            "upper rail at the peaks"
        );
        assert!(
            (ch.lower(2.0) - 90.0).abs() < 1e-9,
            "lower rail at the dips"
        );
        assert!((ch.upper_dev - 12.0).abs() < 1e-9);
        assert!((ch.lower_dev - 8.0).abs() < 1e-9);
    }

    #[test]
    fn channel_needs_two_points() {
        assert!(channel(&[]).is_none());
        assert!(channel(&[100.0]).is_none());
        // Two equal closes: a flat line with no deviation is still a channel.
        let ch = channel(&[100.0, 100.0]).expect("flat fit");
        assert_eq!(ch.slope, 0.0);
        assert_eq!(ch.upper_dev, 0.0);
        assert_eq!(ch.lower_dev, 0.0);
    }

    #[test]
    fn detects_hammer_and_shooting_star() {
        // Hammer: body at the top of the range, long lower wick, no upper wick.
        let hammer = candle(0, 100.0, 100.2, 95.0, 100.2);
        // Shooting star: body at the bottom, long upper wick, no lower wick.
        let star = candle(1, 100.0, 105.5, 99.95, 99.95);
        // A solid bull body: neither.
        let solid = candle(2, 100.0, 103.0, 99.9, 102.8);
        let found = patterns(&[hammer, star, solid]);
        assert_eq!(
            found,
            vec![
                Pattern {
                    index: 0,
                    kind: PatternKind::Hammer
                },
                Pattern {
                    index: 1,
                    kind: PatternKind::ShootingStar
                },
            ]
        );
        assert!(PatternKind::Hammer.is_bullish());
        assert!(!PatternKind::ShootingStar.is_bullish());
    }

    #[test]
    fn doji_and_mirror_filled_candles_never_match_single_patterns() {
        let doji = candle(0, 100.0, 102.0, 98.0, 100.0);
        // OHLC fields mirrored from the close (parser fallback) are a doji.
        let mirrored = candle(1, 101.0, 101.0, 101.0, 101.0);
        assert!(patterns(&[doji, mirrored]).is_empty());
    }

    #[test]
    fn detects_engulfing_patterns() {
        // Bullish engulfing: bearish body swallowed by a bigger bullish one.
        let bull = vec![
            candle(0, 102.0, 102.5, 99.0, 100.0),
            candle(1, 99.5, 103.0, 99.0, 102.5),
        ];
        assert_eq!(
            patterns(&bull),
            vec![Pattern {
                index: 1,
                kind: PatternKind::BullishEngulfing
            }]
        );
        // Bearish engulfing: the mirror image (opens above, closes below).
        let bear = vec![
            candle(0, 100.0, 102.5, 99.5, 102.0),
            candle(1, 102.2, 103.0, 99.0, 99.5),
        ];
        assert_eq!(
            patterns(&bear),
            vec![Pattern {
                index: 1,
                kind: PatternKind::BearishEngulfing
            }]
        );
        // The body must strictly grow: an equal body is not an engulfing.
        let equal = vec![
            candle(0, 102.0, 102.5, 99.0, 100.0),
            candle(1, 100.0, 102.5, 99.0, 102.0),
        ];
        assert!(patterns(&equal).is_empty());
        // Same-coloured candles never engulf.
        let same = vec![
            candle(0, 100.0, 102.5, 99.5, 102.0),
            candle(1, 101.0, 103.5, 100.0, 103.0),
        ];
        assert!(patterns(&same).is_empty());
    }

    #[test]
    fn patterns_scan_the_whole_series_in_order() {
        let candles = vec![
            candle(0, 100.0, 100.2, 95.0, 100.2), // hammer
            candle(1, 100.0, 100.2, 99.8, 100.0), // doji: skipped
            candle(2, 102.0, 102.5, 99.0, 100.0), // bearish body
            candle(3, 99.5, 103.0, 99.0, 102.5),  // bullish engulfing
        ];
        let found = patterns(&candles);
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(found[0].index, 0);
        assert_eq!(found[1].index, 3);
        assert_eq!(found[1].kind, PatternKind::BullishEngulfing);
    }
}
