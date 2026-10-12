use super::theme::{self as t, Rgb};
use crate::metrics::{Unit, METRICS};
use crate::store::Point;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, Paint, PathBuilder, Pixmap, SpreadMode,
    Stroke, Transform,
};

pub struct Series {
    pub version: u64,
    pub step: i64,
    pub pts: Vec<Point>,
}

impl Series {
    /// The point nearest `ts` within two steps; `pts` are in time order.
    pub fn near(&self, ts: i64) -> Option<&Point> {
        let step = self.step.max(1);
        let a = self.pts.partition_point(|p| p.ts < ts - step * 2);
        let b = self.pts.partition_point(|p| p.ts <= ts + step * 2);
        self.pts[a..b.max(a)].iter().min_by_key(|p| (p.ts + step / 2 - ts).abs())
    }
}

#[derive(Clone)]
pub struct Layer {
    pub metric: usize,
    pub color: Rgb,
    pub neg: bool,
}

#[derive(Clone)]
pub struct ChartSpec {
    pub layers: Vec<Layer>,
    pub stack: bool,
    pub series: Arc<Series>,
    pub t0: i64,
    pub t1: i64,
    pub cursor: Option<i64>,
    pub ymin: f64,
    pub ymax: f64,
    pub live: bool,
}

pub fn nice_ceil(v: f64, unit: Unit) -> f64 {
    let floor = match unit {
        Unit::Pct => 1.0,
        Unit::Bytes | Unit::Rate => 1024.0,
        Unit::Num => 1.0,
    };
    let v = (v * 1.08).max(floor);
    if matches!(unit, Unit::Bytes | Unit::Rate) {
        let mut base = 1.0;
        while v >= base * 1024.0 {
            base *= 1024.0;
        }
        for m in [1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0, 256.0, 512.0, 1024.0] {
            if base * m >= v {
                return base * m;
            }
        }
        return base * 1024.0;
    }
    let mag = 10f64.powf(v.log10().floor());
    for m in [1.0, 2.0, 2.5, 5.0, 10.0] {
        if mag * m >= v {
            let r = mag * m;
            return if unit == Unit::Pct { r.min(100.0).max(v.min(100.0)) } else { r };
        }
    }
    mag * 10.0
}

impl ChartSpec {
    pub fn unit(&self) -> Unit {
        METRICS[self.layers[0].metric].unit
    }

    pub fn auto_ymax(&mut self, fixed: Option<f64>) {
        if let Some(f) = fixed {
            self.ymax = f;
            return;
        }
        let mut m: f64 = 0.0;
        for p in &self.series.pts {
            if p.ts < self.t0 - self.series.step || p.ts > self.t1 {
                continue;
            }
            if self.stack {
                m = m.max(self.layers.iter().map(|l| p.avg[l.metric]).sum());
            } else {
                for l in &self.layers {
                    m = m.max(p.max[l.metric]);
                }
            }
        }
        self.ymax = nice_ceil(m, self.unit());
    }

    pub fn key(&self, w: u32, h: u32) -> u64 {
        let mut hs = std::hash::DefaultHasher::new();
        (self.series.version, self.t0, self.t1, self.ymax.to_bits(), self.ymin.to_bits(), w, h, self.stack)
            .hash(&mut hs);
        for l in &self.layers {
            (l.metric, l.color, l.neg).hash(&mut hs);
        }
        hs.finish()
    }

    /// Per layer, per column: (avg, max); NaN where there is no data.
    pub fn columns(&self, n: usize) -> Vec<Vec<(f64, f64)>> {
        let nl = self.layers.len();
        let mut sum = vec![vec![0.0; n]; nl];
        let mut mx = vec![vec![f64::MIN; n]; nl];
        let mut cnt = vec![0u32; n];
        let span = (self.t1 - self.t0).max(1) as f64;
        let dt = span / n as f64;
        let step = self.series.step.max(1);
        for p in &self.series.pts {
            if p.ts + step < self.t0 || p.ts > self.t1 {
                continue;
            }
            let a = ((p.ts - self.t0) as f64 / dt).floor() as i64;
            let b = ((((p.ts + step - self.t0) as f64) / dt).ceil() as i64 - 1).max(a);
            for c in a.max(0)..=b.min(n as i64 - 1) {
                let c = c as usize;
                cnt[c] += 1;
                for (li, l) in self.layers.iter().enumerate() {
                    sum[li][c] += p.avg[l.metric];
                    mx[li][c] = mx[li][c].max(p.max[l.metric]);
                }
            }
        }
        let bridge = ((3 * step) as f64 / dt).ceil() as usize + 1;
        let mut out = vec![vec![(f64::NAN, f64::NAN); n]; nl];
        for li in 0..nl {
            let mut last: Option<(usize, (f64, f64))> = None;
            for c in 0..n {
                if cnt[c] > 0 {
                    let v = (sum[li][c] / cnt[c] as f64, mx[li][c]);
                    if let Some((lc, lv)) = last {
                        if c - lc > 1 && c - lc <= bridge {
                            for k in lc + 1..c {
                                out[li][k] = lv;
                            }
                        }
                    }
                    out[li][c] = v;
                    last = Some((c, v));
                }
            }
        }
        out
    }

