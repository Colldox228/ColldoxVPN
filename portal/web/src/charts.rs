//! Server-side SVG charts for the admin area (design §10): line and area
//! charts over time with axes, hairline gridlines, tick labels, an end
//! label, `<title>`/`<desc>` for screen readers and a data table, all
//! without JavaScript. Hovering a time slot shows a native tooltip (an
//! invisible hit area with its own `<title>`); the slot is highlighted by
//! CSS.
//!
//! Colours come from CSS classes (`chart-s1`, `chart-s2`, …; see
//! `static/css/admin.css`), so the markup has no inline styles (CSP). The
//! two series colours were checked for the dark surface with the palette
//! validator (lightness band, colour-vision separation, contrast).
//!
//! Values are integers (counts, money in minor units, bytes, percent);
//! floating point is used only for geometry.

use nyqorix_portal_core::util::{format_date, format_datetime, DAY};
use nyqorix_portal_core::Money;

use crate::views;

/// SVG coordinate system (scaled to the container width by CSS).
const W: f64 = 520.0;
const H: f64 = 216.0;
const ML: f64 = 62.0;
const MR: f64 = 16.0;
const MT: f64 = 14.0;
const MB: f64 = 26.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Line,
    Area,
}

/// What the values are (axis and tooltip formatting).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Unit {
    Count,
    /// Minor units (kopecks).
    Money,
    Bytes,
    /// 0–100.
    Percent,
}

/// One line: `(timestamp, value)`; `None` is a gap (no data).
#[derive(Debug, Clone)]
pub(crate) struct Series {
    pub name: String,
    pub points: Vec<(i64, Option<i64>)>,
}

/// A time chart.
#[derive(Debug, Clone)]
pub(crate) struct Chart {
    /// Unique on the page (ids of `<title>`/`<desc>`).
    pub id: String,
    pub title: String,
    pub kind: Kind,
    pub unit: Unit,
    /// Time domain `[start, end]`, Unix seconds.
    pub start: i64,
    pub end: i64,
    /// Display time zone (minutes east of UTC).
    pub tz: i32,
    /// Points are whole days (tooltips show dates only).
    pub daily: bool,
    pub series: Vec<Series>,
}

/// How samples are combined into a bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Agg {
    Avg,
    Max,
    Sum,
}

/// Groups `(ts, value)` samples into `step`-second buckets over
/// `[start, end)`; each bucket is reported at its middle. Empty buckets are
/// `None` (a gap in the line).
pub(crate) fn buckets(
    samples: &[(i64, i64)],
    start: i64,
    end: i64,
    step: i64,
    agg: Agg,
) -> Vec<(i64, Option<i64>)> {
    if step <= 0 || end <= start {
        return Vec::new();
    }
    let n = ((end - start + step - 1) / step) as usize;
    let mut acc: Vec<(i64, i64, i64)> = vec![(0, 0, i64::MIN); n]; // (sum, count, max)
    for &(ts, v) in samples {
        if ts < start || ts >= end {
            continue;
        }
        let i = ((ts - start) / step) as usize;
        if let Some(a) = acc.get_mut(i) {
            a.0 = a.0.saturating_add(v);
            a.1 += 1;
            a.2 = a.2.max(v);
        }
    }
    acc.into_iter()
        .enumerate()
        .map(|(i, (sum, count, max))| {
            let ts = start + i as i64 * step + step / 2;
            let v = (count > 0).then(|| match agg {
                Agg::Sum => sum,
                Agg::Max => max,
                Agg::Avg => {
                    // Rounded to the nearest integer (values are ≥ 0).
                    (sum + count / 2) / count
                }
            });
            (ts, v)
        })
        .collect()
}

