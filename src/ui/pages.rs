// SPDX-License-Identifier: MIT
// Copyright (c) 2026 singularity098

//! The stats view's pages: History (the calendar, when you play, the range in review), Rhythm
//! (tempo, velocity and timing over the range) and Kit or Keys. Amounts are drawn as heatmaps;
//! bars are only for lists that compare lengths (drums, chords).

use std::collections::BTreeMap;

use chrono::{Datelike, Duration, Local, NaiveDate, TimeZone, Weekday};
use femtovg::renderer::OpenGl;
use femtovg::{Align, Canvas, Color, LineCap, Paint, Path};

use super::theme::{self, commas, WithAlpha};
use super::{Action, Editor, Overlay, Rect, TempoSource, Ui};
use crate::kit::Role;
use crate::stats::{self, History, Span, Stats};
use crate::store::BINS;

/// Velocity bins counted as ghost notes (below 48) and accents (112 and up).
const GHOST_BINS: usize = 3;
const ACCENT_BIN: usize = 7;
/// Swing and offsets need this many measurements before they're shown.
const MIN_SAMPLES: u32 = 8;
/// The calendar: where it starts, its cells and the space between them.
const CAL: (f32, f32) = (50.0, 136.0);
const CELL: f32 = 11.0;
const PITCH: f32 = 13.0;
/// How bright a cell is, by quartile.
const LEVELS: [u8; 4] = [90, 140, 195, 255];

/// A cell of the calendar.
struct Cell {
    r: Rect,
    hits: u64,
    tip: String,
    /// What a click shows.
    action: Action,
}

fn weekday_name(i: usize) -> &'static str {
    ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"][i % 7]
}

fn part_of_day(hour: usize) -> &'static str {
    match hour {
        0..=5 => "nights",
        6..=11 => "mornings",
        12..=17 => "afternoons",
        _ => "evenings",
    }
}

/// How steady an average distance from the grid is.
fn steadiness(ms: f64) -> &'static str {
    match ms {
        m if m < 6.0 => "very tight",
        m if m < 11.0 => "tight",
        m if m < 18.0 => "a little loose",
        _ => "loose",
    }
}

/// Hits a second as sixteenth notes at a tempo: 4 a beat.
fn sixteenths_bpm(rate: f64) -> f64 {
    rate * 15.0
}

/// A unix minute in local time.
fn minute_label(m: i64, format: &str) -> String {
    Local.timestamp_opt(m * 60, 0).single().map(|t| t.format(format).to_string()).unwrap_or_default()
}

fn plural(n: usize, unit: &str) -> String {
    format!("{} {unit}{}", commas(n as u64), if n == 1 { "" } else { "s" })
}

/// Tempos in rows for a heatmap, fastest first: each row's lowest BPM, how many BPM a row covers,
/// and hits per row and bucket. Rows cover what you mostly play; the odd stray lands in the
/// outermost ones.
fn tempo_rows(buckets: &[BTreeMap<u16, u32>], all: &BTreeMap<u16, u32>) -> (Vec<u16>, u16, Vec<Vec<u64>>) {
    let total: u64 = all.values().map(|&n| n as u64).sum();
    let at = |q: f64| {
        let mut acc = 0;
        all.iter().find(|(_, &n)| { acc += n as u64; acc as f64 >= q * total as f64 }).map_or(120, |(&bpm, _)| bpm)
    };
    let (lo, hi) = (at(0.01), at(0.99));
    let step = [5u16, 10, 20, 40].into_iter().find(|s| hi / s - lo / s < 7).unwrap_or(80);
    // At least three rows, so one steady tempo still looks like a tempo and not a solid block.
    let (first, last) = if hi / step - lo / step < 2 { ((lo / step).saturating_sub(1), lo / step + 1) } else { (lo / step, hi / step) };
    let starts: Vec<u16> = (first..=last).rev().map(|k| k * step).collect();
    let mut rows = vec![vec![0u64; buckets.len()]; starts.len()];
    for (col, hist) in buckets.iter().enumerate() {
        for (&bpm, &n) in hist {
            rows[(last - (bpm / step).clamp(first, last)) as usize][col] += n as u64;
        }
    }
    (starts, step, rows)
}

/// Rows of cells as slices, for [`Editor::heat`].
fn slices<T: AsRef<[u64]>>(rows: &[T]) -> Vec<&[u64]> {
    rows.iter().map(|r| r.as_ref()).collect()
}

impl Editor {
    /// A panel with a heading.
    fn panel(&self, c: &mut Canvas<OpenGl>, r: Rect, title: &str) {
        Self::rounded(c, r, 6.0, Some(theme::panel_fill()), Some(Paint::color(theme::hairline())));
        self.label(c, r.x + 14.0, r.y + 18.0, title, theme::dim(), Align::Left);
    }

    /// Two centred lines saying why there's nothing to show.
    fn empty(&self, c: &mut Canvas<OpenGl>, r: Rect, title: &str, hint: &str) {
        self.text(c, r.x + r.w / 2.0, r.y + r.h / 2.0 - 10.0, title, 14.0, theme::dim(), Align::Center);
        self.text(c, r.x + r.w / 2.0, r.y + r.h / 2.0 + 12.0, hint, 12.0, theme::faint().with_alpha(110), Align::Center);
    }

    /// A big gradient number with a small unit after it; returns the right edge.
    fn big(&self, c: &mut Canvas<OpenGl>, x: f32, y: f32, value: &str, unit: &str, size: f32) -> f32 {
        let vw = self.measure(c, value, size, 200.0);
        let paint = theme::gradient(x, 0.0, x + vw.max(40.0), 0.0, 255)
            .with_font(&[self.font])
            .with_font_size(size)
            .with_font_weight(200.0)
            .with_text_align(Align::Left)
            .with_text_baseline(femtovg::Baseline::Middle);
        let _ = c.fill_text(x, y, value, &paint);
        let uw = self.text(c, x + vw + 6.0, y + size * 0.18, unit, 13.0, theme::dim(), Align::Left);
        x + vw + 6.0 + uw
    }

    // ---- Rhythm ----

    pub(super) fn draw_rhythm(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats) {
        let (lw, rx, rw) = self.columns(376.0, 400.0);
        let ey = self.extra().1;
        let h = 164.0 + ey / 2.0;
        self.draw_tempo(c, ui, stats, Rect::new(16.0, 100.0, lw, h));
        self.draw_velocity(c, ui, stats, Rect::new(16.0, 108.0 + h, lw, h));
        self.draw_timing(c, ui, stats, Rect::new(rx, 100.0, rw, 336.0 + ey));
    }

    /// Where a trend goes in a panel, with room for labels on its left and under it.
    fn trend_area(p: Rect) -> Rect {
        Rect::new(p.x + 46.0, p.y + 70.0, p.w - 60.0, p.h - 92.0)
    }

    fn row_label(&self, c: &mut Canvas<OpenGl>, area: Rect, rows: usize, row: usize, s: &str) {
        let y = area.y + (row as f32 + 0.5) * area.h / rows as f32 - 1.0;
        self.text(c, area.x - 8.0, y, s, 10.0, theme::faint(), Align::Right);
    }