    pub fn value_at(&self, ts: i64) -> Option<&Point> {
        self.series.near(ts)
    }
}

fn col(c: Rgb, a: f32) -> Color {
    Color::from_rgba8(c.0, c.1, c.2, (a.clamp(0.0, 1.0) * 255.0) as u8)
}

fn paint(c: Rgb, a: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(col(c, a));
    p.anti_alias = true;
    p
}

pub fn time_ticks(t0: i64, t1: i64, max_ticks: usize) -> Vec<i64> {
    const STEPS: [i64; 26] = [
        1, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600, 7200, 10800, 21600, 43200, 86400,
        172800, 345600, 604800, 1209600, 2592000, 7776000, 15552000, 31536000,
    ];
    let span = (t1 - t0).max(1);
    let step = STEPS
        .iter()
        .copied()
        .find(|s| span / s <= max_ticks.max(1) as i64)
        .unwrap_or(31536000);
    let off = chrono::Local::now().offset().local_minus_utc() as i64;
    let off = if step >= 3600 { off } else { 0 };
    let mut t = ((t0 + off) as f64 / step as f64).ceil() as i64 * step - off;
    let mut v = vec![];
    while t <= t1 {
        v.push(t);
        t += step;
    }
    v
}

pub fn scanlines(pm: &mut Pixmap) {
    let w = pm.width() as usize;
    let data = pm.data_mut();
    for (y, row) in data.chunks_mut(w * 4).enumerate() {
        if y % 3 == 2 {
            for px in row.chunks_mut(4) {
                px[0] = (px[0] as f32 * 0.78) as u8;
                px[1] = (px[1] as f32 * 0.78) as u8;
                px[2] = (px[2] as f32 * 0.78) as u8;
            }
        }
    }
}

struct Geom {
    wf: f32,
    hf: f32,
    span: f32,
    base: f32,
    half: f32,
    ymin: f64,
    range: f64,
    r: f32,
}

impl Geom {
    fn new(spec: &ChartSpec, w: u32, h: u32) -> Geom {
        let (wf, hf) = (w as f32, h as f32);
        let mirror = spec.layers.iter().any(|l| l.neg);
        let pad_top = (hf * 0.04).max(2.0);
        let ymax = spec.ymax.max(1e-9);
        Geom {
            wf,
            hf,
            span: (spec.t1 - spec.t0).max(1) as f32,
            base: if mirror { (hf / 2.0).round() } else { hf - 1.0 },
            half: if mirror { hf / 2.0 - pad_top } else { hf - 1.0 - pad_top },
            ymin: spec.ymin,
            range: (ymax - spec.ymin).max(1e-9),
            r: (hf / 60.0).clamp(2.0, 4.0),
        }
    }

    fn ypos(&self, v: f64, neg: bool) -> f32 {
        let d = ((v - self.ymin) / self.range).clamp(0.0, 1.05) as f32 * self.half;
        if neg { self.base + d } else { self.base - d }
    }

    fn cursor_x(&self, spec: &ChartSpec) -> Option<f32> {
        let x = ((spec.cursor? - spec.t0) as f32 / self.span * self.wf).round() + 0.5;
        (x >= 0.0 && x <= self.wf).then_some(x)
    }
}

/// Per layer, per pixel column: (plotted value, peak); stacked layers are cumulative.
fn stacked(spec: &ChartSpec, n: usize) -> (Vec<Vec<f64>>, Vec<Vec<f64>>) {
    let cols = spec.columns(n);
    let nl = spec.layers.len();
    let mut vals: Vec<Vec<f64>> = vec![vec![f64::NAN; n]; nl];
    let mut maxs: Vec<Vec<f64>> = vec![vec![f64::NAN; n]; nl];
    for c in 0..n {
        let mut acc = 0.0;
        for li in 0..nl {
            let (a, m) = cols[li][c];
            if spec.stack {
                if !a.is_nan() {
                    acc += a;
                    vals[li][c] = acc;
                }
            } else {
                vals[li][c] = a;
                maxs[li][c] = m;
            }
        }
    }
    (vals, maxs)
}