/// Growth between consecutive samples of a counter that may reset (traffic
/// of the sessions that are active): negative steps count as zero, so a new
/// session contributes its traffic and an ended one removes nothing.
pub(crate) fn positive_deltas(samples: &[(i64, i64)]) -> Vec<(i64, i64)> {
    samples
        .windows(2)
        .map(|w| (w[1].0, (w[1].1 - w[0].1).max(0)))
        .collect()
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// Coordinates with one decimal (compact, never `NaN`).
fn n(v: f64) -> String {
    if v.is_finite() {
        let r = (v * 10.0).round() / 10.0;
        if r.fract() == 0.0 {
            format!("{}", r as i64)
        } else {
            format!("{r:.1}")
        }
    } else {
        "0".into()
    }
}

/// `1,5` (one decimal with a comma, none when whole).
fn decimal(v: f64) -> String {
    let r = (v * 10.0).round() / 10.0;
    if r.fract().abs() < 1e-9 {
        format!("{}", r as i64)
    } else {
        format!("{r:.1}").replace('.', ",")
    }
}

/// Digits grouped with thin no-break spaces: `12 480`.
fn grouped(v: i64) -> String {
    let neg = v < 0;
    let digits = v.unsigned_abs().to_string();
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push('\u{202f}');
        }
        out.push(c);
    }
    out
}

impl Unit {
    /// Divisor from stored values to axis units, and the unit suffix.
    fn axis_unit(self, max: i64) -> (f64, &'static str) {
        match self {
            Unit::Count => (1.0, ""),
            Unit::Money => (100.0, "\u{a0}₽"),
            Unit::Percent => (1.0, "\u{a0}%"),
            Unit::Bytes => {
                const K: i64 = 1024;
                if max >= K * K * K {
                    ((K * K * K) as f64, "\u{a0}ГБ")
                } else if max >= K * K {
                    ((K * K) as f64, "\u{a0}МБ")
                } else if max >= K {
                    (K as f64, "\u{a0}КБ")
                } else {
                    (1.0, "\u{a0}Б")
                }
            }
        }
    }

    /// Whole-number axis (no fractional ticks).
    fn integral(self) -> bool {
        !matches!(self, Unit::Bytes)
    }

    /// Full value for tooltips and the data table.
    pub(crate) fn format(self, v: i64) -> String {
        match self {
            Unit::Count => grouped(v),
            Unit::Money => Money::from_minor(v).to_string(),
            Unit::Bytes => views::file_size(v),
            Unit::Percent => format!("{v}\u{a0}%"),
        }
    }
}