    fn draw_tempo(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats, p: Rect) {
        self.panel(c, p, "Tempo");
        let source = ui.tempo_source;
        let rp = Rect::new(p.x + p.w - 64.0, p.y + 6.0, 56.0, 24.0);
        let rl = Rect::new(rp.x - 58.0, p.y + 6.0, 56.0, 24.0);
        self.small_toggle(c, ui, rl, "Played", source == TempoSource::Played, Action::TempoSource(TempoSource::Played));
        self.small_toggle(c, ui, rp, "Project", source == TempoSource::Project, Action::TempoSource(TempoSource::Project));
        ui.tips.push((rl, "The tempo you played at\nworked out from your notes, no click needed".into()));
        ui.tips.push((rp, "The project's tempo\nwhile the host's transport plays".into()));
        let (all, buckets) = match source {
            TempoSource::Played => (&stats.detail.tempo, &stats.bucket_tempo),
            TempoSource::Project => (&stats.detail.host_tempo, &stats.bucket_host_tempo),
        };
        let Some(sum) = stats::summarize(all) else {
            let body = Rect::new(p.x, p.y + 30.0, p.w, p.h - 30.0);
            match source {
                TempoSource::Played => self.empty(c, body, "No steady tempo yet", "It shows after a few seconds of steady playing."),
                TempoSource::Project => self.empty(c, body, "No project tempo", "Logged while the host's transport plays."),
            }
            return;
        };
        self.big(c, p.x + 14.0, p.y + 48.0, &format!("{:.0}", sum.mode), "BPM, most often", 28.0);
        self.text(c, p.x + p.w - 14.0, p.y + 53.0, &format!("median {:.0}  ·  average {:.0}", sum.median, sum.mean), 12.5, theme::dim(), Align::Right);

        let (starts, step, rows) = tempo_rows(buckets, all);
        let area = Self::trend_area(p);
        self.heat(c, ui, area, &slices(&rows), &|row, col| {
            let value = match stats::summarize(&buckets[col]) {
                None if stats.counts[col] == 0 => "Not played".to_string(),
                None => "No steady tempo".to_string(),
                Some(s) => format!("{} notes at {}–{} BPM  ·  median {:.0}", commas(rows[row][col]), starts[row], starts[row] + step - 1, s.median),
            };
            (stats.bucket_label(col), value)
        });
        for (row, bpm) in starts.iter().enumerate() {
            self.row_label(c, area, starts.len(), row, &bpm.to_string());
        }
        self.trend_axis(c, area, stats);
    }

    fn draw_velocity(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats, p: Rect) {
        self.panel(c, p, "Velocity");
        let (Some(avg), Some(lo), Some(hi)) = (stats::average_velocity(&stats.vels), stats::quantile(&stats.vels, 0.1), stats::quantile(&stats.vels, 0.9)) else {
            self.empty(c, Rect::new(p.x, p.y + 30.0, p.w, p.h - 30.0), "Nothing played in this range", "");
            return;
        };
        self.big(c, p.x + 14.0, p.y + 48.0, &format!("{avg:.0}"), "on average", 28.0);
        self.text(c, p.x + p.w - 14.0, p.y + 53.0, &format!("most between {lo} and {hi}"), 12.5, theme::dim(), Align::Right);

        // Bins of 16, hardest at the top.
        let mut rows = vec![vec![0u64; stats.counts.len()]; BINS];
        for (col, vels) in stats.bucket_vels.iter().enumerate() {
            for (v, &n) in vels.iter().enumerate() {
                rows[BINS - 1 - v / 16][col] += n as u64;
            }
        }
        let area = Self::trend_area(p);
        self.heat(c, ui, area, &slices(&rows), &|row, col| {
            let from = (BINS - 1 - row) * 16;
            let value = match stats::average_velocity(&stats.bucket_vels[col]) {
                Some(avg) => format!("{} notes at {}–{}  ·  average {avg:.0}", commas(rows[row][col]), from.max(1), from + 15),
                None => "Not played".to_string(),
            };
            (stats.bucket_label(col), value)
        });
        for row in (0..BINS).step_by(2) {
            self.row_label(c, area, BINS, row, &((BINS - 1 - row) * 16).to_string());
        }
        self.trend_axis(c, area, stats);
    }