fn dot(pm: &mut Pixmap, x: f32, y: f32, c: Rgb, r: f32) {
    for (rr, a) in [(r * 3.2, 0.12), (r * 2.0, 0.3), (r, 1.0)] {
        if let Some(p) = PathBuilder::from_circle(x, y, rr) {
            pm.fill_path(&p, &paint(c, a), FillRule::Winding, Transform::identity(), None);
        }
    }
}

/// The chart without the hover cursor and before `scanlines`.
pub fn render(spec: &ChartSpec, w: u32, h: u32) -> Pixmap {
    let mut pm = Pixmap::new(w.max(2), h.max(2)).unwrap();
    pm.fill(col(t::CHART_BG, 1.0));
    let g = Geom::new(spec, w, h);
    let (wf, hf, base, half, ymin, range) = (g.wf, g.hf, g.base, g.half, g.ymin, g.range);
    let mirror = spec.layers.iter().any(|l| l.neg);
    let ypos = |v: f64, neg: bool| g.ypos(v, neg);

    // Grid
    let grid = paint(t::GRID, 1.0);
    let fine = Stroke { width: 1.0, ..Default::default() };
    for i in 1..=4 {
        for neg in [false, true] {
            if neg && !mirror {
                continue;
            }
            let y = ypos(ymin + range * i as f64 / 4.0, neg).round() + 0.5;
            let mut pb = PathBuilder::new();
            let mut x = 0.0;
            while x < wf {
                pb.move_to(x, y);
                pb.line_to((x + 3.0).min(wf), y);
                x += 6.0;
            }
            if let Some(p) = pb.finish() {
                pm.stroke_path(&p, &grid, &fine, Transform::identity(), None);
            }
        }
    }
    let span = g.span;
    for tk in time_ticks(spec.t0, spec.t1, (w / 110).max(2) as usize) {
        let x = ((tk - spec.t0) as f32 / span * wf).round() + 0.5;
        let mut pb = PathBuilder::new();
        let mut y = 0.0;
        while y < hf {
            pb.move_to(x, y);
            pb.line_to(x, (y + 2.0).min(hf));
            y += 5.0;
        }
        if let Some(p) = pb.finish() {
            pm.stroke_path(&p, &grid, &fine, Transform::identity(), None);
        }
    }

    let n = w as usize;
    let nl = spec.layers.len();
    let (vals, maxs) = stacked(spec, n);

    let order: Vec<usize> = if spec.stack { (0..nl).rev().collect() } else { (0..nl).collect() };
    // Peak envelopes (only meaningful when points are aggregates)
    if !spec.stack {
        for &li in &order {
            let l = &spec.layers[li];
            let mut pb = PathBuilder::new();
            let mut pen = false;
            let mut differs = false;
            for c in 0..n {
                let m = maxs[li][c];
                if m.is_nan() {
                    pen = false;
                    continue;
                }
                if (m - vals[li][c]).abs() > range * 0.01 {
                    differs = true;
                }
                let (x, y) = (c as f32 + 0.5, ypos(m, l.neg));
                if pen { pb.line_to(x, y) } else { pb.move_to(x, y) }
                pen = true;
            }
            if differs {
                if let Some(p) = pb.finish() {
                    let st = Stroke { width: 1.0, ..Default::default() };
                    pm.stroke_path(&p, &paint(l.color, 0.35), &st, Transform::identity(), None);
                }
            }
        }
    }

    for &li in &order {
        let l = &spec.layers[li];
        let v = &vals[li];
        // Contiguous runs
        let mut c = 0;
        while c < n {
            if v[c].is_nan() {
                c += 1;
                continue;
            }
            let start = c;
            while c < n && !v[c].is_nan() {
                c += 1;
            }
            let end = c;
            let mut line = PathBuilder::new();
            let mut area = PathBuilder::new();
            area.move_to(start as f32, base);
            for k in start..end {
                let (x, y) = (k as f32 + 0.5, ypos(v[k], l.neg));
                if k == start { line.move_to(x, y) } else { line.line_to(x, y) }
                area.line_to(x, y);
            }
            area.line_to(end as f32, base);
            area.close();
            let peak_y = if l.neg { base + half } else { base - half };
            if let Some(ap) = area.finish() {
                let stops = vec![
                    GradientStop::new(0.0, col(l.color, if spec.stack { 0.75 } else { 0.55 })),
                    GradientStop::new(1.0, col(l.color, if spec.stack { 0.35 } else { 0.02 })),
                ];
                if let Some(sh) = LinearGradient::new(
                    tiny_skia::Point::from_xy(0.0, peak_y),
                    tiny_skia::Point::from_xy(0.0, base),
                    stops,
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    let mut p = Paint::default();
                    p.shader = sh;
                    p.anti_alias = true;
                    pm.fill_path(&ap, &p, FillRule::Winding, Transform::identity(), None);
                }
            }
            if let Some(lp) = line.finish() {
                for (wid, a) in [(7.0, 0.07), (4.0, 0.16), (1.6, 1.0)] {
                    let st = Stroke { width: wid, line_join: tiny_skia::LineJoin::Round, ..Default::default() };
                    let c = if wid < 2.0 { l.color.mix(Rgb(255, 255, 255), 0.25) } else { l.color };
                    pm.stroke_path(&lp, &paint(c, a), &st, Transform::identity(), None);
                }
            }
        }
    }

    // Baseline
    {
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, base.min(hf - 0.5));
        pb.line_to(wf, base.min(hf - 0.5));
        if let Some(p) = pb.finish() {
            let st = Stroke { width: 1.0, ..Default::default() };
            pm.stroke_path(&p, &paint(t::LINE, 1.0), &st, Transform::identity(), None);
        }
    }

    if spec.live {
        for (li, l) in spec.layers.iter().enumerate() {
            if let Some(c) = (0..n).rev().find(|&c| !vals[li][c].is_nan()) {
                if c + 8 >= n {
                    dot(&mut pm, c as f32 + 0.5, ypos(vals[li][c], l.neg), l.color, g.r);
                }
            }
        }
    }
    pm
}