/// A "nice" tick step (1, 2, 2.5, 5 × 10^k) for about four intervals up
/// to `max` (axis units); returns `(step, top)`.
fn nice_scale(max: f64, integral: bool) -> (f64, f64) {
    let max = if max.is_finite() && max > 0.0 {
        max
    } else {
        1.0
    };
    let rough = max / 4.0;
    let mag = 10f64.powf(rough.log10().floor());
    let norm = rough / mag;
    let mult = if norm <= 1.0 {
        1.0
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 2.5 && !(integral && mag < 10.0) {
        2.5
    } else if norm <= 5.0 {
        5.0
    } else {
        10.0
    };
    let mut step = mult * mag;
    if integral && step < 1.0 {
        step = 1.0;
    }
    let top = (max / step).ceil().max(1.0) * step;
    (step, top)
}

/// Compact tick label: `0`, `750`, `1 тыс.`, `1,5 тыс.`, `1,5 млн`.
fn compact(v: f64) -> String {
    let a = v.abs();
    if a >= 1_000_000.0 {
        format!("{}\u{a0}млн", decimal(v / 1_000_000.0))
    } else if a >= 1000.0 {
        format!("{}\u{a0}тыс.", decimal(v / 1000.0))
    } else {
        decimal(v)
            .parse::<i64>()
            .map(grouped)
            .unwrap_or_else(|_| decimal(v))
    }
}

const X_STEPS: [i64; 14] = [
    600,
    1800,
    3600,
    2 * 3600,
    3 * 3600,
    4 * 3600,
    6 * 3600,
    12 * 3600,
    DAY,
    2 * DAY,
    5 * DAY,
    7 * DAY,
    14 * DAY,
    30 * DAY,
];

impl Chart {
    fn pw() -> f64 {
        W - ML - MR
    }

    fn ph() -> f64 {
        H - MT - MB
    }

    fn x(&self, ts: i64) -> f64 {
        let span = (self.end - self.start).max(1) as f64;
        ML + (ts - self.start) as f64 / span * Self::pw()
    }

    fn values(&self) -> impl Iterator<Item = i64> + '_ {
        self.series
            .iter()
            .flat_map(|s| s.points.iter().filter_map(|p| p.1))
    }

    /// No value in any series.
    pub(crate) fn is_empty(&self) -> bool {
        self.values().next().is_none()
    }

    fn time_label(&self, ts: i64) -> String {
        if self.daily {
            format_date(ts, self.tz)
        } else {
            format_datetime(ts, self.tz)
        }
    }

    /// Time ticks aligned to local time: `(ts, label)`.
    fn x_ticks(&self) -> Vec<(i64, String)> {
        let span = (self.end - self.start).max(1);
        let step = X_STEPS
            .iter()
            .copied()
            .find(|s| span / s <= 6)
            .unwrap_or(30 * DAY);
        let off = self.tz as i64 * 60;
        let mut t = (self.start + off + step - 1).div_euclid(step) * step - off;
        let mut out = Vec::new();
        while t <= self.end && out.len() < 16 {
            let local = t + off;
            let label = if step < DAY {
                let s = local.rem_euclid(DAY);
                format!("{:02}:{:02}", s / 3600, s % 3600 / 60)
            } else {
                let d = format_date(t, self.tz);
                d.get(..5).unwrap_or(&d).to_string()
            };
            out.push((t, label));
            t += step;
        }
        out
    }

    /// One-sentence summary for `<desc>`.
    fn summary(&self) -> String {
        if self.is_empty() {
            return "Нет данных за этот период.".into();
        }
        let parts: Vec<String> = self
            .series
            .iter()
            .filter_map(|s| {
                let max = s
                    .points
                    .iter()
                    .filter_map(|&(ts, v)| v.map(|v| (v, ts)))
                    .max_by_key(|&(v, ts)| (v, -ts))?;
                let last = s.points.iter().rev().find_map(|p| p.1)?;
                let prefix = if self.series.len() > 1 {
                    format!("{}: ", s.name)
                } else {
                    String::new()
                };
                Some(format!(
                    "{prefix}максимум {} ({}), последнее значение {}",
                    self.unit.format(max.0),
                    self.time_label(max.1),
                    self.unit.format(last)
                ))
            })
            .collect();
        format!("{}.", parts.join("; "))
    }

    /// The `<svg>` element.
    pub(crate) fn svg(&self) -> String {
        let id = esc(&self.id);
        let mut o = String::with_capacity(8192);
        o.push_str(&format!(
            "<svg class=\"chart-svg\" viewBox=\"0 0 {} {}\" role=\"img\" aria-labelledby=\"{id}-t {id}-d\" xmlns=\"http://www.w3.org/2000/svg\">",
            n(W),
            n(H)
        ));
        o.push_str(&format!(
            "<title id=\"{id}-t\">{}</title><desc id=\"{id}-d\">{}</desc>",
            esc(&self.title),
            esc(&self.summary())
        ));
        let base = MT + Self::ph();
        let max = self.values().max().unwrap_or(0).max(0);
        let (div, suffix) = self.unit.axis_unit(max);
        let (step, top) = if self.unit == Unit::Percent {
            (25.0, 100.0)
        } else {
            nice_scale(max as f64 / div, self.unit.integral())
        };
        let y = |v: i64| base - (v as f64 / div / top).clamp(0.0, 1.05) * Self::ph();

        // Grid and value axis.
        o.push_str("<g class=\"chart-grid\" aria-hidden=\"true\">");
        let ticks = (top / step).round().max(1.0) as i64;
        for i in 0..=ticks {
            let v = step * i as f64;
            let yy = base - v / top * Self::ph();
            o.push_str(&format!(
                "<line x1=\"{}\" x2=\"{}\" y1=\"{}\" y2=\"{}\"{}/>",
                n(ML),
                n(W - MR),
                n(yy),
                n(yy),
                if i == 0 { " class=\"chart-base\"" } else { "" }
            ));
        }
        o.push_str("</g><g class=\"chart-axis\" aria-hidden=\"true\">");
        for i in 0..=ticks {
            let v = step * i as f64;
            let yy = base - v / top * Self::ph();
            let label = if v == 0.0 {
                "0".to_string()
            } else {
                format!("{}{suffix}", compact(v))
            };
            o.push_str(&format!(
                "<text x=\"{}\" y=\"{}\" text-anchor=\"end\">{}</text>",
                n(ML - 8.0),
                n(yy + 4.0),
                esc(&label)
            ));
        }
        for (ts, label) in self.x_ticks() {
            let xx = self.x(ts);
            // Labels too close to the plot edges would be cut or collide.
            if !(ML + 14.0..=W - MR - 14.0).contains(&xx) {
                continue;
            }
            let anchor = "middle";
            o.push_str(&format!(
                "<line class=\"chart-tick\" x1=\"{x}\" x2=\"{x}\" y1=\"{}\" y2=\"{}\"/><text x=\"{x}\" y=\"{}\" text-anchor=\"{anchor}\">{}</text>",
                n(base),
                n(base + 4.0),
                n(H - 8.0),
                esc(&label),
                x = n(xx),
            ));
        }
        o.push_str("</g>");

        if self.is_empty() {
            o.push_str(&format!(
                "<text class=\"chart-empty\" x=\"{}\" y=\"{}\" text-anchor=\"middle\">Нет данных за этот период</text></svg>",
                n(ML + Self::pw() / 2.0),
                n(MT + Self::ph() / 2.0)
            ));
            return o;
        }

        // Series: area wash first, then lines, then end markers.
        for (si, s) in self.series.iter().enumerate() {
            let cls = format!("s{}", si % 4 + 1);
            let runs = runs(&s.points);
            o.push_str(&format!("<g class=\"chart-series chart-{cls}\">"));
            for run in &runs {
                if self.kind == Kind::Area && run.len() > 1 {
                    let mut d = String::new();
                    for (i, &(ts, v)) in run.iter().enumerate() {
                        d.push_str(&format!(
                            "{}{} {} ",
                            if i == 0 { "M" } else { "L" },
                            n(self.x(ts)),
                            n(y(v))
                        ));
                    }
                    let (l0, _) = run[run.len() - 1];
                    let (f0, _) = run[0];
                    d.push_str(&format!(
                        "L{} {} L{} {} Z",
                        n(self.x(l0)),
                        n(base),
                        n(self.x(f0)),
                        n(base)
                    ));
                    o.push_str(&format!("<path class=\"chart-area\" d=\"{d}\"/>"));
                }
            }
            for run in &runs {
                if run.len() == 1 {
                    let (ts, v) = run[0];
                    o.push_str(&format!(
                        "<circle class=\"chart-dot\" cx=\"{}\" cy=\"{}\" r=\"3\"/>",
                        n(self.x(ts)),
                        n(y(v))
                    ));
                    continue;
                }
                let mut d = String::new();
                for (i, &(ts, v)) in run.iter().enumerate() {
                    d.push_str(&format!(
                        "{}{} {}",
                        if i == 0 { "M" } else { " L" },
                        n(self.x(ts)),
                        n(y(v))
                    ));
                }
                o.push_str(&format!("<path class=\"chart-line\" d=\"{d}\"/>"));
            }
            if let Some(&(ts, v)) = runs.last().and_then(|r| r.last()) {
                let (cx, cy) = (self.x(ts), y(v));
                o.push_str(&format!(
                    "<circle class=\"chart-end\" cx=\"{}\" cy=\"{}\" r=\"4\"/>",
                    n(cx),
                    n(cy)
                ));
                // Value at the end of the line (single series: the legend is
                // the title; several series: the legend carries identity).
                if self.series.len() == 1 {
                    let ly = if cy - 12.0 < MT + 4.0 {
                        cy + 18.0
                    } else {
                        cy - 10.0
                    };
                    o.push_str(&format!(
                        "<text class=\"chart-label\" x=\"{}\" y=\"{}\" text-anchor=\"end\">{}</text>",
                        n(cx - 2.0),
                        n(ly),
                        esc(&self.unit.format(v))
                    ));
                }
            }
            o.push_str("</g>");
        }

        // Hover slots with native tooltips.
        let stamps: Vec<i64> = self
            .series
            .first()
            .map(|s| s.points.iter().map(|p| p.0).collect())
            .unwrap_or_default();
        o.push_str("<g class=\"chart-hits\">");
        for (i, &ts) in stamps.iter().enumerate() {
            let x = self.x(ts);
            let left = if i == 0 {
                ML
            } else {
                (self.x(stamps[i - 1]) + x) / 2.0
            };
            let right = if i + 1 == stamps.len() {
                W - MR
            } else {
                (x + self.x(stamps[i + 1])) / 2.0
            };
            if right <= left {
                continue;
            }
            let values: Vec<String> = self
                .series
                .iter()
                .map(|s| {
                    let v = s
                        .points
                        .get(i)
                        .and_then(|p| p.1)
                        .map(|v| self.unit.format(v))
                        .unwrap_or_else(|| "нет данных".into());
                    if self.series.len() > 1 {
                        format!("{}: {v}", s.name)
                    } else {
                        v
                    }
                })
                .collect();
            o.push_str(&format!(
                "<rect class=\"chart-hit\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"><title>{} — {}</title></rect>",
                n(left),
                n(MT),
                n(right - left),
                n(Self::ph()),
                esc(&self.time_label(ts)),
                esc(&values.join(", "))
            ));
        }
        o.push_str("</g></svg>");
        o
    }

    /// Rows of the data table: time, then one value per series.
    pub(crate) fn table(&self) -> Vec<Vec<String>> {
        let Some(first) = self.series.first() else {
            return Vec::new();
        };
        first
            .points
            .iter()
            .enumerate()
            .filter(|(i, _)| {
                self.series
                    .iter()
                    .any(|s| s.points.get(*i).and_then(|p| p.1).is_some())
            })
            .map(|(i, &(ts, _))| {
                let mut row = vec![self.time_label(ts)];
                for s in &self.series {
                    row.push(
                        s.points
                            .get(i)
                            .and_then(|p| p.1)
                            .map(|v| self.unit.format(v))
                            .unwrap_or_else(|| "—".into()),
                    );
                }
                row
            })
            .collect()
    }

    /// The whole figure: legend (two or more series), the SVG and a
    /// collapsed data table.
    pub(crate) fn html(&self) -> String {
        let mut o = String::from("<figure class=\"chart\">");
        if self.series.len() > 1 {
            o.push_str("<figcaption class=\"chart-legend\">");
            for (i, s) in self.series.iter().enumerate() {
                o.push_str(&format!(
                    "<span class=\"chart-key\"><span class=\"chart-swatch chart-s{}\" aria-hidden=\"true\"></span>{}</span>",
                    i % 4 + 1,
                    esc(&s.name)
                ));
            }
            o.push_str("</figcaption>");
        }
        o.push_str(&self.svg());
        let rows = self.table();
        if !rows.is_empty() {
            o.push_str("<details class=\"chart-data\"><summary>Таблица значений</summary><div class=\"chart-data-wrap\"><table class=\"table table-compact\"><thead><tr><th>Время</th>");
            for s in &self.series {
                o.push_str(&format!("<th class=\"num\">{}</th>", esc(&s.name)));
            }
            o.push_str("</tr></thead><tbody>");
            for r in rows {
                o.push_str("<tr>");
                for (i, c) in r.iter().enumerate() {
                    if i == 0 {
                        o.push_str(&format!("<td>{}</td>", esc(c)));
                    } else {
                        o.push_str(&format!("<td class=\"num\">{}</td>", esc(c)));
                    }
                }
                o.push_str("</tr>");
            }
            o.push_str("</tbody></table></div></details>");
        }
        o.push_str("</figure>");
        o
    }
}