    fn draw_timing(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats, p: Rect) {
        self.panel(c, p, "Timing");
        self.text(c, p.x + p.w - 14.0, p.y + 18.0, "against a grid that follows you", 11.5, theme::faint(), Align::Right);
        let d = &stats.detail;
        if d.timing.0 == 0 {
            let body = Rect::new(p.x, p.y + 30.0, p.w, p.h - 30.0);
            self.empty(c, body, "Nothing measured yet", "Timing needs steady playing: a beat, not free time.");
            return;
        }
        let ms = d.timing.1 as f64 / d.timing.0 as f64 / 10.0;
        let right = self.big(c, p.x + 14.0, p.y + 48.0, &format!("±{ms:.1}"), "ms", 28.0);
        self.gradient_text(c, right + 14.0, p.y + 52.0, steadiness(ms), 15.0, 120.0, Align::Left);
        self.text(c, p.x + p.w - 14.0, p.y + 53.0, &format!("{} notes", commas(d.timing.0 as u64)), 12.5, theme::dim(), Align::Right);
        ui.tips.push((
            Rect::new(p.x + 14.0, p.y + 32.0, p.w - 28.0, 32.0),
            "How far notes land from an imagined grid, on average\nthat follows your own tempo; lower is steadier".into(),
        ));

        // The trend takes the room the drums below don't need.
        let drums = ui.stats_kit.is_drums();
        let rows_h = if drums { 100.0 + self.extra().1 * 0.4 } else { 0.0 };
        let area = Rect::new(p.x + 60.0, p.y + 82.0, p.w - 74.0, p.h - 182.0 - rows_h);
        Self::hline(c, area.x, area.x + area.w, area.y + area.h, theme::hairline());
        Self::hline(c, area.x, area.x + area.w, area.y, theme::hairline().with_alpha(10));
        let values: Vec<Option<f64>> = stats.bucket_timing.iter().map(|&(n, sum)| (n > 0).then(|| sum as f64 / n as f64 / 10.0)).collect();
        self.series(c, ui, area, &values, &|v| format!("{v:.1} ms"), &|i| {
            let value = match values[i] {
                Some(ms) => format!("{ms:.1} ms from the grid, on average ({} notes)", commas(stats.bucket_timing[i].0 as u64)),
                None if stats.counts[i] > 0 => "No steady rhythm to measure".to_string(),
                None => "Not played".to_string(),
            };
            (stats.bucket_label(i), value)
        });
        self.trend_axis(c, area, stats);

        // Swing and drift.
        let y = area.y + area.h + 38.0;
        self.label(c, p.x + 14.0, y, "Swing", theme::faint(), Align::Left);
        self.label(c, p.x + 200.0, y, "Drift", theme::faint(), Align::Left);
        if d.swing.0 >= MIN_SAMPLES {
            let sw = d.swing.1 as f64 / d.swing.0 as f64 / 10.0;
            self.big(c, p.x + 14.0, y + 22.0, &format!("{sw:.0}%"), "", 22.0);
            let feel = if sw < 54.0 { "straight" } else if sw < 62.0 { "a light swing" } else if sw < 70.0 { "triplet swing" } else { "hard swing" };
            self.text(c, p.x + 14.0, y + 42.0, feel, 12.0, theme::dim(), Align::Left);
            ui.tips.push((Rect::new(p.x + 14.0, y - 8.0, 170.0, 58.0), format!("Off-beats {sw:.1}% of the way through the beat\n50% is straight, 67% triplet swing")));
        } else {
            self.text(c, p.x + 14.0, y + 22.0, "not enough off-beats", 12.0, theme::faint().with_alpha(110), Align::Left);
        }
        if d.drift.0 > 0 {
            let per_min = d.drift.1 as f64 / d.drift.0 as f64 / 100.0;
            self.big(c, p.x + 200.0, y + 22.0, &format!("{per_min:+.1}"), "BPM a minute", 22.0);
            let feel = if per_min > 0.5 { "you tend to speed up" } else if per_min < -0.5 { "you tend to slow down" } else { "you keep the tempo" };
            self.text(c, p.x + 200.0, y + 42.0, feel, 12.0, theme::dim(), Align::Left);
            ui.tips.push((Rect::new(p.x + 200.0, y - 8.0, 170.0, 58.0), format!("Over {} minutes of steady playing\nhow much the tempo rose or fell", d.drift.0)));
        } else {
            self.text(c, p.x + 200.0, y + 22.0, "needs a steady minute", 12.0, theme::faint().with_alpha(110), Align::Left);
        }
        if !drums {
            return;
        }

        // Ahead or behind, per drum.
        let y = p.y + p.h - rows_h + 6.0;
        self.label(c, p.x + 14.0, y, "Ahead or behind", theme::faint(), Align::Left);
        let mut rows: Vec<(String, u32, f64)> = d
            .offsets
            .iter()
            .filter(|(_, (n, _))| *n >= MIN_SAMPLES * 4)
            .map(|(&note, &(n, sum))| (ui.stats_kit.drum_label(note), n, sum as f64 / n as f64 / 10.0))
            .collect();
        if rows.is_empty() {
            self.text(c, p.x + 14.0, y + 22.0, "Not enough measured per drum yet.", 12.0, theme::faint().with_alpha(110), Align::Left);
            return;
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.1));
        let row_h = 18.0;
        rows.truncate(((rows_h - 24.0) / row_h) as usize);
        let (mid, half) = (p.x + 196.0, 70.0);
        let mut axis = Path::new();
        axis.move_to(mid, y + 12.0);
        axis.line_to(mid, y + 12.0 + rows.len() as f32 * row_h);
        c.stroke_path(&axis, &Paint::color(theme::hairline()).with_line_width(1.0));
        for (i, (name, n, off)) in rows.iter().enumerate() {
            let ry = y + 21.0 + i as f32 * row_h;
            let name = self.fit(c, name, 12.5, 104.0);
            self.text(c, p.x + 14.0, ry, &name, 12.5, theme::text(), Align::Left);
            // A dot where the drum lands, 15 ms early to 15 ms late.
            let x = mid + (*off as f32 / 15.0).clamp(-1.0, 1.0) * half;
            let paint = theme::gradient(mid - half, 0.0, mid + half, 0.0, 230);
            let mut stem = Path::new();
            stem.move_to(mid, ry);
            stem.line_to(x, ry);
            c.stroke_path(&stem, &paint.clone().with_line_width(1.0));
            let mut dot = Path::new();
            dot.circle(x, ry, 3.5);
            c.fill_path(&dot, &paint);
            let s = if off.abs() < 0.5 { "on it".to_string() } else if *off < 0.0 { format!("{:.1} ms early", -off) } else { format!("{off:.1} ms late") };
            self.text(c, p.x + p.w - 14.0, ry, &s, 12.0, theme::dim(), Align::Right);
            ui.tips.push((Rect::new(p.x + 8.0, ry - row_h / 2.0, p.w - 16.0, row_h), format!("{name}: {} notes measured\nrelative to the grid of all your notes", commas(*n as u64))));
        }
    }

    // ---- Kit ----

    pub(super) fn draw_kit_stats(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats) {
        let (lw, rx, rw) = self.columns(470.0, 500.0);
        let ey = self.extra().1;
        let k = ey / 3.0;
        self.draw_dynamics(c, ui, stats, Rect::new(16.0, 100.0, lw, 336.0 + ey));
        self.draw_speed(c, ui, stats, Rect::new(rx, 100.0, rw, 100.0 + k));
        self.draw_balance(c, ui, stats, Rect::new(rx, 208.0 + k, rw, 104.0 + k));
        self.draw_pedal(c, ui, stats, Rect::new(rx, 320.0 + 2.0 * k, rw, 116.0 + k));
    }

    fn draw_dynamics(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats, p: Rect) {
        self.panel(c, p, "Drums");
        // (name, the note its velocities are logged under, hits)
        let mut drums: Vec<(String, Option<u8>, u64)> = ui
            .kit
            .drums()
            .into_iter()
            .map(|(name, notes)| {
                let hits = notes.iter().map(|&n| stats.notes[n as usize]).sum();
                (name, Some(notes[0]), hits)
            })
            .collect();
        drums.sort_by_key(|d| std::cmp::Reverse(d.2));
        let named: u64 = drums.iter().map(|d| d.2).sum();
        if stats.total > named {
            drums.push(("Other".into(), None, stats.total - named));
        }
        let total = stats.total.max(1);
        let cols = [(p.x + 124.0, "share"), (p.x + 246.0, "soft to hard"), (p.x + 346.0, "ghost"), (p.x + 404.0, "accents")];
        for (x, s) in cols {
            self.text(c, x, p.y + 40.0, s, 11.0, theme::faint(), Align::Left);
        }
        // Rows get closer to fit a bigger kit.
        let body = p.h - 60.0;
        let row_h = (body / drums.len().max(1) as f32).clamp(20.0, 30.0);
        let fit = (body / row_h + 0.01) as usize;
        for (i, (name, lead, hits)) in drums.iter().take(fit).enumerate() {
            let y = p.y + 50.0 + (i as f32 + 0.5) * row_h;
            let share = *hits as f64 / total as f64;
            let neglected = share < 0.01 && lead.is_some();
            let name_fit = self.fit(c, name, 13.5, 104.0);
            self.text(c, p.x + 14.0, y, &name_fit, 13.5, if neglected || lead.is_none() { theme::dim() } else { theme::text() }, Align::Left);
            let bins = lead.and_then(|n| stats.detail.drum_vels.get(&n)).copied().unwrap_or([0; BINS]);
            let measured: u32 = bins.iter().sum();
            let avg = if measured > 0 {
                format!(" · average velocity about {:.0}", bins.iter().enumerate().map(|(k, &n)| (k as f64 * 16.0 + 8.0) * n as f64).sum::<f64>() / measured as f64)
            } else {
                String::new()
            };
            let detail = if lead.is_some() { "ghost notes: velocity under 48, accents: 112 and up" } else { "notes without a name; name them under Drums" };
            ui.tips.push((Rect::new(p.x + 8.0, y - row_h / 2.0, p.w - 16.0, row_h), format!("{name}: {} hits{avg}\n{detail}", commas(*hits))));
            // Share of all hits.
            let bw = 70.0;
            let mut track = Path::new();
            track.rect(p.x + 124.0, y - 2.0, bw, 4.0);
            c.fill_path(&track, &Paint::color(theme::hairline()));
            let mut bar = Path::new();
            bar.rect(p.x + 124.0, y - 2.0, (bw * share as f32).max(if *hits > 0 { 1.0 } else { 0.0 }), 4.0);
            c.fill_path(&bar, &theme::gradient(p.x + 124.0, 0.0, p.x + 124.0 + bw, 0.0, 230));
            self.text(c, p.x + 200.0, y, &format!("{:.0}%", share * 100.0), 12.0, theme::dim(), Align::Left);
            if neglected {
                self.text(c, p.x + 246.0, y, "hardly played", 12.0, Color::rgba(240, 150, 170, 170), Align::Left);
            } else if measured > 0 {
                // How hard: a cell per 16 velocities.
                let cells = bins.map(|n| n as u64);
                self.heat(c, ui, Rect::new(p.x + 246.0, y - 6.0, 90.0, 14.0), &[&cells], &|_, k| {
                    (format!("{name}, velocity {}–{}", (k * 16).max(1), k * 16 + 15), format!("{} hits", commas(cells[k])))
                });
                let ghost = bins[..GHOST_BINS].iter().sum::<u32>() as f64 / measured as f64;
                let accent = bins[ACCENT_BIN] as f64 / measured as f64;
                self.text(c, p.x + 346.0, y, &format!("{:.0}%", ghost * 100.0), 12.5, theme::dim(), Align::Left);
                self.text(c, p.x + 404.0, y, &format!("{:.0}%", accent * 100.0), 12.5, theme::dim(), Align::Left);
            }
        }
        if drums.len() > fit {
            self.text(c, p.x + p.w - 14.0, p.y + 18.0, &format!("and {} more", drums.len() - fit), 11.0, theme::faint(), Align::Right);
        }
    }

    fn draw_speed(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats, p: Rect) {
        self.panel(c, p, "Speed");
        let d = &stats.detail;
        match d.speed {
            Some((note, r)) => {
                let rate = r as f64 / 10.0;
                self.gradient_text(c, p.x + 14.0, p.y + 44.0, &format!("16ths at {:.0} BPM", sixteenths_bpm(rate)), 18.0, 180.0, Align::Left);
                let who = if ui.stats_kit.is_drums() { ui.stats_kit.drum_label(note) } else { "notes".to_string() };
                self.text(c, p.x + 14.0, p.y + 66.0, &format!("{who}, {rate:.1} hits a second"), 12.0, theme::dim(), Align::Left);
                ui.tips.push((Rect::new(p.x, p.y, p.w, 74.0), "Top speed: the fastest eight hits in a row\non one drum".into()));
            }
            None => {
                self.text(c, p.x + 14.0, p.y + 50.0, "No fast runs yet", 13.0, theme::dim(), Align::Left);
            }
        }
        self.text(c, p.x + 14.0, p.y + 86.0, &format!("{} rolls  ·  {} fills", commas(d.rolls as u64), commas(d.fills as u64)), 12.5, theme::dim(), Align::Left);
        ui.tips.push((
            Rect::new(p.x, p.y + 76.0, p.w, 22.0),
            "Rolls: 6+ fast hits on a snare or tom\nFills: 4+ hits moving across the toms".into(),
        ));
    }

    fn draw_balance(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats, p: Rect) {
        self.panel(c, p, "Balance");
        let roles = ui.stats_kit.roles();
        let total = stats.total.max(1) as f64;
        let mut by_role = [0u64; 7];
        let (mut ride, mut hat) = (0u64, 0u64);
        for n in 0..128usize {
            let hits = stats.notes[n];
            by_role[roles[n] as usize] += hits;
            let name = ui.stats_kit.name(n as u8).map(str::to_lowercase);
            let is_ride = match &name {
                Some(name) => name.contains("ride"),
                None => matches!(n, 51 | 53 | 59),
            };
            if is_ride {
                ride += hits;
            }
            if matches!(roles[n], Role::HiHat) {
                hat += hits;
            }
        }
        let ratio = match (ride, hat) {
            (0, 0) => "no ride or hi-hat".to_string(),
            (0, _) => "all hi-hat".to_string(),
            (_, 0) => "all ride".to_string(),
            (r, h) if h >= r => format!("1 : {:.1}", h as f64 / r as f64),
            (r, h) => format!("{:.1} : 1", r as f64 / h as f64),
        };
        self.text(c, p.x + 14.0, p.y + 44.0, "Ride : hi-hat", 12.5, theme::dim(), Align::Left);
        self.gradient_text(c, p.x + 110.0, p.y + 44.0, &ratio, 16.0, 120.0, Align::Left);
        let pct = |r: Role| by_role[r as usize] as f64 / total * 100.0;
        self.text(c, p.x + 14.0, p.y + 70.0, &format!("Kick {:.0}%  ·  Snare {:.0}%  ·  Toms {:.0}%", pct(Role::Kick), pct(Role::Snare), pct(Role::Tom)), 12.5, theme::dim(), Align::Left);
        self.text(c, p.x + 14.0, p.y + 90.0, &format!("Hi-hat {:.0}%  ·  Cymbals {:.0}%", pct(Role::HiHat) + pct(Role::HatPedal), pct(Role::Cymbal)), 12.5, theme::dim(), Align::Left);
    }

    fn draw_pedal(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats, p: Rect) {
        self.panel(c, p, "Hi-hat pedal");
        let roles = ui.stats_kit.roles();
        let chicks: u64 = (0..128).filter(|&n| roles[n] == Role::HatPedal).map(|n| stats.notes[n]).sum();
        if chicks > 0 {
            self.text(c, p.x + p.w - 14.0, p.y + 18.0, &format!("{} pedal hits", commas(chicks)), 11.5, theme::faint(), Align::Right);
        }
        let bins = stats.detail.pedal;
        let measured: u32 = bins.iter().sum();
        if measured == 0 {
            let (a, b) = if ui.stats_kit.pedal_cc == 0 {
                ("Turn on Hi-hat pedal under Drums", "to see how open you play the hats.")
            } else {
                ("No hi-hat hits with the pedal read yet", "Play the hats with the pedal connected.")
            };
            self.text(c, p.x + 14.0, p.y + 54.0, a, 12.5, theme::dim(), Align::Left);
            self.text(c, p.x + 14.0, p.y + 74.0, b, 12.0, theme::faint().with_alpha(110), Align::Left);
            return;
        }
        let area = Rect::new(p.x + 14.0, p.y + 38.0, p.w - 28.0, 24.0);
        let values = bins.map(|n| n as u64);
        self.heat(c, ui, area, &[&values], &|_, i| (format!("Pedal {}–{}", i * 16, i * 16 + 15), format!("{} hi-hat hits", commas(values[i]))));
        self.text(c, area.x, area.y + area.h + 10.0, "pedal up", 10.5, theme::faint(), Align::Left);
        self.text(c, area.x + area.w, area.y + area.h + 10.0, "down", 10.5, theme::faint(), Align::Right);
        let share = |r: std::ops::Range<usize>| bins[r].iter().sum::<u32>() as f64 / measured as f64 * 100.0;
        let s = format!("open {:.0}%  ·  half {:.0}%  ·  closed {:.0}%", share(0..3), share(3..5), share(5..8));
        self.text(c, p.x + 14.0, p.y + p.h - 14.0, &s, 12.5, theme::dim(), Align::Left);
    }

    // ---- Keys ----

    pub(super) fn draw_keys_stats(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats) {
        let (lw, rx, rw) = self.columns(376.0, 400.0);
        let ey = self.extra().1;
        let k = ey / 3.0;
        self.draw_chords(c, ui, stats, Rect::new(16.0, 100.0, lw, 336.0 + ey));
        self.draw_notes(c, ui, stats, Rect::new(rx, 100.0, rw, 136.0 + k));
        self.draw_intervals(c, ui, stats, Rect::new(rx, 244.0 + k, rw, 84.0 + k));
        self.draw_session_keys(c, ui, stats, Rect::new(rx, 336.0 + 2.0 * k, rw, 100.0 + k));
    }

    fn draw_chords(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats, p: Rect) {
        self.panel(c, p, "Chords");
        let mut chords: Vec<(u16, u32)> = stats.detail.chords.iter().map(|(&m, &n)| (m, n)).collect();
        if chords.is_empty() {
            self.empty(c, p, "No chords yet", "Three or more notes at once count as a chord.");
            return;
        }
        chords.sort_by_key(|&(m, n)| (std::cmp::Reverse(n), m));
        let total: u32 = chords.iter().map(|c| c.1).sum();
        self.text(c, p.x + p.w - 14.0, p.y + 18.0, &format!("{} played", commas(total as u64)), 11.5, theme::faint(), Align::Right);
        let max = chords[0].1 as f32;
        for (i, (mask, n)) in chords.iter().take(10).enumerate() {
            let y = p.y + 50.0 + i as f32 * 28.0;
            let name = stats::chord_name(*mask);
            if i == 0 {
                self.gradient_text(c, p.x + 14.0, y, &name, 15.0, 90.0, Align::Left);
            } else {
                self.text(c, p.x + 14.0, y, &self.fit(c, &name, 13.5, 96.0), 13.5, theme::text(), Align::Left);
            }
            let (bx, bw) = (p.x + 118.0, p.w - 196.0);
            let mut bar = Path::new();
            bar.rect(bx, y - 2.0, (bw * *n as f32 / max).max(1.0), 4.0);
            c.fill_path(&bar, &theme::gradient(bx, 0.0, bx + bw, 0.0, 220));
            self.text(c, p.x + p.w - 14.0, y, &commas(*n as u64), 12.0, theme::dim(), Align::Right);
            let notes = (0..12).filter(|k| mask >> k & 1 == 1).map(|k| stats::NOTE_NAMES[k]).collect::<Vec<_>>().join(" ");
            ui.tips.push((Rect::new(p.x + 8.0, y - 14.0, p.w - 16.0, 28.0), format!("{name}: {notes}\n{:.0}% of chords", *n as f64 / total as f64 * 100.0)));
        }
    }

    /// Which notes: by name, and where on the keyboard.
    fn draw_notes(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats, p: Rect) {
        self.panel(c, p, "Notes");
        let lo = stats.notes.iter().position(|&n| n > 0);
        let hi = stats.notes.iter().rposition(|&n| n > 0);
        let (Some(lo), Some(hi)) = (lo, hi) else {
            self.text(c, p.x + 14.0, p.y + 50.0, "Nothing played", 13.0, theme::dim(), Align::Left);
            return;
        };
        let pc = stats::pitch_classes(&stats.notes);
        if let Some(scale) = stats::likely_scale(&pc) {
            self.gradient_text(c, p.x + p.w - 14.0, p.y + 18.0, &format!("mostly {scale}"), 13.0, 180.0, Align::Right);
        }
        let total = stats.total.max(1) as f64;
        let k = p.h - 136.0;
        let area = Rect::new(p.x + 14.0, p.y + 34.0, p.w - 28.0, 24.0 + k / 2.0);
        self.heat(c, ui, area, &[&pc], &|_, i| (format!("{}, in every octave", stats::NOTE_NAMES[i]), format!("{} notes  ·  {:.0}%", commas(pc[i]), pc[i] as f64 / total * 100.0)));
        for (i, name) in stats::NOTE_NAMES.iter().enumerate() {
            self.text(c, area.x + (i as f32 + 0.5) * area.w / 12.0 - 1.0, area.y + area.h + 9.0, name, 10.5, theme::faint(), Align::Center);
        }

        // Where you play, across the keyboard (A0 to C8).
        let area = Rect::new(area.x, area.y + area.h + 24.0, area.w, 14.0 + k / 2.0);
        self.heat(c, ui, area, &[&stats.notes[21..=108]], &|_, i| (format!("{} · {}", i + 21, stats::note_name(i as u8 + 21)), format!("{} notes", commas(stats.notes[i + 21]))));
        for note in (24..=108).step_by(12) {
            self.text(c, area.x + (note as f32 - 20.5) * area.w / 88.0, area.y + area.h + 8.0, &stats::note_name(note), 9.5, theme::faint(), Align::Center);
        }
        let (octaves, rest) = ((hi - lo) / 12, (hi - lo) % 12);
        let width = match (octaves, rest) {
            (0, s) => plural(s, "semitone"),
            (o, 0) => plural(o, "octave"),
            (o, s) => format!("{} and {}", plural(o, "octave"), plural(s, "semitone")),
        };
        self.text(c, p.x + 14.0, area.y + area.h + 24.0, &format!("{} to {}  ·  {width}", stats::note_name(lo as u8), stats::note_name(hi as u8)), 12.5, theme::dim(), Align::Left);
    }

    fn draw_intervals(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats, p: Rect) {
        self.panel(c, p, "Intervals");
        let speed = stats.detail.speed.map(|(_, r)| format!("  ·  up to {:.1} notes a second", r as f64 / 10.0)).unwrap_or_default();
        self.text(c, p.x + p.w - 14.0, p.y + 18.0, &format!("between single notes{speed}"), 11.5, theme::faint(), Align::Right);
        let iv = &stats.detail.intervals;
        if iv.iter().all(|&n| n == 0) {
            self.empty(c, Rect::new(p.x, p.y + 16.0, p.w, p.h - 16.0), "No melodies yet", "Single notes one after another.");
            return;
        }
        let mut values: Vec<u64> = iv[..13].iter().map(|&n| n as u64).collect();
        values.push(iv[13..].iter().map(|&n| n as u64).sum());
        let area = Rect::new(p.x + 14.0, p.y + 34.0, p.w - 28.0, p.h - 58.0);
        self.heat(c, ui, area, &[&values], &|_, i| {
            (if i < 13 { stats::interval_name(i) } else { "More than an octave".to_string() }, format!("{} times", commas(values[i])))
        });
        let short = ["U", "m2", "M2", "m3", "M3", "P4", "TT", "P5", "m6", "M6", "m7", "M7", "8ve", "+"];
        let slot = area.w / short.len() as f32;
        for (i, s) in short.iter().enumerate() {
            self.text(c, area.x + (i as f32 + 0.5) * slot - 1.0, area.y + area.h + 9.0, s, 10.0, theme::faint(), Align::Center);
        }
    }

    fn draw_session_keys(&self, c: &mut Canvas<OpenGl>, _ui: &mut Ui, stats: &Stats, p: Rect) {
        self.panel(c, p, "Keys by session");
        let sessions: Vec<&stats::Session> = stats.sessions.iter().rev().filter(|s| s.hits >= 50).take(3).collect();
        if sessions.is_empty() {
            self.text(c, p.x + 14.0, p.y + 50.0, "No sessions long enough to tell", 12.5, theme::dim(), Align::Left);
            return;
        }
        for (i, s) in sessions.iter().enumerate() {
            let y = p.y + 42.0 + i as f32 * 20.0;
            let when = minute_label(s.start, "%a %-d %b, %H:%M");
            self.text(c, p.x + 14.0, y, &format!("{when}  ·  {}", theme::duration((s.end - s.start) as f64)), 12.5, theme::dim(), Align::Left);
            let scale = stats::likely_scale(&s.pitch_classes).unwrap_or_else(|| "–".to_string());
            self.text(c, p.x + p.w - 14.0, y, &scale, 12.5, theme::text(), Align::Right);
        }
    }

    // ---- History ----

    pub(super) fn draw_history(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats) {
        let Some(history) = ui.history.clone() else { return };
        let today = Local::now().date_naive();
        let records = records(&history, ui, today);
        self.parts_line(c, ui, 16.0, 106.0, self.w() - 16.0, records);

        // The weeks up to today; more of them in a wider window.
        let weeks = (((self.w() - CAL.0 - 60.0) / PITCH) as i64).max(53);
        let first = stats::monday_of(today) - Duration::weeks(weeks - 1);
        if ui.query.span == Span::All && history.days.keys().next().is_some_and(|&d| d < first) {
            self.draw_years(c, ui, &history, today);
        } else {
            self.draw_calendar(c, ui, &history, today, weeks);
        }
        let (lw, rx, rw) = self.columns(470.0, 500.0);
        let h = 186.0 + self.extra().1;
        self.draw_when(c, ui, stats, Rect::new(16.0, 250.0, lw, h));
        self.draw_review(c, ui, stats, Rect::new(rx, 250.0, rw, h));
    }

    /// A day per cell and a week per column, with the range shown outlined. Click a day or a
    /// month's name to go there.
    fn draw_calendar(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, history: &History, today: NaiveDate, weeks: i64) {
        let audio = ui.stats_kit.is_audio();
        let first_of = |last: NaiveDate| stats::monday_of(last) - Duration::weeks(weeks - 1);
        let range = ui.query.days(today);
        // It stays put while you look around in it; a range further back gets its own year.
        let last = match range {
            Some((start, end)) if start < first_of(today) => {
                NaiveDate::from_ymd_opt((end - Duration::days(1)).year(), 12, 31).unwrap_or(today).min(today)
            }
            _ => today,
        };
        let first = first_of(last);
        for (i, d) in ["Mon", "Wed", "Fri"].iter().enumerate() {
            self.text(c, CAL.0 - 8.0, CAL.1 + (i * 2) as f32 * PITCH + CELL / 2.0, d, 10.0, theme::faint(), Align::Right);
        }
        let mut cells = Vec::new();
        let mut outline = Path::new();
        let shown = |d: NaiveDate| range.is_some_and(|(start, end)| d >= start && d < end) && d >= first && d <= last;
        let mut month_seen = 0;
        for (i, day) in first.iter_days().take_while(|&d| d <= last).enumerate() {
            let (col, row) = (i / 7, i % 7);
            let r = Rect::new(CAL.0 + col as f32 * PITCH, CAL.1 + row as f32 * PITCH, CELL, CELL);
            if row == 0 && day.month() != month_seen && day.day() <= 7 {
                month_seen = day.month();
                let start = day.with_day(1).unwrap_or(day);
                let total = history.total(start, start + chrono::Months::new(1));
                self.calendar_label(c, ui, r.x, &day.format("%b").to_string(), Some((format!("{}\n{}", day.format("%B %Y"), amount(audio, total)), Action::Show(Span::Month, day))));
            }
            let hits = history.days.get(&day).copied().unwrap_or(0);
            let value = match history.played.get(&day) {
                None => "Not played".to_string(),
                Some(&m) if !audio => format!("{}  ·  {}", amount(audio, hits), theme::duration(m)),
                Some(_) => amount(audio, hits),
            };
            cells.push(Cell { r, hits, tip: format!("{}\n{value}", day.format("%a %-d %b %Y")), action: Action::Show(Span::Day, day) });
            // The range's outline runs between the cells: a line wherever the neighbour isn't in it.
            if shown(day) {
                let (x0, y0, x1, y1) = (r.x - 1.0, r.y - 1.0, r.x + CELL + 1.0, r.y + CELL + 1.0);
                for (open, a, b) in [
                    (!shown(day - Duration::days(7)), (x0, y0), (x0, y1)),
                    (!shown(day + Duration::days(7)), (x1, y0), (x1, y1)),
                    (row == 0 || !shown(day - Duration::days(1)), (x0, y0), (x1, y0)),
                    (row == 6 || !shown(day + Duration::days(1)), (x0, y1), (x1, y1)),
                ] {
                    if open {
                        outline.move_to(a.0, a.1);
                        outline.line_to(b.0, b.1);
                    }
                }
            }
        }
        self.calendar_cells(c, ui, cells, weeks as f32 * PITCH, 7);
        c.stroke_path(&outline, &Paint::color(theme::text()).with_line_width(1.0).with_line_cap(LineCap::Square));
    }

    /// All time, once that's more than the calendar holds: a year per row and a week per cell.
    /// Click a week or a year to go there.
    fn draw_years(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, history: &History, today: NaiveDate) {
        let audio = ui.stats_kit.is_audio();
        let weeks = history.weeks();
        let last = today.iso_week().year();
        let first = weeks.keys().next().map_or(last, |d| d.iso_week().year()).max(last - 6);
        for month in 1..=12 {
            let day = NaiveDate::from_ymd_opt(last, month, 1).unwrap_or(today);
            self.calendar_label(c, ui, CAL.0 + (day.ordinal0() / 7) as f32 * PITCH, &day.format("%b").to_string(), None);
        }
        let mut cells = Vec::new();
        for (row, year) in (first..=last).enumerate() {
            let y = CAL.1 + row as f32 * PITCH;
            let r = Rect::new(16.0, y - 1.0, CAL.0 - 20.0, PITCH);
            let color = if r.contains(ui.mouse) && matches!(ui.overlay, Overlay::None) { theme::text() } else { theme::dim() };
            self.text(c, CAL.0 - 8.0, y + CELL / 2.0, &year.to_string(), 10.0, color, Align::Right);
            if let (Some(start), Some(end)) = (NaiveDate::from_ymd_opt(year, 1, 1), NaiveDate::from_ymd_opt(year + 1, 1, 1)) {
                ui.tips.push((r, format!("{year}\n{}", amount(audio, history.total(start, end)))));
                ui.regions.push((r, Action::Show(Span::Year, start)));
            }
            for week in 1..=53 {
                let Some(start) = NaiveDate::from_isoywd_opt(year, week, Weekday::Mon).filter(|&d| d <= today) else { break };
                let hits = weeks.get(&start).copied().unwrap_or(0);
                let value = if hits == 0 { "Not played".to_string() } else { amount(audio, hits) };
                cells.push(Cell {
                    r: Rect::new(CAL.0 + (week - 1) as f32 * PITCH, y, CELL, CELL),
                    hits,
                    tip: format!("Week of {}\n{value}", start.format("%-d %b %Y")),
                    action: Action::Show(Span::Week, start),
                });
            }
        }
        self.calendar_cells(c, ui, cells, 53.0 * PITCH, (last - first + 1) as usize);
    }

    /// A month's name above the calendar, with its tooltip and what a click shows.
    fn calendar_label(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, x: f32, name: &str, link: Option<(String, Action)>) {
        let r = Rect::new(x - 2.0, CAL.1 - 19.0, 30.0, 17.0);
        let hovered = link.is_some() && r.contains(ui.mouse) && matches!(ui.overlay, Overlay::None);
        self.text(c, x, CAL.1 - 10.0, name, 10.0, if hovered { theme::text() } else { theme::dim() }, Align::Left);
        if let Some((tip, action)) = link {
            ui.tips.push((r, tip));
            ui.regions.push((r, action));
        }
    }

    /// The calendar's cells, `w` wide in `rows` rows, brighter for more, and the legend under them.
    /// The levels are the quartiles of what's shown, so one huge day doesn't dim the rest.
    fn calendar_cells(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, cells: Vec<Cell>, w: f32, rows: usize) {
        let fill = |c: &mut Canvas<OpenGl>, r: Rect, alpha: u8| {
            let mut p = Path::new();
            p.rounded_rect(r.x, r.y, r.w, r.h, 2.0);
            c.fill_path(&p, &theme::gradient(CAL.0, CAL.1, CAL.0 + w, CAL.1 + 7.0 * PITCH, alpha));
        };
        let mut played: Vec<u64> = cells.iter().map(|cell| cell.hits).filter(|&n| n > 0).collect();
        played.sort_unstable();
        let q = |k: f64| played.get(((played.len() as f64 - 1.0) * k).round() as usize).copied().unwrap_or(0);
        let cuts = [q(0.25), q(0.5), q(0.75)];
        let mut empty = Path::new();
        for Cell { r, hits, tip, action } in cells {
            if hits == 0 {
                empty.rounded_rect(r.x, r.y, r.w, r.h, 2.0);
            } else {
                fill(c, r, LEVELS[cuts.iter().filter(|&&cut| hits > cut).count()]);
            }
            if r.contains(ui.mouse) && matches!(ui.overlay, Overlay::None) {
                let mut p = Path::new();
                p.rounded_rect(r.x, r.y, r.w, r.h, 2.0);
                c.stroke_path(&p, &Paint::color(Color::rgba(255, 255, 255, 160)).with_line_width(1.0));
            }
            ui.tips.push((r, tip));
            ui.regions.push((r, action));
        }
        c.fill_path(&empty, &Paint::color(theme::hairline().with_alpha(16)));

        let y = CAL.1 + rows as f32 * PITCH + 2.0;
        let right = CAL.0 + w - (PITCH - CELL);
        let tw = self.text(c, right, y + CELL / 2.0, "more", 10.0, theme::faint(), Align::Right);
        let x = right - tw - 6.0 - LEVELS.len() as f32 * PITCH;
        for (i, &alpha) in LEVELS.iter().enumerate() {
            fill(c, Rect::new(x + i as f32 * PITCH, y, CELL, CELL), alpha);
        }
        self.text(c, x - 6.0, y + CELL / 2.0, "less", 10.0, theme::faint(), Align::Right);
    }

    /// When you play: weekdays by hour, or for one day its hours in steps of five minutes.
    fn draw_when(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats, p: Rect) {
        let day = stats.query.span == Span::Day;
        self.panel(c, p, if day { "Through the day" } else { "When you play" });
        if stats.total == 0 {
            self.empty(c, p, "Nothing played in this range", "");
            return;
        }
        let wh = &stats.week_hours;
        let note = match (stats.sessions.first(), stats.sessions.last()) {
            (Some(a), Some(b)) if day => format!("from {} to {}", minute_label(a.start, "%H:%M"), minute_label(b.end, "%H:%M")),
            _ => {
                // The busiest weekday and part of the day.
                let day = (0..7).max_by_key(|&d| wh[d].iter().sum::<u64>()).unwrap_or(0);
                let part = (0..4).max_by_key(|&k| (0..7).map(|d| wh[d][k * 6..k * 6 + 6].iter().sum::<u64>()).sum::<u64>()).unwrap_or(0);
                format!("mostly {}s, {}", weekday_name(day), part_of_day(part * 6))
            }
        };
        self.gradient_text(c, p.x + p.w - 14.0, p.y + 18.0, &note, 13.0, 200.0, Align::Right);
        let audio = ui.stats_kit.is_audio();
        let area = Rect::new(p.x + 44.0, p.y + 36.0, p.w - 56.0, p.h - 58.0);
        if day {
            self.heat(c, ui, area, &slices(&stats.hour_slots), &|slot, h| {
                let (to_h, to_m) = if slot == 11 { ((h + 1) % 24, 0) } else { (h, slot * 5 + 5) };
                (format!("{h:02}:{:02}–{to_h:02}:{to_m:02}", slot * 5), amount(audio, stats.hour_slots[slot][h]))
            });
            for slot in (0..12).step_by(3) {
                self.row_label(c, area, 12, slot, &format!(":{:02}", slot * 5));
            }
        } else {
            self.heat(c, ui, area, &slices(wh), &|d, h| {
                (format!("{}s, {h:02}:00–{:02}:00", weekday_name(d), (h + 1) % 24), amount(audio, wh[d][h]))
            });
            for d in 0..7 {
                self.row_label(c, area, 7, d, &weekday_name(d)[..3]);
            }
        }
        for h in (0..24).step_by(3) {
            self.text(c, area.x + (h as f32 + 0.5) * area.w / 24.0 - 1.0, area.y + area.h + 9.0, &h.to_string(), 10.0, theme::faint(), Align::Center);
        }
    }

    /// The range in numbers. What needs the notes themselves is on the other pages.
    fn draw_review(&self, c: &mut Canvas<OpenGl>, ui: &mut Ui, stats: &Stats, p: Rect) {
        let title = match stats.query.span {
            Span::Day => "The day in review",
            Span::Week => "The week in review",
            Span::Month => "The month in review",
            Span::Year => "The year in review",
            Span::All => "All of it in review",
        };
        self.panel(c, p, title);
        if stats.total == 0 {
            self.text(c, p.x + 14.0, p.y + 44.0, "Nothing played in this range", 12.5, theme::dim(), Align::Left);
            return;
        }
        let rows = review_rows(stats, ui);
        let row_h = ((p.h - 40.0) / 8.0).clamp(18.0, 26.0);
        for (i, Row { label, value, tip }) in rows.into_iter().enumerate() {
            let y = p.y + 30.0 + (i as f32 + 0.5) * row_h;
            self.text(c, p.x + 14.0, y, label, 12.5, theme::dim(), Align::Left);
            let value = self.fit(c, &value, 12.5, p.w - 128.0);
            self.text(c, p.x + p.w - 14.0, y, &value, 12.5, theme::text(), Align::Right);
            if let Some(tip) = tip {
                ui.tips.push((Rect::new(p.x + 8.0, y - row_h / 2.0, p.w - 16.0, row_h), tip));
            }
        }
    }
}