/// Pixel columns `[lo, hi)` the hover cursor can touch, or None when it is off the chart.
pub fn cursor_px(spec: &ChartSpec, w: u32, h: u32) -> Option<(u32, u32)> {
    let g = Geom::new(spec, w, h);
    let x = g.cursor_x(spec)?;
    let reach = (g.r * 3.2).max(2.5);
    let lo = (x - reach).floor() as i64 - 2;
    let hi = (x + reach).ceil() as i64 + 2;
    Some((lo.clamp(0, w as i64) as u32, hi.clamp(0, w as i64) as u32))
}

/// Draws the hover cursor onto a copy of `render`'s output (same size), before `scanlines`.
pub fn draw_cursor(spec: &ChartSpec, pm: &mut Pixmap) {
    let g = Geom::new(spec, pm.width(), pm.height());
    let Some(x) = g.cursor_x(spec) else { return };
    let n = pm.width() as usize;
    let (vals, _) = stacked(spec, n);
    let mut pb = PathBuilder::new();
    pb.move_to(x, 0.0);
    pb.line_to(x, g.hf);
    if let Some(p) = pb.finish() {
        for (wid, a) in [(5.0, 0.12), (1.0, 0.9)] {
            let st = Stroke { width: wid, ..Default::default() };
            pm.stroke_path(&p, &paint(t::YELLOW, a), &st, Transform::identity(), None);
        }
    }
    let c = (x as usize).min(n.saturating_sub(1));
    for (li, l) in spec.layers.iter().enumerate() {
        if !vals[li][c].is_nan() {
            dot(pm, x, g.ypos(vals[li][c], l.neg), l.color.mix(Rgb(255, 255, 255), 0.4), g.r);
        }
    }
}

pub fn render_heat(rows: &[Vec<f32>], ncores: usize, w: u32, h: u32) -> Pixmap {
    let mut pm = Pixmap::new(w.max(2), h.max(2)).unwrap();
    pm.fill(col(t::CHART_BG, 1.0));
    let (wu, hu) = (pm.width() as usize, pm.height() as usize);
    if ncores == 0 || rows.is_empty() {
        return pm;
    }
    let gap = hu / ncores >= 5;
    let data = pm.data_mut();
    let tlen = rows.len();
    for y in 0..hu {
        let core = (y * ncores / hu).min(ncores - 1);
        let row_start = core * hu / ncores;
        let row_end = (core + 1) * hu / ncores;
        if gap && y + 1 == row_end && row_end - row_start > 2 {
            continue;
        }
        for x in 0..wu {
            // newest at right edge
            let ti = x * tlen / wu;
            let v = rows[ti].get(core).copied().unwrap_or(0.0) as f64 / 100.0;
            let c = t::heat(v);
            let i = (y * wu + x) * 4;
            data[i] = c.0;
            data[i + 1] = c.1;
            data[i + 2] = c.2;
            data[i + 3] = 255;
        }
    }
    // no scanlines here: they nearly triple this image's PNG size
    pm
}