/// Contiguous runs of present values.
fn runs(points: &[(i64, Option<i64>)]) -> Vec<Vec<(i64, i64)>> {
    let mut out: Vec<Vec<(i64, i64)>> = Vec::new();
    let mut cur: Vec<(i64, i64)> = Vec::new();
    for &(ts, v) in points {
        match v {
            Some(v) => cur.push((ts, v.max(0))),
            None => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Minimal well-formedness check: every tag is closed in order, no
    /// stray `<`/`>`/`&`, attribute values quoted, no `NaN`.
    pub(crate) fn assert_well_formed(xml: &str) {
        assert!(!xml.contains("NaN") && !xml.contains("inf"), "{xml}");
        let mut stack: Vec<String> = Vec::new();
        let mut rest = xml;
        while let Some(lt) = rest.find('<') {
            let text = &rest[..lt];
            assert!(!text.contains('>'), "stray > in text: {text}");
            for (i, _) in text.match_indices('&') {
                let ent = &text[i..];
                assert!(
                    ["&amp;", "&lt;", "&gt;", "&quot;", "&#39;", "&#"]
                        .iter()
                        .any(|e| ent.starts_with(e)),
                    "bad entity: {ent}"
                );
            }
            let gt = rest[lt..].find('>').expect("unclosed tag") + lt;
            let tag = &rest[lt + 1..gt];
            assert!(!tag.contains('<'), "nested <: {tag}");
            assert_eq!(tag.matches('"').count() % 2, 0, "unbalanced quotes: {tag}");
            if let Some(name) = tag.strip_prefix('/') {
                let open = stack.pop().unwrap_or_default();
                assert_eq!(open, name.trim(), "mismatched close");
            } else if !tag.ends_with('/') && !tag.starts_with('!') {
                let name = tag.split_whitespace().next().unwrap_or("").to_string();
                stack.push(name);
            }
            rest = &rest[gt + 1..];
        }
        assert!(stack.is_empty(), "unclosed: {stack:?}");
    }

    fn chart(kind: Kind, unit: Unit, series: Vec<Series>) -> Chart {
        Chart {
            id: "c1".into(),
            title: "Сессии <за> 24 ч & \"всё\"".into(),
            kind,
            unit,
            start: 1_790_812_800,
            end: 1_790_812_800 + DAY,
            tz: 180,
            daily: false,
            series,
        }
    }

    #[test]
    fn empty_chart_is_valid_and_says_so() {
        for series in [
            vec![],
            vec![Series {
                name: "Сессии".into(),
                points: vec![],
            }],
            vec![Series {
                name: "Сессии".into(),
                points: vec![(1_790_812_800 + 600, None)],
            }],
        ] {
            let c = chart(Kind::Line, Unit::Count, series);
            let svg = c.svg();
            assert_well_formed(&svg);
            assert!(svg.starts_with("<svg") && svg.ends_with("</svg>"));
            assert!(svg.contains("Нет данных за этот период"));
            assert!(svg.contains(
                "<title id=\"c1-t\">Сессии &lt;за&gt; 24 ч &amp; &quot;всё&quot;</title>"
            ));
            assert!(svg.contains("role=\"img\""));
            assert!(c.table().is_empty());
            assert_well_formed(&c.html());
        }
    }

    #[test]
    fn line_and_area_charts_are_valid() {
        let start = 1_790_812_800;
        let samples: Vec<(i64, i64)> = (0..288).map(|i| (start + i * 300, (i % 37) * 3)).collect();
        let pts = buckets(&samples, start, start + DAY, 600, Agg::Avg);
        assert_eq!(pts.len(), 144);
        for kind in [Kind::Line, Kind::Area] {
            let mut c = chart(
                kind,
                Unit::Count,
                vec![Series {
                    name: "Сессии".into(),
                    points: pts.clone(),
                }],
            );
            let svg = c.svg();
            assert_well_formed(&svg);
            assert!(svg.contains("class=\"chart-line\""));
            assert_eq!(svg.contains("class=\"chart-area\""), kind == Kind::Area);
            assert_eq!(svg.matches("<rect class=\"chart-hit\"").count(), 144);
            assert!(svg.contains("максимум"));
            // Ticks every 4 hours, labelled in local time (UTC+3).
            assert!(svg.contains(">03:00<") || svg.contains(">04:00<"), "{svg}");
            // Two series: legend in the figure, no end label.
            c.series.push(Series {
                name: "Исходящий <tx>".into(),
                points: pts.clone(),
            });
            let html = c.html();
            assert_well_formed(&html);
            assert!(html.contains("chart-legend") && html.contains("Исходящий &lt;tx&gt;"));
            assert!(!html.contains("class=\"chart-label\""));
        }
    }

    #[test]
    fn gaps_money_bytes_and_percent() {
        let start = 1_790_812_800;
        let pts = vec![
            (start + 3600, Some(19_900)),
            (start + 7200, None),
            (start + 10_800, Some(1_250_000)),
            (start + 14_400, Some(0)),
        ];
        let c = chart(
            Kind::Area,
            Unit::Money,
            vec![Series {
                name: "Выручка".into(),
                points: pts,
            }],
        );
        let svg = c.svg();
        assert_well_formed(&svg);
        // The gap splits the line: a lone dot, then a two-point line.
        assert_eq!(svg.matches("class=\"chart-line\"").count(), 1);
        assert!(svg.contains("class=\"chart-dot\""));
        assert!(svg.contains("тыс.\u{a0}₽"), "{svg}");
        assert!(svg.contains("нет данных"));
        assert_eq!(c.table().len(), 3);
        let b = chart(
            Kind::Line,
            Unit::Bytes,
            vec![Series {
                name: "Трафик".into(),
                points: vec![
                    (start + 60, Some(3 * 1024 * 1024 * 1024)),
                    (start + 120, Some(5)),
                ],
            }],
        );
        assert!(b.svg().contains("ГБ"));
        let p = chart(
            Kind::Line,
            Unit::Percent,
            vec![Series {
                name: "Доступность".into(),
                points: vec![(start + 60, Some(100)), (start + 120, Some(50))],
            }],
        );
        let svg = p.svg();
        assert_well_formed(&svg);
        assert!(svg.contains(">100\u{a0}%<") && svg.contains(">50\u{a0}%<"));
    }

    #[test]
    fn helpers() {
        assert_eq!(nice_scale(7.0, true), (2.0, 8.0));
        assert_eq!(nice_scale(0.0, true), (1.0, 1.0));
        assert_eq!(nice_scale(1990.0, true), (500.0, 2000.0));
        assert_eq!(nice_scale(2.4, false).0, 1.0);
        assert_eq!(compact(1500.0), "1,5\u{a0}тыс.");
        assert_eq!(compact(2000.0), "2\u{a0}тыс.");
        assert_eq!(compact(25_000.0), "25\u{a0}тыс.");
        assert_eq!(compact(2.5), "2,5");
        let s = [(0, 10), (5, 20), (12, 30), (25, 7)];
        assert_eq!(
            buckets(&s, 0, 30, 10, Agg::Avg),
            vec![(5, Some(15)), (15, Some(30)), (25, Some(7))]
        );
        assert_eq!(buckets(&s, 0, 30, 10, Agg::Sum)[0], (5, Some(30)));
        assert_eq!(buckets(&s, 0, 30, 10, Agg::Max)[0], (5, Some(20)));
        assert_eq!(buckets(&s, 0, 40, 10, Agg::Max)[3], (35, None));
        assert!(buckets(&s, 10, 0, 10, Agg::Avg).is_empty());
        assert_eq!(
            positive_deltas(&[(0, 100), (60, 150), (120, 20), (180, 70)]),
            vec![(60, 50), (120, 0), (180, 50)]
        );
        assert_eq!(esc("<a href='x'>&"), "&lt;a href=&#39;x&#39;&gt;&amp;");
        assert_eq!(n(f64::NAN), "0");
        assert_eq!(grouped(1234567), "1\u{202f}234\u{202f}567");
    }
}