/// The line above the calendar, over all time: streaks, days played and personal bests.
fn records(history: &History, ui: &Ui, today: NaiveDate) -> Vec<(String, Option<(String, String)>)> {
    let audio = ui.stats_kit.is_audio();
    let mut parts = Vec::new();
    match history.current_streak(today) {
        Some(s) => parts.push((format!("Streak {}", plural(s.days() as usize, "day")), None)),
        None => parts.push(("No streak going".to_string(), None)),
    }
    if let Some(s) = history.longest_streak() {
        let when = format!("{} – {}", s.first.format("%-d %b %Y"), s.last.format("%-d %b %Y"));
        parts.push((format!("longest {}", s.days()), Some((when, format!("{} in a row", plural(s.days() as usize, "day"))))));
    }
    parts.push((format!("{} played", plural(history.days.len(), "day")), None));
    let mut best = |what: &str, n: u64, when: String| {
        let short = if audio { super::seconds_text(n) } else { commas(n) };
        parts.push((format!("best {what} {short}"), Some((format!("Best {what}: {when}"), amount(audio, n)))));
    };
    if let Some((d, n)) = history.best_day() {
        best("day", n, d.format("%A %-d %B %Y").to_string());
    }
    if let Some((d, n)) = history.best_week() {
        best("week", n, format!("the week of {}", d.format("%-d %B %Y")));
    }
    // An audio profile's busiest minute is just a full one.
    if let Some((m, n)) = history.best_minute.filter(|_| !audio) {
        best("minute", n, minute_label(m, "%a %-d %b %Y, %H:%M"));
    }
    parts
}