const EIGHTHS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

pub fn render_text(spec: &ChartSpec, buf: &mut Buffer, area: Rect) {
    let (w, h) = (area.width as usize, area.height as usize);
    if w == 0 || h == 0 {
        return;
    }
    let bg = t::CHART_BG.c();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            buf[(x, y)].set_char(' ').set_bg(bg);
        }
    }
    let mirror = spec.layers.iter().any(|l| l.neg);
    let cols = spec.columns(w);
    let ymin = spec.ymin;
    let range = (spec.ymax - ymin).max(1e-9);
    let nl = spec.layers.len();
    let rows_up = if mirror { h / 2 } else { h };
    let rows_down = h - rows_up;
    for c in 0..w {
        let mut acc = 0.0;
        let mut tops: Vec<(f64, &Layer)> = vec![];
        for li in 0..nl {
            let a = cols[li][c].0;
            if a.is_nan() {
                continue;
            }
            let v = if spec.stack { acc += a; acc } else { a };
            tops.push((v, &spec.layers[li]));
        }
        // draw tallest first so lower layers paint over
        tops.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (v, l) in tops {
            let rows = if l.neg { rows_down } else { rows_up };
            let e = (((v - ymin) / range).clamp(0.0, 1.0) * rows as f64 * 8.0).round() as usize;
            for r in 0..rows {
                let fill = e.saturating_sub(r * 8).min(8);
                if fill == 0 {
                    break;
                }
                let x = area.left() + c as u16;
                if l.neg {
                    let y = area.top() + rows_up as u16 + r as u16;
                    let cell = &mut buf[(x, y)];
                    if fill == 8 {
                        cell.set_char('█').set_fg(l.color.c());
                    } else {
                        cell.set_char(EIGHTHS[8 - fill]).set_fg(t::CHART_BG.c()).set_bg(l.color.c());
                    }
                } else {
                    let y = area.top() + (rows_up - 1 - r) as u16;
                    buf[(x, y)].set_char(EIGHTHS[fill]).set_fg(l.color.c());
                }
            }
        }
    }
    if let Some(cur) = spec.cursor {
        let span = (spec.t1 - spec.t0).max(1) as f64;
        let c = ((cur - spec.t0) as f64 / span * w as f64) as i64;
        if c >= 0 && (c as usize) < w {
            for y in area.top()..area.bottom() {
                let cell = &mut buf[(area.left() + c as u16, y)];
                if cell.symbol() == " " {
                    cell.set_char('│').set_fg(t::YELLOW.c());
                } else {
                    cell.set_bg(t::YELLOW.mix(t::BG, 0.6).c());
                }
            }
        }
    }
}