/// A line of the review.
struct Row {
    label: &'static str,
    value: String,
    tip: Option<String>,
}

/// The review's lines, the ones with something to say (eight at most).
fn review_rows(s: &Stats, ui: &Ui) -> Vec<Row> {
    let audio = ui.stats_kit.is_audio();
    let mut rows = Vec::new();
    let mut add = |label, value: String, tip: Option<String>| rows.push(Row { label, value, tip });
    if !audio {
        let tip = s.pace.map(|pace| {
            format!("{} logged; part-played minutes count in part\na full minute is {}+ notes", theme::duration(s.logged_total as f64), commas(pace.round() as u64))
        });
        add("Time played", theme::duration(s.played_total), tip);
        if let Some(rate) = s.per_minute() {
            add("Notes a minute", commas(rate.round() as u64), Some("On average\nwhile playing".into()));
        }
    }
    if s.query.span != Span::Day {
        let today = Local::now().date_naive();
        // All time starts with the first day played.
        let first = match s.query.days(today) {
            Some((start, _)) => start,
            None => s.days.keys().next().copied().unwrap_or(today),
        };
        let days = (s.query.last_day(today) - first).num_days() + 1;
        let time = if audio { s.total as f64 / 60.0 } else { s.played_total } / days as f64;
        let average = if audio { theme::duration(time) } else { format!("{}  ·  {}", commas((s.total as f64 / days as f64).round() as u64), theme::duration(time)) };
        add("A day", average, Some(format!("On average, over the {} so far\nincluding the ones you didn't play", plural(days as usize, "day"))));
        let streak = stats::longest_run(&s.days);
        add("Days played", format!("{} of {}", commas(s.days.len() as u64), commas(days as u64)), Some(format!("Longest streak in this range\n{}", plural(streak as usize, "day"))));
        if let Some((d, &n)) = s.days.iter().rev().max_by_key(|(_, &n)| n) {
            let format = if s.query.span == Span::All { "%-d %b %Y" } else { "%a %-d %b" };
            add("Busiest day", d.format(format).to_string(), Some(format!("{}\n{}", d.format("%A %-d %B %Y"), amount(audio, n))));
        }
    }
    if let Some(longest) = s.sessions.iter().max_by_key(|x| x.end - x.start) {
        let without = if audio { "playing" } else { "a note" };
        add(
            "Sessions",
            format!("{}  ·  longest {}", commas(s.sessions.len() as u64), theme::duration((longest.end - longest.start) as f64)),
            Some(format!("The longest: {}\na session ends after {} minutes without {without}", minute_label(longest.start, "%a %-d %b %Y, %H:%M"), stats::SESSION_GAP)),
        );
    }
    if let Some((m, n)) = s.busiest.filter(|_| !audio) {
        add("Busiest minute", amount(audio, n), Some(format!("{}\n{}", minute_label(m, "%a %-d %b %Y, %H:%M"), amount(audio, n))));
    }
    if ui.stats_kit.is_drums() {
        if let Some((name, n)) = ui.stats_kit.drum_counts(&s.notes).into_iter().filter(|(n, _)| n != "Other").max_by_key(|(_, n)| *n) {
            add("Favourite drum", name, Some(format!("{}\n{:.0}% of your hits", amount(audio, n), n as f64 / s.total.max(1) as f64 * 100.0)));
        }
    } else if !audio {
        if let Some(scale) = stats::likely_scale(&stats::pitch_classes(&s.notes)) {
            add("Key", scale, Some("The scale\nthat fits your notes best".into()));
        }
    }
    rows
}

/// An amount of a profile's unit: notes, or time for an audio profile (which logs seconds).
fn amount(audio: bool, n: u64) -> String {
    if audio { super::seconds_text(n) } else { format!("{} notes", commas(n)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tempo_rows_cover_what_you_mostly_play() {
        let rows_of = |hist: &[(u16, u32)]| {
            let all: BTreeMap<u16, u32> = hist.iter().copied().collect();
            tempo_rows(&[all.clone(), BTreeMap::new()], &all)
        };
        // 96 to 141 BPM in tens, fastest first; the stray at 200 lands in the top row.
        let (starts, step, rows) = rows_of(&[(96, 500), (120, 900), (141, 300), (200, 2)]);
        assert_eq!((starts, step), (vec![140, 130, 120, 110, 100, 90], 10));
        assert_eq!(rows.iter().map(|r| r[0]).collect::<Vec<_>>(), [302, 0, 900, 0, 0, 500]);
        assert!(rows.iter().all(|r| r[1] == 0));
        // One steady tempo gets an empty row on both sides.
        let (starts, step, rows) = rows_of(&[(120, 50)]);
        assert_eq!((starts, step), (vec![125, 120, 115], 5));
        assert_eq!(rows.iter().map(|r| r[0]).collect::<Vec<_>>(), [0, 50, 0]);
        // Whatever the spread, no more than seven rows.
        let (starts, _, rows) = rows_of(&[(40, 10), (90, 10), (240, 10)]);
        assert!(starts.len() <= 7);
        assert_eq!(rows.iter().map(|r| r[0]).sum::<u64>(), 30);
    }
}