pub fn render_heat_text(rows: &[Vec<f32>], ncores: usize, buf: &mut Buffer, area: Rect) {
    let (w, h) = (area.width as usize, area.height as usize);
    if w == 0 || h == 0 || ncores == 0 || rows.is_empty() {
        return;
    }
    let slots = h * 2;
    let tlen = rows.len();
    let val = |slot: usize, x: usize| -> f64 {
        let c0 = slot * ncores / slots;
        let c1 = ((slot + 1) * ncores / slots).max(c0 + 1).min(ncores);
        let ti = x * tlen / w;
        let r = &rows[ti];
        (c0..c1).map(|c| r.get(c).copied().unwrap_or(0.0) as f64).sum::<f64>() / (c1 - c0) as f64 / 100.0
    };
    for y in 0..h {
        for x in 0..w {
            let top = t::heat(val(y * 2, x));
            let bot = t::heat(val(y * 2 + 1, x));
            buf[(area.left() + x as u16, area.top() + y as u16)]
                .set_char('▀')
                .set_fg(top.c())
                .set_bg(bot.c());
        }
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;
    use crate::metrics as m;

    pub fn series(step: i64, n: usize, gaps: bool, agg: bool) -> Arc<Series> {
        let mut s: u64 = 0x9e3779b97f4a7c15;
        let mut rnd = || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (s >> 33) as f64 / (1u64 << 31) as f64
        };
        let mut pts = vec![];
        for i in 0..n {
            if gaps && (i % 97) > 85 {
                continue;
            }
            let mut v = [0.0; m::N];
            for (k, x) in v.iter_mut().enumerate() {
                *x = match METRICS[k].unit {
                    Unit::Pct => 5.0 + 60.0 * rnd() + 30.0 * ((i as f64 / 40.0).sin().abs()),
                    Unit::Bytes | Unit::Rate => 1e6 * (1.0 + 50.0 * rnd()),
                    Unit::Num => 10.0 * rnd(),
                };
            }
            let mut p = Point::from_vals(1_000_000 + i as i64 * step, v, ("a".into(), 1.0), ("b".into(), 2.0));
            if agg {
                for k in 0..m::N {
                    p.max[k] = p.avg[k] * (1.0 + rnd());
                }
            }
            pts.push(p);
        }
        Arc::new(Series { version: 1, step, pts })
    }

    fn spec(layers: Vec<Layer>, stack: bool, series: Arc<Series>, span: i64, cursor: Option<i64>, live: bool) -> ChartSpec {
        let t1 = series.pts.last().map(|p| p.ts).unwrap_or(1_000_000) + series.step;
        let mut s = ChartSpec { layers, stack, series, t0: t1 - span, t1, cursor, ymin: 0.0, ymax: 1.0, live };
        s.auto_ymax(None);
        s
    }

    fn l(metric: usize, color: Rgb, neg: bool) -> Layer {
        Layer { metric, color, neg }
    }

    /// (name, spec, width px, height px)
    pub fn charts() -> Vec<(String, ChartSpec, u32, u32)> {
        let plain = series(1, 700, false, false);
        let gappy = series(1, 700, true, false);
        let agg = series(60, 700, false, true);
        let t1 = 1_000_000 + 700;
        let mut out = vec![];
        let cpu = || vec![l(m::CPU, t::CYAN, false)];
        let stack = || vec![l(m::CPU_USER, t::CYAN, false), l(m::CPU_SYS, t::MAGENTA, false), l(m::CPU_IOWAIT, t::YELLOW, false)];
        let mirror = || vec![l(m::NET_RX, t::GREEN, false), l(m::NET_TX, t::MAGENTA, true)];
        let multi = || vec![l(m::DISK_READ, t::CYAN, false), l(m::DISK_WRITE, t::ORANGE, false)];
        for (name, w, h) in [("big", 920u32, 320u32), ("wide", 1920, 460), ("small", 140, 40), ("odd", 333, 97)] {
            for (cn, cur) in [
                ("none", None),
                ("mid", Some(t1 - 300)),
                ("left", Some(t1 - 600)),
                ("left1", Some(t1 - 599)),
                ("right", Some(t1)),
                ("right1", Some(t1 - 1)),
                ("gap", Some(1_000_000 + 188)),
                ("q", Some(t1 - 451)),
            ] {
                out.push((format!("{name}-cpu-{cn}"), spec(cpu(), false, plain.clone(), 600, cur, true), w, h));
                out.push((format!("{name}-stack-{cn}"), spec(stack(), true, plain.clone(), 600, cur, false), w, h));
                out.push((format!("{name}-mirror-{cn}"), spec(mirror(), false, gappy.clone(), 600, cur, true), w, h));
                let acur = cur.map(|c| 1_000_000 + (c - 1_000_000) * 60);
                out.push((format!("{name}-agg-{cn}"), spec(multi(), false, agg.clone(), 600 * 60, acur, true), w, h));
            }
        }
        out
    }

    pub fn heats() -> Vec<(String, Vec<Vec<f32>>, usize, u32, u32)> {
        let mut s: u32 = 7;
        let mut rows = vec![];
        for _ in 0..300 {
            let r: Vec<f32> = (0..64)
                .map(|_| {
                    s = s.wrapping_mul(1103515245).wrapping_add(12345);
                    (s >> 16) as f32 % 101.0
                })
                .collect();
            rows.push(r);
        }
        vec![
            ("heat-big".into(), rows.clone(), 64, 1100, 340),
            ("heat-small".into(), rows.clone(), 64, 140, 40),
            ("heat-few".into(), rows.iter().map(|r| r[..4].to_vec()).collect(), 4, 660, 280),
        ]
    }
}
