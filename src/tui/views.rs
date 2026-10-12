use super::app::{App, GroupRow, Hit, Modal, SortKey, Tab, RANGES, TABS};
use super::chart::{self, ChartSpec, Layer};
use super::gfx::{Img, ImgReq};
use super::theme::{self as t, Rgb};
use crate::metrics::{self as m, fmt_m, METRICS};
use crate::util::{fmt_ago, fmt_bytes, fmt_dur, fmt_rate, fmt_ts, fmt_ts_short, now, truncate};
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

// ---------------------------------------------------------------- primitives

fn fill(buf: &mut Buffer, r: Rect, bg: Rgb) {
    let r = r.intersection(buf.area);
    let st = Style::default().bg(bg.c()).fg(t::TEXT.c());
    for y in r.top()..r.bottom() {
        for x in r.left()..r.right() {
            buf[(x, y)].reset();
            buf[(x, y)].set_char(' ').set_style(st);
        }
    }
}

/// Write text clipped to `maxx`; returns the x after the text.
fn put(buf: &mut Buffer, x: u16, y: u16, maxx: u16, text: &str, st: Style) -> u16 {
    if y >= buf.area.bottom() || x >= maxx.min(buf.area.right()) {
        return x;
    }
    let w = maxx.min(buf.area.right()) - x;
    buf.set_stringn(x, y, text, w as usize, st).0
}

fn put_r(buf: &mut Buffer, right: u16, y: u16, text: &str, st: Style) -> u16 {
    let w = text.chars().count() as u16;
    let x = right.saturating_sub(w);
    put(buf, x, y, right, text, st);
    x
}

fn hrect(x: u16, y: u16, w: u16) -> Rect {
    Rect::new(x, y, w, 1)
}

const LEFT8: [char; 9] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉', '█'];
const UP8: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

fn gbar(buf: &mut Buffer, x: u16, y: u16, w: u16, frac: f64, c0: Rgb, c1: Rgb, bg: Rgb) {
    let total = (frac.clamp(0.0, 1.0) * w as f64 * 8.0).round() as i64;
    for i in 0..w {
        let e = (total - i as i64 * 8).clamp(0, 8) as usize;
        let c = c0.mix(c1, i as f32 / w.max(1) as f32);
        let cell = &mut buf[(x + i, y)];
        if e > 0 {
            cell.set_char(LEFT8[e]).set_fg(c.c()).set_bg(bg.c());
        } else {
            cell.set_char('━').set_fg(t::GRID.c()).set_bg(bg.c());
        }
    }
}

fn spark(buf: &mut Buffer, r: Rect, vals: &[f64], maxv: f64, c: Rgb) {
    let (w, h) = (r.width as usize, r.height as usize);
    if w == 0 || h == 0 {
        return;
    }
    let maxv = maxv.max(1e-9);
    let start = vals.len().saturating_sub(w);
    let off = w - (vals.len() - start);
    for (i, v) in vals[start..].iter().enumerate() {
        let e = ((v / maxv).clamp(0.0, 1.0) * h as f64 * 8.0).round() as usize;
        for row in 0..h {
            let f = e.saturating_sub(row * 8).min(8);
            let cell = &mut buf[(r.x + (off + i) as u16, r.bottom() - 1 - row as u16)];
            if f > 0 {
                cell.set_char(UP8[f]).set_fg(c.c());
            }
        }
    }
}

fn panel(buf: &mut Buffer, r: Rect, title: &str, accent: Rgb, right: &[(String, Style)]) -> Rect {
    let r = r.intersection(buf.area);
    if r.width < 6 || r.height < 3 {
        return Rect::default();
    }
    fill(buf, r, t::PANEL);
    let line = t::sp(t::LINE);
    let acc = t::sp(accent);
    let (l, rt, top, bot) = (r.left(), r.right() - 1, r.top(), r.bottom() - 1);
    for x in l + 1..rt {
        buf[(x, top)].set_char('─').set_style(line);
        buf[(x, bot)].set_char('─').set_style(line);
    }
    for y in top + 1..bot {
        buf[(l, y)].set_char('│').set_style(line);
        buf[(rt, y)].set_char('│').set_style(line);
    }
    buf[(l, top)].set_char('┏').set_style(acc);
    buf[(rt, top)].set_char('┐').set_style(line);
    buf[(l, bot)].set_char('└').set_style(line);
    buf[(rt, bot)].set_char('┛').set_style(acc);
    for i in 1..4u16 {
        if rt > l + 8 {
            buf[(rt - i, bot)].set_char('━').set_style(acc);
        }
    }
    buf[(l, top + 1)].set_char('┃').set_style(acc);
    let mut x = put(buf, l + 1, top, rt, "━", acc);
    x = put(buf, x, top, rt, &format!(" {title} "), t::chip(accent));
    put(buf, x, top, rt, "◤", acc);
    let mut rx = rt - 1;
    for (s, st) in right.iter().rev() {
        let w = s.chars().count() as u16;
        if rx < x + w + 4 {
            break;
        }
        rx = put_r(buf, rx, top, s, *st);
        rx = rx.saturating_sub(1);
        put(buf, rx, top, rx + 1, " ", line);
    }
    Rect::new(l + 1, top + 1, r.width - 2, r.height - 2)
}

fn hash_of(v: impl Hash) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    v.hash(&mut h);
    h.finish()
}

// ---------------------------------------------------------------- frame

pub fn draw(app: &mut App, buf: &mut Buffer) {
    app.hits.clear();
    app.chart_rects.clear();
    app.img_reqs.clear();
    app.frame += 1;
    app.sync_series();
    let area = buf.area;
    fill(buf, area, t::BG);
    if area.width < 60 || area.height < 16 {
        put(buf, 1, 1, area.right(), "mon needs at least 60x16 — enlarge the window", t::s(t::MAGENTA));
        return;
    }
    header(app, buf, hrect(0, 0, area.width));
    rangebar(app, buf, hrect(0, 1, area.width));
    let body = Rect::new(0, 2, area.width, area.height - 3);
    match app.tab {
        Tab::Overview => overview(app, buf, body),
        Tab::Cpu => cpu_tab(app, buf, body),
        Tab::Mem => mem_tab(app, buf, body),
        Tab::Disk => disk_tab(app, buf, body),
        Tab::Net => net_tab(app, buf, body),
        Tab::Procs => proc_tab(app, buf, body),
        Tab::Records => records_tab(app, buf, body),
    }
    footer(app, buf, hrect(0, area.height - 1, area.width));
    if app.modal.is_some() {
        modal(app, buf, area);
    }
}

fn header(app: &mut App, buf: &mut Buffer, r: Rect) {
    let logo = " ◢◤ MON//2077 ";
    let n = logo.chars().count();
    let el = app.started.elapsed().as_millis() as u64;
    let glitch = (el / 150) % 40 == 0;
    let mut x = r.x;
    for (i, ch) in logo.chars().enumerate() {
        let c = t::MAGENTA.mix(t::CYAN, i as f32 / n as f32);
        let ch = if glitch && i % 3 == (el / 50 % 3) as usize && ch.is_alphanumeric() {
            ['▓', '▒', '░', '#', '/'][(i + el as usize / 30) % 5]
        } else {
            ch
        };
        buf[(x, r.y)].set_char(ch).set_style(t::bold(t::s(c)));
        x += 1;
    }
    x += 1;
    for (i, (tab, label)) in TABS.iter().enumerate() {
        let txt = format!(" {} {} ", i + 1, label);
        let w = txt.chars().count() as u16;
        if x + w + 1 >= r.right() {
            break;
        }
        let start = x;
        if *tab == app.tab {
            x = put(buf, x, r.y, r.right(), &txt, t::chip(t::YELLOW));
            x = put(buf, x, r.y, r.right(), "◤", t::s(t::YELLOW));
        } else {
            x = put(buf, x, r.y, r.right(), &format!(" {}", i + 1), t::s(t::MAGENTA));
            x = put(buf, x, r.y, r.right(), &format!(" {} ", label), t::s(t::MUTED));
            x += 1;
        }
        app.hits.push((Rect::new(start, r.y, x - start, 1), Hit::Tab(*tab)));
    }
    let s = &app.cur;
    let right = format!(
        "{} ▸ {}c ▸ {} ▸ up {} ▸ {} ",
        crate::util::hostname(),
        s.cores.len(),
        fmt_bytes(s.mem_total as f64),
        fmt_dur(s.uptime as i64),
        fmt_ts(now(), false)
    );
    if x + right.chars().count() as u16 + 2 < r.right() {
        put_r(buf, r.right(), r.y, &right, t::s(t::MUTED));
    }
}

fn rangebar(app: &mut App, buf: &mut Buffer, r: Rect) {
    fill(buf, r, t::PANEL);
    let st = t::sp(t::MUTED);
    let mut x = put(buf, r.x + 1, r.y, r.right(), "TIMEFRAME ", st);
    for (i, rg) in RANGES.iter().enumerate() {
        let txt = format!(" {} ", rg.label);
        let s0 = x;
        x = if i == app.range {
            put(buf, x, r.y, r.right(), &txt, t::chip(t::CYAN))
        } else {
            put(buf, x, r.y, r.right(), &txt, t::sp(t::TEXT))
        };
        app.hits.push((Rect::new(s0, r.y, x - s0, 1), Hit::Range(i)));
    }
    x += 2;
    let s0 = x;
    x = put(buf, x, r.y, r.right(), " ◀ ", t::sp(t::CYAN));
    app.hits.push((Rect::new(s0, r.y, 3, 1), Hit::PanBack));
    let s1 = x;
    if app.pan == 0 {
        let blink = (app.started.elapsed().as_millis() / 600) % 2 == 0;
        x = put(buf, x, r.y, r.right(), if blink { "●" } else { "○" }, t::sp(t::GREEN));
        x = put(buf, x, r.y, r.right(), " LIVE ", t::bold(t::sp(t::GREEN)));
    } else {
        x = put(buf, x, r.y, r.right(), &format!(" -{} ", fmt_dur(app.pan)), t::bold(t::sp(t::ORANGE)));
        x = put(buf, x, r.y, r.right(), "⇥LIVE ", t::sp(t::MUTED));
    }
    app.hits.push((Rect::new(s1, r.y, x - s1, 1), Hit::Live));
    let s2 = x;
    x = put(buf, x, r.y, r.right(), " ▶ ", t::sp(t::CYAN));
    app.hits.push((Rect::new(s2, r.y, 3, 1), Hit::PanFwd));
    let s3 = x + 1;
    x = put(
        buf,
        x + 1,
        r.y,
        r.right(),
        if app.fixed_scale { "Y:FIXED" } else { "Y:AUTO" },
        t::sp(t::MUTED),
    );
    app.hits.push((Rect::new(s3, r.y, x - s3, 1), Hit::Scale));

    // right side: logger + gfx state
    let mut rx = r.right() - 1;
    let gfx = if app.gfx.kitty { "GFX:KITTY" } else { "GFX:TEXT" };
    rx = put_r(buf, rx, r.y, gfx, t::sp(if app.gfx.kitty { t::PURPLE } else { t::MUTED }));
    app.hits.push((Rect::new(rx, r.y, gfx.len() as u16, 1), Hit::Gfx));
    rx = rx.saturating_sub(2);
    if app.logger_online() {
        let txt = format!("REC ▸ {}", fmt_bytes(app.db_size as f64));
        rx = put_r(buf, rx, r.y, &txt, t::sp(t::TEXT));
        let blink = (app.started.elapsed().as_millis() / 500) % 2 == 0;
        rx = put_r(buf, rx.saturating_sub(1), r.y, "●", t::sp(if blink { t::RED } else { t::FAINT }));
    } else {
        let txt = "○ LOGGER OFFLINE ▸ [I]NSTALL";
        rx = put_r(buf, rx, r.y, txt, t::bold(t::sp(t::ORANGE)));
        app.hits.push((Rect::new(rx, r.y, txt.chars().count() as u16, 1), Hit::Install));
    }
    let _ = (rx, x);
}

fn footer(app: &mut App, buf: &mut Buffer, r: Rect) {
    if let Some((msg, at, c)) = &app.toast {
        if at.elapsed().as_secs() < 4 {
            put(buf, r.x + 1, r.y, r.right(), &format!("▶ {msg}"), t::bold(t::s(*c)));
            return;
        }
    }
    if let Some(ts) = app.hover_ts {
        let txt = match chart_point(app, ts) {
            Some(p) => format!(
                "◆ {}  ·  top cpu {} ({:.0}%)  ·  top mem {} ({})  ·  drag to pan · wheel to zoom",
                fmt_ts(p.ts, true),
                p.top_cpu,
                p.top_cpu_v,
                p.top_mem,
                fmt_bytes(p.top_mem_v)
            ),
            None => format!("◆ {}  ·  no data", fmt_ts(ts, true)),
        };
        put(buf, r.x + 1, r.y, r.right(), &txt, t::s(t::YELLOW));
        return;
    }
    let keys: &[(&str, &str)] = match app.tab {
        Tab::Procs => &[("↑↓", "select"), ("/", "filter"), ("g", "group"), ("c m p n w a", "sort"), ("K", "term"), ("X", "kill -9"), ("?", "help"), ("q", "quit")],
        Tab::Disk => &[("↑↓", "select"), ("⏎", "open"), ("⌫", "up"), ("m", "mount"), ("R", "rescan"), ("?", "help"), ("q", "quit")],
        _ => &[("1-7", "tabs"), ("[ ]", "zoom"), ("← →", "pan"), ("L", "live"), ("y", "scale"), ("G", "gfx"), ("?", "help"), ("q", "quit")],
    };
    let mut x = r.x + 1;
    for (k, v) in keys {
        let s0 = x;
        x = put(buf, x, r.y, r.right(), k, t::bold(t::s(t::CYAN)));
        x = put(buf, x + 1, r.y, r.right(), v, t::s(t::MUTED));
        if *k == "?" {
            app.hits.push((Rect::new(s0, r.y, x - s0, 1), Hit::Help));
        }
        x += 2;
    }
    let deco = "▚▞▚▞ SYS//OK";
    put_r(buf, r.right() - 1, r.y, deco, t::s(t::FAINT));
}

fn chart_point(app: &App, ts: i64) -> Option<crate::store::Point> {
    app.series.near(ts).cloned()
}

// ---------------------------------------------------------------- chart panel

fn axis_label(unit: m::Unit, v: f64, ymin: f64, ymax: f64) -> String {
    let step = ((ymax - ymin) / 4.0).abs().max(1e-12);
    match unit {
        m::Unit::Rate | m::Unit::Bytes => {
            let mut div = 1.0;
            let mut i = 0;
            let units = ["B", "K", "M", "G", "T", "P"];
            while ymax.abs() / div >= 1024.0 && i < 5 {
                div *= 1024.0;
                i += 1;
            }
            let dec = ((-(step / div).log10()).ceil().max(0.0) as usize).min(3);
            let dec = if i == 0 { 0 } else { dec.max(if ymax / div < 10.0 { 1 } else { 0 }) };
            format!("{:.*}{}", dec, v / div, units[i])
        }
        m::Unit::Pct | m::Unit::Num => {
            let dec = ((-step.log10()).ceil().max(0.0) as usize).min(2);
            let suf = if unit == m::Unit::Pct { "%" } else { "" };
            format!("{:.*}{suf}", dec, v)
        }
    }
}

struct ChartCfg {
    key: &'static str,
    title: &'static str,
    accent: Rgb,
    layers: Vec<(Layer, &'static str)>,
    stack: bool,
    stat: Option<usize>,
    nav: Option<Tab>,
    fixed: Option<f64>,
    zoom_y: bool,
    headline: Option<String>,
}

fn layer(metric: usize, color: Rgb, name: &'static str) -> (Layer, &'static str) {
    (Layer { metric, color, neg: false }, name)
}

fn layer_neg(metric: usize, color: Rgb, name: &'static str) -> (Layer, &'static str) {
    (Layer { metric, color, neg: true }, name)
}

fn chart_panel(app: &mut App, buf: &mut Buffer, r: Rect, cfg: ChartCfg) {
    let (t0, t1) = app.window();
    let hover = app.hover_ts.filter(|ts| *ts >= t0 && *ts <= t1);
    let series = app.series.clone();
    let mut spec = ChartSpec {
        layers: cfg.layers.iter().map(|l| l.0.clone()).collect(),
        stack: cfg.stack,
        series: series.clone(),
        t0,
        t1,
        cursor: hover,
        ymin: 0.0,
        ymax: 1.0,
        live: app.pan == 0,
    };
    let (a, b) = (series.pts.partition_point(|p| p.ts < t0), series.pts.partition_point(|p| p.ts <= t1));
    let in_win = &series.pts[a..b.max(a)];
    // y range and the idle stats text only change with the data or the window
    let fixed = if app.fixed_scale { cfg.fixed } else { None };
    let layers: Vec<(usize, bool)> = cfg.layers.iter().map(|l| (l.0.metric, l.0.neg)).collect();
    let memo = hash_of((series.version, t0, t1, fixed.map(f64::to_bits), cfg.zoom_y, cfg.stack, cfg.stat, layers));
    let (ymin, ymax, idle_right) = match app.chart_memo.get(cfg.key) {
        Some((k, v)) if *k == memo => v.clone(),
        _ => {
            spec.auto_ymax(fixed);
            if cfg.zoom_y {
                let mi = cfg.layers[0].0.metric;
                let lo = in_win.iter().map(|p| p.avg[mi]).fold(f64::MAX, f64::min);
                let hi = in_win.iter().map(|p| p.max[mi]).fold(f64::MIN, f64::max);
                if lo <= hi {
                    let pad = ((hi - lo) * 0.15).max(hi.abs() * 0.0005).max(1.0);
                    spec.ymin = (lo - pad).max(0.0);
                    spec.ymax = hi + pad;
                }
            }
            let right = if let Some(mi) = cfg.stat {
                let avg = in_win.iter().map(|p| p.avg[mi]).sum::<f64>() / in_win.len().max(1) as f64;
                let pk = in_win.iter().max_by(|a, b| a.max[mi].total_cmp(&b.max[mi]));
                match pk {
                    Some(p) => format!(
                        "avg {} ▸ peak {} @{} ",
                        fmt_m(mi, avg),
                        fmt_m(mi, p.max[mi]),
                        fmt_ts_short(p.ts, t1 - t0)
                    ),
                    None => "no data ".into(),
                }
            } else {
                let parts: Vec<String> = cfg
                    .layers
                    .iter()
                    .map(|(l, _)| {
                        let pk = in_win.iter().map(|p| p.max[l.metric]).fold(0.0, f64::max);
                        format!("{}{}", if l.neg { "▼" } else { "▲" }, fmt_m(l.metric, pk))
                    })
                    .collect();
                format!("peak {} ", parts.join(" "))
            };
            let v = (spec.ymin, spec.ymax, right);
            app.chart_memo.insert(cfg.key, (memo, v.clone()));
            v
        }
    };
    spec.ymin = ymin;
    spec.ymax = ymax;

    let hover_pt = hover.and_then(|ts| spec.value_at(ts).cloned());
    let headline = match (&hover_pt, &cfg.headline) {
        (Some(p), _) => {
            if spec.stack || cfg.layers.len() == 1 {
                let mi = cfg.stat.unwrap_or(cfg.layers[0].0.metric);
                fmt_m(mi, p.avg[mi])
            } else {
                cfg.layers.iter().map(|(l, _)| fmt_m(l.metric, p.avg[l.metric])).collect::<Vec<_>>().join(" ")
            }
        }
        (None, Some(h)) => h.clone(),
        (None, None) => {
            let mi = cfg.stat.unwrap_or(cfg.layers[0].0.metric);
            let v = if app.pan == 0 {
                app.cur.vals[mi]
            } else {
                in_win.last().map(|p| p.avg[mi]).unwrap_or(0.0)
            };
            fmt_m(mi, v)
        }
    };
    let hl_color = if hover_pt.is_some() { t::YELLOW } else { cfg.accent };
    let inner = panel(buf, r, cfg.title, cfg.accent, &[(headline, t::bold(t::sp(hl_color)))]);
    if let Some(tab) = cfg.nav {
        app.hits.push((r, Hit::Chart(tab)));
    }
    if inner.width < 12 || inner.height < 3 {
        return;
    }
    // stats line
    let mut x = inner.x + 1;
    for (l, name) in &cfg.layers {
        let v = match &hover_pt {
            Some(p) => p.avg[l.metric],
            None if app.pan == 0 => app.cur.vals[l.metric],
            None => in_win.last().map(|p| p.avg[l.metric]).unwrap_or(0.0),
        };
        let arrow = if cfg.layers.iter().any(|l| l.0.neg) { if l.neg { "▼" } else { "▲" } } else { "■" };
        x = put(buf, x, inner.y, inner.right(), arrow, t::sp(l.color));
        x = put(buf, x + 1, inner.y, inner.right(), name, t::sp(t::MUTED));
        x = put(buf, x + 1, inner.y, inner.right(), &fmt_m(l.metric, v), t::bold(t::sp(t::TEXT)));
        x += 2;
    }
    let right = if let Some(p) = &hover_pt {
        format!("◆ {} ", fmt_ts(p.ts, app.span() > 86400))
    } else {
        idle_right
    };
    if x + right.chars().count() as u16 + 1 < inner.right() {
        put_r(buf, inner.right(), inner.y, &right, t::sp(if hover_pt.is_some() { t::YELLOW } else { t::MUTED }));
    }

    // gutter + plot + axis
    let unit = METRICS[cfg.layers[0].0.metric].unit;
    let mirror = spec.layers.iter().any(|l| l.neg);
    let (ymin, ymax) = (spec.ymin, spec.ymax);
    let lab = move |v: f64| -> String { axis_label(unit, v, ymin, ymax) };
    let gutter = ([ymin, ymax, (ymin + ymax) / 2.0].iter().map(|v| lab(*v).chars().count()).max().unwrap_or(5) as u16 + 2).max(6);
    if inner.width <= gutter + 4 {
        return;
    }
    let plot = Rect::new(inner.x + gutter, inner.y + 1, inner.width - gutter, inner.height.saturating_sub(2));
    if plot.height == 0 || plot.width < 4 {
        return;
    }
    let gst = t::sp(t::FAINT);
    put_r(buf, plot.x - 1, plot.y, &lab(spec.ymax), gst);
    if plot.height >= 3 {
        let mid = if mirror { "0".to_string() } else { lab((spec.ymin + spec.ymax) / 2.0) };
        put_r(buf, plot.x - 1, plot.y + plot.height / 2, &mid, gst);
    }
    if plot.height >= 2 {
        let bot = if mirror { lab(spec.ymax) } else { lab(spec.ymin) };
        put_r(buf, plot.x - 1, plot.bottom() - 1, &bot, gst);
    }
    let ay = plot.bottom();
    let span = t1 - t0;
    let mut last_end = plot.x;
    for tk in chart::time_ticks(t0, t1, (plot.width / 12).max(2) as usize) {
        let label = fmt_ts_short(tk, span);
        let cx = plot.x as f64 + (tk - t0) as f64 / span.max(1) as f64 * plot.width as f64;
        let lx = (cx as i64 - label.len() as i64 / 2).max(plot.x as i64) as u16;
        if lx < last_end + 1 || lx + label.len() as u16 > plot.right() {
            continue;
        }
        put(buf, cx as u16, ay, plot.right(), "", gst);
        last_end = put(buf, lx, ay, plot.right(), &label, gst);
    }
    if app.pan == 0 {
        put_r(buf, plot.right(), ay, "now", t::sp(t::GREEN));
    }

    app.chart_rects.push((plot, t0, t1));
    if app.gfx.kitty {
        let (pw, ph) = (plot.width as u32 * app.gfx.cell.0, plot.height as u32 * app.gfx.cell.1);
        let hash = spec.key(pw, ph);
        app.img_reqs.push(ImgReq { key: cfg.key.to_string(), rect: plot, hash, img: Img::Chart(spec) });
    } else {
        chart::render_text(&spec, buf, plot);
    }
}

fn heat_panel(app: &mut App, buf: &mut Buffer, r: Rect, key: &'static str, secs: usize) {
    let n = app.cur.cores.len();
    let avail = app.cores.len().min(secs);
    let inner = panel(
        buf,
        r,
        "CORE HEATMAP",
        t::CYAN,
        &[(
            if avail < secs {
                format!("{n} THREADS ▸ warming up {avail}/{secs}s")
            } else {
                format!("{n} THREADS ▸ last {}", fmt_dur(secs as i64))
            },
            t::sp(t::MUTED),
        )],
    );
    if inner.width < 10 || inner.height < 3 {
        return;
    }
    let gutter = 4u16;
    let plot = Rect::new(inner.x + gutter, inner.y, inner.width - gutter, inner.height - 1);
    let rows_n = plot.height as usize;
    for lab in [0usize, n / 4, n / 2, 3 * n / 4, n.saturating_sub(1)] {
        let y = plot.y + (lab * rows_n / n.max(1)) as u16;
        if y < plot.bottom() {
            put_r(buf, plot.x - 1, y, &lab.to_string(), t::sp(t::FAINT));
        }
    }
    // legend row
    let ly = inner.bottom() - 1;
    let mut x = put(buf, plot.x, ly, inner.right(), "0% ", t::sp(t::FAINT));
    for i in 0..16 {
        buf[(x, ly)].set_char('█').set_fg(t::heat(i as f64 / 15.0).c());
        x += 1;
    }
    x = put(buf, x, ly, inner.right(), " 100%", t::sp(t::FAINT));
    let avg = app.cur.vals[m::CPU];
    let hot = app.cur.cores.iter().filter(|&&c| c > 80.0).count();
    let txt = format!("avg {avg:.1}% ▸ {hot} hot ▸ busiest {:.0}%", app.cur.cores.iter().cloned().fold(0.0, f64::max));
    if x + 2 + txt.len() as u16 <= inner.right() {
        put_r(buf, inner.right(), ly, &txt, t::sp(t::MUTED));
    }
    let memo = hash_of((app.seq, secs, n));
    let rows = match app.heat_memo.get(key) {
        Some((k, rows)) if *k == memo => rows.clone(),
        _ => {
            let start = app.cores.len() - avail;
            let mut rows: Vec<Vec<f32>> = app.cores.iter().skip(start).cloned().collect();
            // pad on the left so time flows right-to-left at a fixed rate
            if rows.len() < secs {
                let pad = vec![vec![0.0f32; n]; secs - rows.len()];
                rows = pad.into_iter().chain(rows).collect();
            }
            let rows = Arc::new(rows);
            app.heat_memo.insert(key, (memo, rows.clone()));
            rows
        }
    };
    if app.gfx.kitty {
        let hash = hash_of((key, app.live.back().map(|p| p.ts), plot, secs, app.cores.len()));
        app.img_reqs.push(ImgReq { key: key.to_string(), rect: plot, hash, img: Img::Heat { rows, ncores: n } });
    } else {
        chart::render_heat_text(&rows, n, buf, plot);
    }
}

fn cores_now(app: &App, buf: &mut Buffer, r: Rect) {
    let inner = panel(buf, r, "PER-CORE NOW", t::GREEN, &[]);
    let n = app.cur.cores.len();
    if inner.width < 4 || inner.height < 1 || n == 0 {
        return;
    }
    let per_row = (inner.width as usize).min(n);
    let lines = n.div_ceil(per_row);
    let h_each = (inner.height as usize / lines).max(1);
    for (i, &v) in app.cur.cores.iter().enumerate() {
        let row = i / per_row;
        let col = i % per_row;
        if row >= lines || (row + 1) * h_each > inner.height as usize {
            break;
        }
        let x = inner.x + (col * inner.width as usize / per_row) as u16;
        let e = (v / 100.0 * h_each as f64 * 8.0).round() as usize;
        for k in 0..h_each {
            let f = e.saturating_sub(k * 8).min(8);
            let y = inner.y + ((row + 1) * h_each - 1 - k) as u16;
            let cell = &mut buf[(x, y)];
            if f > 0 {
                cell.set_char(UP8[f]).set_fg(t::heat(v / 100.0).c());
            } else if k == 0 {
                cell.set_char('▁').set_fg(t::GRID.c());
            }
        }
    }
}

// ---------------------------------------------------------------- tabs

fn split(r: Rect, dir: Direction, c: &[Constraint]) -> Vec<Rect> {
    Layout::default().direction(dir).constraints(c.to_vec()).split(r).to_vec()
}

fn cpu_cfg(nav: Option<Tab>) -> ChartCfg {
    ChartCfg {
        key: "cpu",
        title: "CPU",
        accent: t::CYAN,
        layers: vec![
            layer(m::CPU_USER, t::CYAN, "user"),
            layer(m::CPU_SYS, t::MAGENTA, "sys"),
            layer(m::CPU_IOWAIT, t::ORANGE, "iowait"),
        ],
        stack: true,
        stat: Some(m::CPU),
        nav,
        fixed: Some(100.0),
        zoom_y: false,
        headline: None,
    }
}

fn mem_cfg(app: &App, nav: Option<Tab>, stacked: bool) -> ChartCfg {
    let total = app.cur.mem_total as f64;
    let mut layers = vec![layer(m::MEM_USED, t::MAGENTA, "used")];
    if stacked {
        layers.push(layer(m::MEM_CACHE, t::PURPLE, "cache"));
    }
    ChartCfg {
        key: if stacked { "mem_stack" } else { "mem" },
        title: "MEMORY",
        accent: t::MAGENTA,
        layers,
        stack: stacked,
        stat: Some(m::MEM_USED),
        nav,
        fixed: Some(total),
        zoom_y: false,
        headline: Some(format!(
            "{} / {}",
            fmt_bytes(app.cur.vals[m::MEM_USED]),
            fmt_bytes(total)
        )),
    }
}

fn disk_io_cfg(nav: Option<Tab>) -> ChartCfg {
    ChartCfg {
        key: "diskio",
        title: "DISK I/O",
        accent: t::GREEN,
        layers: vec![layer(m::DISK_READ, t::GREEN, "read"), layer_neg(m::DISK_WRITE, t::ORANGE, "write")],
        stack: false,
        stat: None,
        nav,
        fixed: None,
        zoom_y: false,
        headline: None,
    }
}

fn net_cfg(nav: Option<Tab>) -> ChartCfg {
    ChartCfg {
        key: "net",
        title: "NETWORK",
        accent: t::BLUE,
        layers: vec![layer(m::NET_RX, t::CYAN, "down"), layer_neg(m::NET_TX, t::MAGENTA, "up")],
        stack: false,
        stat: None,
        nav,
        fixed: None,
        zoom_y: false,
        headline: None,
    }
}

fn overview(app: &mut App, buf: &mut Buffer, body: Rect) {
    let rows = split(body, Direction::Vertical, &[Constraint::Percentage(38), Constraint::Percentage(30), Constraint::Min(8)]);
    let top = split(rows[0], Direction::Horizontal, &[Constraint::Percentage(50), Constraint::Percentage(50)]);
    let mid = split(rows[1], Direction::Horizontal, &[Constraint::Percentage(50), Constraint::Percentage(50)]);
    let bot = split(rows[2], Direction::Horizontal, &[Constraint::Percentage(36), Constraint::Percentage(36), Constraint::Percentage(28)]);
    chart_panel(app, buf, top[0], cpu_cfg(Some(Tab::Cpu)));
    let mc = mem_cfg(app, Some(Tab::Mem), false);
    chart_panel(app, buf, top[1], mc);
    chart_panel(app, buf, mid[0], disk_io_cfg(Some(Tab::Disk)));
    chart_panel(app, buf, mid[1], net_cfg(Some(Tab::Net)));
    heat_panel(app, buf, bot[0], "ov_heat", 180);
    app.hits.push((bot[0], Hit::Chart(Tab::Cpu)));
    top_groups_panel(app, buf, bot[1], "TOP PROCESSES", true, Some(Tab::Procs));
    storage_panel(app, buf, bot[2]);
}

fn top_groups_panel(app: &mut App, buf: &mut Buffer, r: Rect, title: &str, by_cpu: bool, nav: Option<Tab>) {
    let inner = panel(
        buf,
        r,
        title,
        t::YELLOW,
        &[(format!("{} procs", app.cur.procs.len()), t::sp(t::MUTED))],
    );
    if let Some(tab) = nav {
        app.hits.push((r, Hit::Chart(tab)));
    }
    if inner.height < 2 {
        return;
    }
    let groups = if by_cpu { &app.groups_cpu } else { &app.groups_mem };
    let w = inner.width;
    let name_w = (w as usize).saturating_sub(30).clamp(6, 24) as u16;
    let bar_w = w.saturating_sub(name_w + 22).max(4);
    put(buf, inner.x + 1, inner.y, inner.right(), &format!("{:<nw$} {:>6} {:>8}", "NAME", "CPU", "MEM", nw = name_w as usize), t::sp(t::FAINT));
    let maxc = groups.iter().map(|g| g.cpu).fold(1.0, f64::max);
    let maxm = groups.iter().map(|g| g.rss).max().unwrap_or(1).max(1) as f64;
    for (i, g) in groups.iter().take(inner.height as usize - 1).enumerate() {
        let y = inner.y + 1 + i as u16;
        let name = truncate(&format!("{}{}", g.name, if g.count > 1 { format!(" ×{}", g.count) } else { String::new() }), name_w as usize);
        let c = t::PALETTE[i % t::PALETTE.len()];
        let x = put(buf, inner.x + 1, y, inner.right(), &format!("{:<nw$}", name, nw = name_w as usize), t::sp(t::TEXT));
        let x = put(buf, x + 1, y, inner.right(), &format!("{:>5.0}%", g.cpu), t::bold(t::sp(t::level(g.cpu / app.cur.cores.len().max(1) as f64))));
        let x = put(buf, x + 1, y, inner.right(), &format!("{:>8}", fmt_bytes(g.rss as f64)), t::sp(t::MUTED));
        let v = if by_cpu { g.cpu / maxc } else { g.rss as f64 / maxm };
        if x + 1 + bar_w <= inner.right() {
            gbar(buf, x + 1, y, bar_w, v.max(0.0), c.mix(t::BG, 0.4), c, t::PANEL);
        }
    }
}

fn storage_panel(app: &mut App, buf: &mut Buffer, r: Rect) {
    let inner = panel(buf, r, "STORAGE", t::YELLOW, &[]);
    app.hits.push((r, Hit::Chart(Tab::Disk)));
    if inner.height < 2 {
        return;
    }
    let mut y = inner.y;
    for f in &app.cur.fs {
        if y + 1 >= inner.bottom() {
            break;
        }
        let pct = f.used as f64 / (f.used + f.avail).max(1) as f64;
        let x = put(buf, inner.x + 1, y, inner.right(), &truncate(&f.mount, 12), t::bold(t::sp(t::TEXT)));
        put(buf, x + 1, y, inner.right(), &f.fstype, t::sp(t::FAINT));
        put_r(buf, inner.right() - 1, y, &format!("{} / {}", fmt_bytes(f.used as f64), fmt_bytes(f.total as f64)), t::sp(t::MUTED));
        gbar(buf, inner.x + 1, y + 1, inner.width.saturating_sub(9), pct, t::CYAN, t::level(pct * 100.0), t::PANEL);
        put_r(buf, inner.right() - 1, y + 1, &format!("{:.1}%", pct * 100.0), t::bold(t::sp(t::level(pct * 100.0))));
        y += 2;
    }
    // vitals
    let s = &app.cur;
    let lines = [
        ("LOAD", format!("{:.2} {:.2} {:.2}", s.load[0], s.load[1], s.load[2]), t::YELLOW),
        ("PSI", format!("cpu {:.1} mem {:.1} io {:.1}", s.vals[m::PSI_CPU], s.vals[m::PSI_MEM], s.vals[m::PSI_IO]), t::RED),
        ("SWAP", if s.swap_total == 0 { "none".into() } else { format!("{} / {}", fmt_bytes(s.vals[m::SWAP_USED]), fmt_bytes(s.swap_total as f64)) }, t::PURPLE),
        ("TASKS", format!("{} procs ▸ {} threads", s.procs.len(), s.threads), t::GREEN),
    ];
    y += 1;
    for (k, v, c) in lines {
        if y >= inner.bottom() {
            break;
        }
        let x = put(buf, inner.x + 1, y, inner.right(), &format!("{k:<6}"), t::bold(t::sp(c)));
        put(buf, x, y, inner.right(), &v, t::sp(t::TEXT));
        y += 1;
    }
}

fn cpu_tab(app: &mut App, buf: &mut Buffer, body: Rect) {
    let rows = split(body, Direction::Vertical, &[Constraint::Percentage(50), Constraint::Percentage(50)]);
    chart_panel(app, buf, rows[0], cpu_cfg(None));
    let bot = split(rows[1], Direction::Horizontal, &[Constraint::Percentage(58), Constraint::Percentage(42)]);
    let left = split(bot[0], Direction::Vertical, &[Constraint::Min(6), Constraint::Length(6)]);
    heat_panel(app, buf, left[0], "cpu_heat", 300);
    cores_now(app, buf, left[1]);
    let right = split(bot[1], Direction::Vertical, &[Constraint::Percentage(50), Constraint::Percentage(50)]);
    chart_panel(
        app,
        buf,
        right[0],
        ChartCfg {
            key: "load",
            title: "LOAD AVG",
            accent: t::YELLOW,
            layers: vec![layer(m::LOAD1, t::YELLOW, "1m")],
            stack: false,
            stat: Some(m::LOAD1),
            nav: None,
            fixed: Some(app.cur.cores.len() as f64),
            zoom_y: false,
            headline: Some(format!("{:.2} {:.2} {:.2}", app.cur.load[0], app.cur.load[1], app.cur.load[2])),
        },
    );
    top_groups_panel(app, buf, right[1], "TOP CPU", true, None);
}

fn mem_tab(app: &mut App, buf: &mut Buffer, body: Rect) {
    let rows = split(body, Direction::Vertical, &[Constraint::Percentage(50), Constraint::Percentage(50)]);
    let mc = mem_cfg(app, None, true);
    chart_panel(app, buf, rows[0], mc);
    let bot = split(rows[1], Direction::Horizontal, &[Constraint::Percentage(38), Constraint::Percentage(62)]);
    let left = split(bot[0], Direction::Vertical, &[Constraint::Length(11), Constraint::Min(4)]);
    mem_composition(app, buf, left[0]);
    chart_panel(
        app,
        buf,
        left[1],
        ChartCfg {
            key: "psi_mem",
            title: "PRESSURE",
            accent: t::RED,
            layers: vec![
                layer(m::PSI_MEM, t::MAGENTA, "mem"),
                layer(m::PSI_IO, t::ORANGE, "io"),
                layer(m::PSI_CPU, t::CYAN, "cpu"),
            ],
            stack: false,
            stat: None,
            nav: None,
            fixed: Some(100.0),
            zoom_y: false,
            headline: None,
        },
    );
    mem_treemap(app, buf, bot[1]);
}

fn mem_composition(app: &App, buf: &mut Buffer, r: Rect) {
    let s = &app.cur;
    let total = s.mem_total as f64;
    let used = s.vals[m::MEM_USED];
    let cache = s.vals[m::MEM_CACHE].min(total - used).max(0.0);
    let free = (total - used - cache).max(0.0);
    let inner = panel(buf, r, "COMPOSITION", t::PURPLE, &[(format!("{:.1}% used", used / total.max(1.0) * 100.0), t::bold(t::sp(t::MAGENTA)))]);
    if inner.height < 3 || inner.width < 10 {
        return;
    }
    let w = inner.width - 2;
    let x0 = inner.x + 1;
    let segs = [(used, t::MAGENTA), (cache, t::PURPLE), (free, t::GRID)];
    for row in 0..2u16 {
        let mut acc = 0.0;
        for x in 0..w {
            let pos = (x as f64 + 0.5) / w as f64 * total;
            let mut c = t::GRID;
            let mut a = 0.0;
            for (v, col) in segs {
                if pos >= a && pos < a + v {
                    c = col;
                }
                a += v;
            }
            acc += 1.0;
            buf[(x0 + x, inner.y + row)].set_char(if row == 0 { '▆' } else { '█' }).set_fg(c.c()).set_bg(t::PANEL.c());
        }
        let _ = acc;
    }
    let items = [
        ("used", used, t::MAGENTA),
        ("cache", s.vals[m::MEM_CACHE], t::PURPLE),
        ("available", s.mem_avail as f64, t::GREEN),
        ("free", s.mem_free as f64, t::MUTED),
        ("shared", s.mem_shmem as f64, t::BLUE),
        ("swap", s.vals[m::SWAP_USED], t::ORANGE),
    ];
    for (i, (k, v, c)) in items.iter().enumerate() {
        let y = inner.y + 3 + (i / 2) as u16;
        let x = x0 + (i % 2) as u16 * (w / 2);
        if y >= inner.bottom() {
            break;
        }
        let nx = put(buf, x, y, inner.right(), "■ ", t::sp(*c));
        let nx = put(buf, nx, y, inner.right(), &format!("{k:<10}"), t::sp(t::MUTED));
        put(buf, nx, y, inner.right(), &fmt_bytes(*v), t::bold(t::sp(t::TEXT)));
    }
    let y = inner.y + 6;
    if y < inner.bottom() {
        let peak = app.records.get("mem_used").map(|r| format!("all-time peak {} ▸ {}", fmt_bytes(r.value), fmt_ago(r.ts)));
        put(buf, x0, y, inner.right(), &peak.unwrap_or_else(|| "all-time peak: (logger has no data yet)".into()), t::sp(t::YELLOW));
    }
}

fn squarify(vals: &[f64], x: f64, y: f64, w: f64, h: f64) -> Vec<(f64, f64, f64, f64)> {
    let total: f64 = vals.iter().sum();
    let mut out = Vec::with_capacity(vals.len());
    if total <= 0.0 || w <= 0.0 || h <= 0.0 {
        return vals.iter().map(|_| (x, y, 0.0, 0.0)).collect();
    }
    let areas: Vec<f64> = vals.iter().map(|v| v / total * w * h).collect();
    let (mut x, mut y, mut w, mut h) = (x, y, w, h);
    let mut i = 0;
    while i < areas.len() {
        let short = w.min(h).max(1e-9);
        let worst = |row: &[f64]| {
            let s: f64 = row.iter().sum();
            let mx = row.iter().cloned().fold(0.0, f64::max);
            let mn = row.iter().cloned().fold(f64::MAX, f64::min).max(1e-9);
            f64::max(short * short * mx / (s * s), s * s / (short * short * mn))
        };
        let mut j = i + 1;
        while j < areas.len() && worst(&areas[i..=j]) <= worst(&areas[i..j]) {
            j += 1;
        }
        let row = &areas[i..j];
        let s: f64 = row.iter().sum();
        if w >= h {
            let cw = s / h.max(1e-9);
            let mut yy = y;
            for a in row {
                let rh = a / cw.max(1e-9);
                out.push((x, yy, cw, rh));
                yy += rh;
            }
            x += cw;
            w -= cw;
        } else {
            let rh = s / w.max(1e-9);
            let mut xx = x;
            for a in row {
                let rw = a / rh.max(1e-9);
                out.push((xx, y, rw, rh));
                xx += rw;
            }
            y += rh;
            h -= rh;
        }
        i = j;
    }
    out
}

struct TmItem {
    label: String,
    sub: String,
    size: f64,
    color: Rgb,
    hit: Option<Hit>,
}

fn treemap(app: &mut App, buf: &mut Buffer, r: Rect, items: &[TmItem]) {
    if r.width < 4 || r.height < 2 || items.is_empty() {
        return;
    }
    // cells are ~2x taller than wide: lay out in a square-ish space
    let sizes: Vec<f64> = items.iter().map(|i| i.size.max(0.0)).collect();
    let rects = squarify(&sizes, 0.0, 0.0, r.width as f64, r.height as f64 * 2.0);
    for (it, (fx, fy, fw, fh)) in items.iter().zip(rects) {
        let x0 = r.x + fx.round() as u16;
        let x1 = r.x + (fx + fw).round() as u16;
        let y0 = r.y + (fy / 2.0).round() as u16;
        let y1 = r.y + ((fy + fh) / 2.0).round() as u16;
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let rect = Rect::new(x0, y0, x1 - x0, y1 - y0).intersection(r);
        let bg = it.color.mix(t::BG, 0.72);
        let edge = it.color.mix(t::BG, 0.35);
        for yy in rect.top()..rect.bottom() {
            for xx in rect.left()..rect.right() {
                let cell = &mut buf[(xx, yy)];
                cell.set_char(' ').set_bg(bg.c()).set_fg(t::TEXT.c());
                if xx == rect.right() - 1 && rect.width > 2 {
                    cell.set_char('▕').set_fg(t::BG.c());
                } else if yy == rect.bottom() - 1 && rect.height > 1 {
                    cell.set_char('▁').set_fg(t::BG.c());
                }
            }
        }
        buf[(rect.x, rect.y)].set_char('▘').set_fg(edge.mix(it.color, 0.6).c());
        let tw = rect.width.saturating_sub(2);
        if tw >= 2 {
            let st = Style::default().fg(it.color.c()).bg(bg.c()).add_modifier(Modifier::BOLD);
            put(buf, rect.x + 1, rect.y, rect.x + 1 + tw, &truncate(&it.label, tw as usize), st);
            if rect.height >= 3 {
                put(buf, rect.x + 1, rect.y + 1, rect.x + 1 + tw, &truncate(&it.sub, tw as usize), Style::default().fg(t::TEXT.c()).bg(bg.c()));
            }
        }
        if let Some(h) = &it.hit {
            app.hits.push((rect, h.clone()));
        }
    }
}

fn mem_treemap(app: &mut App, buf: &mut Buffer, r: Rect) {
    let groups = &app.groups_mem;
    let total_rss: u64 = groups.iter().map(|g| g.rss).sum();
    let inner = panel(
        buf,
        r,
        "MEMORY BY PROCESS",
        t::MAGENTA,
        &[(format!("RSS Σ {}", fmt_bytes(total_rss as f64)), t::sp(t::MUTED))],
    );
    let mut items: Vec<TmItem> = groups
        .iter()
        .take(24)
        .enumerate()
        .map(|(i, g)| TmItem {
            label: if g.count > 1 { format!("{} ×{}", g.name, g.count) } else { g.name.clone() },
            sub: fmt_bytes(g.rss as f64),
            size: g.rss as f64,
            color: t::PALETTE[i % t::PALETTE.len()],
            hit: Some(Hit::ProcJump(g.name.clone())),
        })
        .collect();
    let rest: u64 = groups.iter().skip(24).map(|g| g.rss).sum();
    if rest > 0 {
        items.push(TmItem {
            label: format!("{} others", groups.len() - 24),
            sub: fmt_bytes(rest as f64),
            size: rest as f64,
            color: t::MUTED,
            hit: None,
        });
    }
    treemap(app, buf, inner, &items);
}

fn net_tab(app: &mut App, buf: &mut Buffer, body: Rect) {
    let rows = split(body, Direction::Vertical, &[Constraint::Percentage(55), Constraint::Percentage(45)]);
    chart_panel(app, buf, rows[0], net_cfg(None));
    let bot = split(rows[1], Direction::Horizontal, &[Constraint::Percentage(62), Constraint::Percentage(38)]);
    let inner = panel(buf, bot[0], "INTERFACES", t::BLUE, &[]);
    if inner.height >= 2 {
        let hdr = format!("{:<12} {:>11} {:>11} {:>10} {:>10}  ", "IFACE", "DOWN", "UP", "Σ DOWN", "Σ UP");
        put(buf, inner.x + 1, inner.y, inner.right(), &hdr, t::sp(t::FAINT));
        let mut nets = app.cur.nets.clone();
        nets.sort_by(|a, b| (b.physical, b.rx_total).cmp(&(a.physical, a.rx_total)));
        for (i, n) in nets.iter().take(inner.height as usize - 1).enumerate() {
            let y = inner.y + 1 + i as u16;
            let c = if n.physical { t::CYAN } else { t::MUTED };
            let x = put(buf, inner.x + 1, y, inner.right(), &format!("{:<12}", truncate(&n.name, 12)), t::bold(t::sp(c)));
            let x = put(buf, x + 1, y, inner.right(), &format!("{:>11}", fmt_rate(n.rx_bps)), t::sp(t::CYAN));
            let x = put(buf, x + 1, y, inner.right(), &format!("{:>11}", fmt_rate(n.tx_bps)), t::sp(t::MAGENTA));
            let x = put(buf, x + 1, y, inner.right(), &format!("{:>10}", fmt_bytes(n.rx_total as f64)), t::sp(t::TEXT));
            let x = put(buf, x + 1, y, inner.right(), &format!("{:>10}", fmt_bytes(n.tx_total as f64)), t::sp(t::TEXT));
            let w = inner.right().saturating_sub(x + 3);
            if w > 4 && n.physical {
                let maxr = app.live.iter().map(|p| p.avg[m::NET_RX].max(p.avg[m::NET_TX])).fold(1.0, f64::max);
                let vals: Vec<f64> = app.live.iter().map(|p| p.avg[m::NET_RX]).collect();
                spark(buf, Rect::new(x + 2, y, w, 1), &vals, maxr, t::CYAN);
            }
        }
    }
    let inner = panel(buf, bot[1], "SOCKETS", t::PURPLE, &[]);
    // the sampler reads these each tick while this tab is open
    let states = app.sockets.get_or_insert_with(crate::collect::sockets);
    let maxv = states.values().cloned().max().unwrap_or(1) as f64;
    for (i, (k, v)) in states.iter().enumerate() {
        let y = inner.y + i as u16;
        if y >= inner.bottom() {
            break;
        }
        let x = put(buf, inner.x + 1, y, inner.right(), &format!("{k:<12}{v:>6} "), t::sp(t::TEXT));
        let w = inner.right().saturating_sub(x + 1);
        if w > 2 {
            gbar(buf, x, y, w, *v as f64 / maxv, t::PURPLE, t::CYAN, t::PANEL);
        }
    }
}

// ---------------------------------------------------------------- disk

fn disk_tab(app: &mut App, buf: &mut Buffer, body: Rect) {
    app.load_scans();
    let cols = split(body, Direction::Horizontal, &[Constraint::Percentage(38), Constraint::Percentage(62)]);
    let nfs = app.cur.fs.len() as u16;
    let left = split(cols[0], Direction::Vertical, &[Constraint::Length(nfs * 3 + 2), Constraint::Percentage(50), Constraint::Min(6)]);
    mounts_panel(app, buf, left[0]);
    chart_panel(app, buf, left[1], disk_io_cfg(None));
    chart_panel(
        app,
        buf,
        left[2],
        ChartCfg {
            key: "fs",
            title: "ROOT DISK USED",
            accent: t::YELLOW,
            layers: vec![layer(m::FS_USED, t::YELLOW, "used")],
            stack: false,
            stat: Some(m::FS_USED),
            nav: None,
            fixed: app.cur.fs.iter().find(|f| f.mount == "/").map(|f| f.total as f64),
            zoom_y: !app.fixed_scale,
            headline: None,
        },
    );
    let right = split(cols[1], Direction::Vertical, &[Constraint::Percentage(55), Constraint::Percentage(45)]);
    disk_explorer(app, buf, right[0], right[1]);
}

fn mounts_panel(app: &mut App, buf: &mut Buffer, r: Rect) {
    let devs: Vec<(String, Style)> = app
        .cur
        .disks
        .iter()
        .map(|d| (format!("{} {:.0}% busy", d.name, d.busy), t::sp(if d.busy > 50.0 { t::ORANGE } else { t::MUTED })))
        .collect();
    let inner = panel(buf, r, "FILESYSTEMS", t::YELLOW, &devs);
    for (i, f) in app.cur.fs.clone().iter().enumerate() {
        let y = inner.y + i as u16 * 3;
        if y + 1 >= inner.bottom() {
            break;
        }
        let sel = i == app.disk.mount;
        let pct = f.used as f64 / (f.used + f.avail).max(1) as f64;
        let mark = if sel { "▶ " } else { "  " };
        let x = put(buf, inner.x, y, inner.right(), mark, t::sp(t::YELLOW));
        let x = put(buf, x, y, inner.right(), &f.mount, t::bold(t::sp(if sel { t::YELLOW } else { t::TEXT })));
        put(buf, x + 1, y, inner.right(), &format!("{} {}", f.fstype, f.dev), t::sp(t::FAINT));
        put_r(buf, inner.right() - 1, y, &format!("{} free", fmt_bytes(f.avail as f64)), t::sp(t::GREEN));
        gbar(buf, inner.x + 2, y + 1, inner.width.saturating_sub(24), pct, t::CYAN, t::level(pct * 100.0), t::PANEL);
        put_r(
            buf,
            inner.right() - 1,
            y + 1,
            &format!("{} / {}  {:>5.1}%", fmt_bytes(f.used as f64), fmt_bytes(f.total as f64), pct * 100.0),
            t::sp(t::TEXT),
        );
        app.hits.push((Rect::new(inner.x, y, inner.width, 2), Hit::Mount(i)));
    }
}

fn find_delta(old: Option<&crate::scan::Scan>, path: &[String], name: &str, size: u64) -> Option<i64> {
    let o = old?;
    let n = o.tree.at(path)?;
    let c = n.child(name)?;
    Some(size as i64 - c.size as i64)
}

fn fmt_delta(d: Option<i64>) -> (String, Rgb) {
    match d {
        None => ("·".into(), t::FAINT),
        Some(0) => ("=".into(), t::FAINT),
        Some(v) if v.unsigned_abs() < 1 << 20 => ("≈".into(), t::FAINT),
        Some(v) if v > 0 => (format!("+{}", fmt_bytes(v as f64)), t::ORANGE),
        Some(v) => (fmt_bytes(v as f64), t::GREEN),
    }
}

fn disk_explorer(app: &mut App, buf: &mut Buffer, r: Rect, tm: Rect) {
    let root = app.disk_root().unwrap_or("/").to_string();
    let scan_info = app.disk.scans.get(&root).cloned();
    let scanning = app.disk.scanning.as_ref().map(|(_, at)| at.elapsed().as_secs());
    let spin = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"][(app.frame as usize / 2) % 10];
    let btn = match scanning {
        Some(s) => format!("{spin} SCANNING {s}s"),
        None => " R  RESCAN ".into(),
    };
    let inner = panel(buf, r, "DISK EXPLORER", t::YELLOW, &[(btn.clone(), t::chip(if scanning.is_some() { t::ORANGE } else { t::CYAN }))]);
    // button hit: right side of the top border
    let bw = btn.chars().count() as u16;
    app.hits.push((Rect::new(r.right().saturating_sub(bw + 2), r.y, bw, 1), Hit::Rescan));
    if inner.height < 4 {
        return;
    }
    let Some(scan_info) = scan_info else {
        let ti = panel(buf, tm, "MAP", t::CYAN, &[]);
        put(buf, ti.x + 1, ti.y, ti.right(), "treemap appears after the first scan", t::sp(t::MUTED));
        put(buf, inner.x + 2, inner.y + 1, inner.right(), &format!("No scan of {root} yet."), t::bold(t::sp(t::TEXT)));
        put(buf, inner.x + 2, inner.y + 2, inner.right(), "Press R (or click RESCAN) — a full scan takes a few seconds.", t::sp(t::MUTED));
        put(buf, inner.x + 2, inner.y + 3, inner.right(), "With the logger installed, a low-priority scan runs every hour.", t::sp(t::MUTED));
        return;
    };
    let (scan, d1, d7) = &*scan_info;
    // breadcrumb
    let mut x = put(buf, inner.x + 1, inner.y, inner.right(), "⌂ ", t::sp(t::YELLOW));
    let s0 = x;
    x = put(buf, x, inner.y, inner.right(), &root, t::bold(t::sp(t::CYAN)));
    app.hits.push((Rect::new(s0, inner.y, x - s0, 1), Hit::DiskCrumb(0)));
    for (i, p) in app.disk.path.clone().iter().enumerate() {
        x = put(buf, x, inner.y, inner.right(), " › ", t::sp(t::FAINT));
        let s = x;
        x = put(buf, x, inner.y, inner.right(), p, t::bold(t::sp(if i + 1 == app.disk.path.len() { t::YELLOW } else { t::CYAN })));
        app.hits.push((Rect::new(s, inner.y, x - s, 1), Hit::DiskCrumb(i + 1)));
    }
    let empty = crate::scan::Node::default();
    let node = scan.tree.at(&app.disk.path).unwrap_or(&empty);
    let info = format!(
        "{} here ▸ scanned {} of {} ▸ {} files ▸ {:.1}s ▸ {}{}",
        fmt_bytes(node.size as f64),
        fmt_bytes(scan.scanned as f64),
        fmt_bytes(scan.fs_used as f64),
        scan.files,
        scan.duration_ms as f64 / 1000.0,
        fmt_ago(scan.ts),
        if scan.errors > 0 { format!(" ▸ {} unreadable dirs", scan.errors) } else { String::new() }
    );
    put(buf, inner.x + 1, inner.y + 1, inner.right(), &info, t::sp(t::MUTED));
    let age = |s: &crate::scan::Scan| {
        let d = scan.ts - s.ts;
        if d >= 86400 { format!("Δ{}d", d / 86400) } else { format!("Δ{}h", (d / 3600).max(1)) }
    };
    let d1_label = d1.as_ref().map(age);
    let d7_label = d7.as_ref().map(age);
    let hdr = format!(
        "{:<14} {:>9} {:>6} {:>8} {:>8}  NAME",
        "",
        "SIZE",
        "%",
        d1_label.unwrap_or_else(|| "Δ1d".into()),
        d7_label.unwrap_or_else(|| "Δ7d".into())
    );
    put(buf, inner.x + 1, inner.y + 2, inner.right(), &hdr, t::sp(t::FAINT));
    let kids = &node.children;
    let list_h = inner.height.saturating_sub(3) as usize;
    if app.disk.sel >= kids.len() {
        app.disk.sel = kids.len().saturating_sub(1);
    }
    if app.disk.sel < app.disk.scroll {
        app.disk.scroll = app.disk.sel;
    } else if app.disk.sel >= app.disk.scroll + list_h {
        app.disk.scroll = app.disk.sel + 1 - list_h;
    }
    let maxs = kids.first().map(|c| c.size).unwrap_or(1).max(1) as f64;
    for (vi, (i, c)) in kids.iter().enumerate().skip(app.disk.scroll).take(list_h).enumerate() {
        let y = inner.y + 3 + vi as u16;
        let sel = i == app.disk.sel;
        let rowbg = if sel { t::Rgb(28, 22, 60) } else { t::PANEL };
        fill(buf, Rect::new(inner.x, y, inner.width, 1), rowbg);
        let st = |c: Rgb| Style::default().fg(c.c()).bg(rowbg.c());
        put(buf, inner.x, y, inner.right(), if sel { "▶" } else { " " }, st(t::YELLOW));
        let col = if c.other { t::MUTED } else { t::PALETTE[i % t::PALETTE.len()] };
        gbar(buf, inner.x + 1, y, 14, c.size as f64 / maxs, col.mix(t::BG, 0.5), col, rowbg);
        let pct = c.size as f64 / node.size.max(1) as f64 * 100.0;
        let mut x = put(buf, inner.x + 16, y, inner.right(), &format!("{:>9}", fmt_bytes(c.size as f64)), t::bold(st(t::TEXT)));
        x = put(buf, x + 1, y, inner.right(), &format!("{pct:>5.1}%"), st(t::MUTED));
        let (a, ac) = fmt_delta(if c.other { None } else { find_delta(d1.as_ref(), &app.disk.path, &c.name, c.size) });
        let (b, bc) = fmt_delta(if c.other { None } else { find_delta(d7.as_ref(), &app.disk.path, &c.name, c.size) });
        x = put(buf, x + 1, y, inner.right(), &format!("{a:>8}"), st(ac));
        x = put(buf, x + 1, y, inner.right(), &format!("{b:>8}"), st(bc));
        let name = if c.dir && !c.other { format!("{}/", c.name) } else { c.name.clone() };
        let nc = if c.other { t::FAINT } else if c.dir { t::CYAN } else { t::TEXT };
        put(buf, x + 2, y, inner.right(), &name, st(nc));
        app.hits.push((Rect::new(inner.x, y, inner.width, 1), Hit::DiskRow(i)));
    }

    // treemap of the current directory
    let label = format!("TREEMAP ▸ {}", if app.disk.path.is_empty() { root.clone() } else { app.disk.path.join("/") });
    let tinner = panel(buf, tm, "MAP", t::CYAN, &[(truncate(&label, 50), t::sp(t::MUTED))]);
    let items: Vec<TmItem> = kids
        .iter()
        .enumerate()
        .map(|(i, c)| TmItem {
            label: if c.dir && !c.other { format!("{}/", c.name) } else { c.name.clone() },
            sub: fmt_bytes(c.size as f64),
            size: c.size as f64,
            color: if c.other { t::MUTED } else { t::PALETTE[i % t::PALETTE.len()] },
            hit: if c.dir && !c.other && !c.children.is_empty() { Some(Hit::DiskEnter(c.name.clone())) } else { Some(Hit::DiskRow(i)) },
        })
        .collect();
    treemap(app, buf, tinner, &items);
}

// ---------------------------------------------------------------- processes

fn proc_tab(app: &mut App, buf: &mut Buffer, body: Rect) {
    let cols = split(body, Direction::Horizontal, &[Constraint::Percentage(70), Constraint::Percentage(30)]);
    let r = cols[0];
    let n = if app.group { app.visible_groups().len() } else { app.visible_procs().len() };
    let inner = panel(
        buf,
        r,
        if app.group { "PROCESS GROUPS" } else { "PROCESSES" },
        t::YELLOW,
        &[(format!("{n} shown ▸ {} total ▸ {} threads", app.cur.procs.len(), app.cur.threads), t::sp(t::MUTED))],
    );
    if inner.height < 4 {
        return;
    }
    // toolbar
    let y = inner.y;
    let mut x = put(buf, inner.x + 1, y, inner.right(), "FILTER ", t::sp(t::FAINT));
    let fs = x;
    let ftxt = if app.filter_edit {
        format!("{}▏", app.filter)
    } else if app.filter.is_empty() {
        "press / ".into()
    } else {
        app.filter.clone()
    };
    x = put(buf, x, y, inner.right(), &format!("{ftxt:<20}"), if app.filter_edit { t::chip(t::CYAN) } else { t::sp(t::TEXT) });
    app.hits.push((Rect::new(fs, y, x - fs, 1), Hit::ProcFilter));
    x += 2;
    let gs = x;
    x = put(buf, x, y, inner.right(), if app.group { " GROUP:ON " } else { " GROUP:OFF " }, if app.group { t::chip(t::MAGENTA) } else { t::sp(t::MUTED) });
    app.hits.push((Rect::new(gs, y, x - gs, 1), Hit::ProcGroup));

    let w = inner.width as usize;
    let rows_y = inner.y + 2;
    let visible = inner.height.saturating_sub(3) as usize;
    app.proc_rows_visible = visible.max(1);
    let (cur_sort, cur_desc) = (app.sort, app.sort_desc);
    let arrow = move |k: SortKey| if cur_sort == k { if cur_desc { "▼" } else { "▲" } } else { "" };
    let ncores = app.cur.cores.len().max(1) as f64;
    let total = app.cur.mem_total.max(1) as f64;

    if app.group {
        let cols_def: [(&str, usize, SortKey); 7] = [
            ("NAME", 22, SortKey::Name),
            ("PROCS", 6, SortKey::Count),
            ("CPU%", 8, SortKey::Cpu),
            ("MEM%", 6, SortKey::Mem),
            ("RSS", 9, SortKey::Mem),
            ("THR", 6, SortKey::Threads),
            ("WRITE/s", 9, SortKey::Write),
        ];
        header_row(app, buf, inner, &cols_def, &arrow);
        let groups = app.visible_groups();
        if app.sel_group.is_none() {
            app.sel_group = groups.first().map(|g| g.name.clone());
        }
        clamp_scroll(app, groups.iter().position(|g| Some(&g.name) == app.sel_group.as_ref()), groups.len());
        for (vi, g) in groups.iter().skip(app.proc_scroll).take(visible).enumerate() {
            let y = rows_y + vi as u16;
            let sel = Some(&g.name) == app.sel_group.as_ref();
            let bg = row_bg(app, buf, inner, y, sel);
            let st = |c: Rgb| Style::default().fg(c.c()).bg(bg.c());
            let mut x = inner.x + 1;
            x = put(buf, x, y, inner.right(), &format!("{:<22}", truncate(&g.name, 22)), t::bold(st(if sel { t::YELLOW } else { t::TEXT })));
            x = put(buf, x + 1, y, inner.right(), &format!("{:>6}", g.count), st(t::MUTED));
            x = put(buf, x + 1, y, inner.right(), &format!("{:>8.1}", g.cpu), t::bold(st(t::level(g.cpu / ncores))));
            x = put(buf, x + 1, y, inner.right(), &format!("{:>6.1}", g.rss as f64 / total * 100.0), st(t::TEXT));
            x = put(buf, x + 1, y, inner.right(), &format!("{:>9}", fmt_bytes(g.rss as f64)), st(t::MAGENTA));
            x = put(buf, x + 1, y, inner.right(), &format!("{:>6}", g.threads), st(t::MUTED));
            x = put(buf, x + 1, y, inner.right(), &format!("{:>9}", if g.write > 0.0 { fmt_bytes(g.write) } else { "·".into() }), st(t::ORANGE));
            let bw = (inner.right() as usize).saturating_sub(x as usize + 2).min(30) as u16;
            if bw > 3 {
                gbar(buf, x + 2, y, bw, g.cpu / (ncores * 100.0) * 4.0, t::CYAN, t::MAGENTA, bg);
            }
            app.hits.push((Rect::new(inner.x, y, inner.width, 1), Hit::GroupRow(g.name.clone())));
        }
        group_detail(app, buf, cols[1], groups.iter().find(|g| Some(&g.name) == app.sel_group.as_ref()).cloned());
    } else {
        let cmd_w = w.saturating_sub(7 + 10 + 16 + 7 + 6 + 8 + 5 + 2 + 9 + 9 + 12);
        let cols_def: [(&str, usize, SortKey); 11] = [
            ("PID", 7, SortKey::Pid),
            ("USER", 10, SortKey::User),
            ("NAME", 16, SortKey::Name),
            ("CPU%", 7, SortKey::Cpu),
            ("MEM%", 6, SortKey::Mem),
            ("RSS", 8, SortKey::Mem),
            ("THR", 5, SortKey::Threads),
            ("S", 2, SortKey::Pid),
            ("READ/s", 9, SortKey::Read),
            ("WRITE/s", 9, SortKey::Write),
            ("COMMAND", cmd_w, SortKey::Name),
        ];
        header_row(app, buf, inner, &cols_def, &arrow);
        let order = app.visible_procs();
        if app.sel_pid.is_none() {
            app.sel_pid = order.first().map(|&i| app.cur.procs[i].pid);
        }
        clamp_scroll(app, order.iter().position(|&i| Some(app.cur.procs[i].pid) == app.sel_pid), order.len());
        for (vi, &i) in order.iter().skip(app.proc_scroll).take(visible).enumerate() {
            let p = &app.cur.procs[i];
            let y = rows_y + vi as u16;
            let sel = Some(p.pid) == app.sel_pid;
            let bg = row_bg(app, buf, inner, y, sel);
            let st = |c: Rgb| Style::default().fg(c.c()).bg(bg.c());
            let mut x = inner.x + 1;
            x = put(buf, x, y, inner.right(), &format!("{:>7}", p.pid), st(t::MUTED));
            x = put(buf, x + 1, y, inner.right(), &format!("{:<10}", truncate(&p.user, 10)), st(t::FAINT.mix(t::TEXT, 0.4)));
            x = put(buf, x + 1, y, inner.right(), &format!("{:<16}", truncate(&p.name, 16)), t::bold(st(if sel { t::YELLOW } else { t::TEXT })));
            x = put(buf, x + 1, y, inner.right(), &format!("{:>7.1}", p.cpu), t::bold(st(if p.cpu > 0.05 { t::level(p.cpu) } else { t::FAINT })));
            x = put(buf, x + 1, y, inner.right(), &format!("{:>6.1}", p.rss as f64 / total * 100.0), st(t::TEXT));
            x = put(buf, x + 1, y, inner.right(), &format!("{:>8}", fmt_bytes(p.rss as f64)), st(t::MAGENTA));
            x = put(buf, x + 1, y, inner.right(), &format!("{:>5}", p.threads), st(t::MUTED));
            let sc = match p.state { 'R' => t::GREEN, 'D' => t::ORANGE, 'Z' => t::RED, _ => t::FAINT };
            x = put(buf, x + 1, y, inner.right(), &format!("{:>2}", p.state), st(sc));
            x = put(buf, x + 1, y, inner.right(), &format!("{:>9}", if p.read_bps > 0.0 { fmt_bytes(p.read_bps) } else { "·".into() }), st(t::GREEN));
            x = put(buf, x + 1, y, inner.right(), &format!("{:>9}", if p.write_bps > 0.0 { fmt_bytes(p.write_bps) } else { "·".into() }), st(t::ORANGE));
            put(buf, x + 1, y, inner.right(), &truncate(&p.cmd, cmd_w), st(t::MUTED));
            app.hits.push((Rect::new(inner.x, y, inner.width, 1), Hit::ProcRow(p.pid)));
        }
        let sel = order.iter().map(|&i| &app.cur.procs[i]).find(|p| Some(p.pid) == app.sel_pid).cloned();
        proc_detail(app, buf, cols[1], sel);
    }
}

fn clamp_scroll(app: &mut App, sel: Option<usize>, n: usize) {
    let vis = app.proc_rows_visible;
    if let Some(i) = sel {
        if i < app.proc_scroll {
            app.proc_scroll = i;
        } else if i >= app.proc_scroll + vis {
            app.proc_scroll = i + 1 - vis;
        }
    }
    app.proc_scroll = app.proc_scroll.min(n.saturating_sub(vis));
}

fn row_bg(_app: &App, buf: &mut Buffer, inner: Rect, y: u16, sel: bool) -> Rgb {
    let bg = if sel { Rgb(36, 26, 72) } else if y % 2 == 0 { t::PANEL } else { Rgb(13, 12, 28) };
    fill(buf, Rect::new(inner.x, y, inner.width, 1), bg);
    if sel {
        buf[(inner.x, y)].set_char('▌').set_fg(t::YELLOW.c());
    }
    bg
}

fn header_row(app: &mut App, buf: &mut Buffer, inner: Rect, cols: &[(&str, usize, SortKey)], arrow: &dyn Fn(SortKey) -> &'static str) {
    let y = inner.y + 1;
    let mut x = inner.x + 1;
    for (i, (name, w, k)) in cols.iter().enumerate() {
        if x >= inner.right() || *w == 0 {
            break;
        }
        let a = arrow(*k);
        let label = if a.is_empty() || (*name == "RSS" && cols.iter().any(|c| c.0 == "MEM%")) { name.to_string() } else { format!("{name}{a}") };
        let right_align = !matches!(*name, "USER" | "NAME" | "COMMAND");
        let txt = if right_align { format!("{label:>w$}", w = *w) } else { format!("{label:<w$}", w = *w) };
        let active = app.sort == *k && !a.is_empty() && !(*name == "RSS" && cols.iter().any(|c| c.0 == "MEM%"));
        let st = if active { t::bold(t::sp(t::CYAN)) } else { t::sp(t::FAINT) };
        let nx = put(buf, x, y, inner.right(), &txt, st);
        if i + 1 < cols.len() || *name != "COMMAND" {
            app.hits.push((Rect::new(x, y, nx - x, 1), Hit::ProcSort(*k)));
        }
        x = nx + 1;
    }
}

fn kv(buf: &mut Buffer, x: u16, y: u16, maxx: u16, k: &str, v: &str, c: Rgb) {
    let nx = put(buf, x, y, maxx, &format!("{k:<9}"), t::sp(t::FAINT));
    put(buf, nx, y, maxx, v, t::sp(c));
}

fn proc_detail(app: &mut App, buf: &mut Buffer, r: Rect, p: Option<crate::collect::Proc>) {
    let inner = panel(buf, r, "INSPECT", t::MAGENTA, &[]);
    let Some(p) = p else {
        put(buf, inner.x + 1, inner.y, inner.right(), "select a process", t::sp(t::MUTED));
        return;
    };
    if inner.height < 8 {
        return;
    }
    let (x, mx) = (inner.x + 1, inner.right() - 1);
    let mut y = inner.y;
    put(buf, x, y, mx, &p.name, t::bold(t::sp(t::YELLOW)));
    put_r(buf, mx, y, &format!("PID {}", p.pid), t::sp(t::MUTED));
    y += 2;
    let parent = app.cur.procs.iter().find(|q| q.pid == p.ppid).map(|q| q.name.clone()).unwrap_or_default();
    let children = app.cur.procs.iter().filter(|q| q.ppid == p.pid).count();
    for (k, v, c) in [
        ("user", p.user.clone(), t::TEXT),
        ("parent", format!("{} {}", p.ppid, parent), t::TEXT),
        ("children", children.to_string(), t::TEXT),
        ("started", format!("{} ({})", fmt_ts(p.start, true), fmt_ago(p.start)), t::TEXT),
        ("threads", p.threads.to_string(), t::TEXT),
        ("cpu", format!("{:.1}%", p.cpu), t::level(p.cpu)),
        ("rss", fmt_bytes(p.rss as f64), t::MAGENTA),
        ("disk r/w", format!("{} / {}", fmt_rate(p.read_bps), fmt_rate(p.write_bps)), t::ORANGE),
    ] {
        if y >= inner.bottom() {
            return;
        }
        kv(buf, x, y, mx, k, &v, c);
        y += 1;
    }
    let hist: Vec<(f64, u64)> = app.proc_hist.get(&p.pid).map(|h| h.iter().cloned().collect()).unwrap_or_default();
    let sw = inner.width.saturating_sub(2);
    for (label, vals, maxv, c) in [
        ("CPU (since mon started)", hist.iter().map(|h| h.0).collect::<Vec<_>>(), hist.iter().map(|h| h.0).fold(10.0, f64::max), t::CYAN),
        ("RSS", hist.iter().map(|h| h.1 as f64).collect::<Vec<_>>(), hist.iter().map(|h| h.1 as f64).fold(1.0, f64::max), t::MAGENTA),
    ] {
        if y + 4 >= inner.bottom() {
            break;
        }
        y += 1;
        put(buf, x, y, mx, label, t::sp(t::FAINT));
        put_r(buf, mx, y, &if c == t::CYAN { format!("max {:.0}%", maxv) } else { format!("max {}", fmt_bytes(maxv)) }, t::sp(t::FAINT));
        y += 1;
        fill(buf, Rect::new(x, y, sw, 3), t::CHART_BG);
        spark(buf, Rect::new(x, y, sw, 3), &vals, maxv, c);
        y += 3;
    }
    y += 1;
    if y + 2 < inner.bottom() {
        put(buf, x, y, mx, "command", t::sp(t::FAINT));
        y += 1;
        let chars: Vec<char> = p.cmd.chars().collect();
        for chunk in chars.chunks(sw.max(1) as usize) {
            if y + 2 >= inner.bottom() {
                break;
            }
            put(buf, x, y, mx, &chunk.iter().collect::<String>(), t::sp(t::TEXT));
            y += 1;
        }
    }
    let by = inner.bottom() - 1;
    let x1 = put(buf, x, by, mx, " K SIGTERM ", t::chip(t::ORANGE));
    app.hits.push((Rect::new(x, by, x1 - x, 1), Hit::Kill(p.pid, false)));
    let x2 = put(buf, x1 + 1, by, mx, " X SIGKILL ", t::chip(t::RED));
    app.hits.push((Rect::new(x1 + 1, by, x2 - x1 - 1, 1), Hit::Kill(p.pid, true)));
}

fn group_detail(app: &mut App, buf: &mut Buffer, r: Rect, g: Option<GroupRow>) {
    let inner = panel(buf, r, "INSPECT GROUP", t::MAGENTA, &[]);
    let Some(g) = g else { return };
    let (x, mx) = (inner.x + 1, inner.right() - 1);
    let mut y = inner.y;
    put(buf, x, y, mx, &g.name, t::bold(t::sp(t::YELLOW)));
    y += 2;
    for (k, v, c) in [
        ("procs", g.count.to_string(), t::TEXT),
        ("users", g.users.iter().cloned().collect::<Vec<_>>().join(", "), t::TEXT),
        ("cpu", format!("{:.1}%", g.cpu), t::CYAN),
        ("rss", fmt_bytes(g.rss as f64), t::MAGENTA),
        ("threads", g.threads.to_string(), t::TEXT),
        ("oldest", fmt_ago(g.oldest), t::TEXT),
    ] {
        kv(buf, x, y, mx, k, &v, c);
        y += 1;
    }
    if let Some(pk) = app.peaks.iter().find(|p| p.name == g.name) {
        y += 1;
        put(buf, x, y, mx, "ALL-TIME PEAKS", t::bold(t::sp(t::YELLOW)));
        y += 1;
        kv(buf, x, y, mx, "cpu", &format!("{:.0}% ▸ {}", pk.max_cpu, fmt_ts(pk.max_cpu_ts, true)), t::CYAN);
        y += 1;
        kv(buf, x, y, mx, "rss", &format!("{} ▸ {}", fmt_bytes(pk.max_rss), fmt_ts(pk.max_rss_ts, true)), t::MAGENTA);
        y += 1;
    }
    y += 1;
    put(buf, x, y, mx, "MEMBERS (double-click row to expand)", t::sp(t::FAINT));
    y += 1;
    let mut members: Vec<&crate::collect::Proc> = app.cur.procs.iter().filter(|p| p.name == g.name).collect();
    members.sort_by(|a, b| b.rss.cmp(&a.rss));
    for p in members {
        if y >= inner.bottom() {
            break;
        }
        put(buf, x, y, mx, &format!("{:>7} {:>6.1}% {:>8}  {}", p.pid, p.cpu, fmt_bytes(p.rss as f64), p.cmd), t::sp(t::MUTED));
        y += 1;
    }
}

// ---------------------------------------------------------------- records

fn records_tab(app: &mut App, buf: &mut Buffer, body: Rect) {
    app.refresh_records();
    let cols = split(body, Direction::Horizontal, &[Constraint::Percentage(64), Constraint::Percentage(36)]);
    let left = split(cols[0], Direction::Vertical, &[Constraint::Min(10), Constraint::Length(9)]);
    let inner = panel(buf, left[0], "PEAK REGISTER", t::YELLOW, &[("highest value ever recorded per window".into(), t::sp(t::MUTED))]);
    if app.db.is_none() {
        put(buf, inner.x + 1, inner.y, inner.right(), "No history yet — the logger isn't running. Press I to install it.", t::bold(t::sp(t::ORANGE)));
    }
    let wcol = 11usize;
    let mut x = put(buf, inner.x + 1, inner.y + 1, inner.right(), &format!("{:<16}{:<32}", "METRIC", "ALL-TIME ▸ WHEN ▸ CULPRIT"), t::sp(t::FAINT));
    for w in ["30D", "7D", "24H", "1H"] {
        x = put(buf, x, inner.y + 1, inner.right(), &format!("{w:>wcol$}"), t::sp(t::FAINT));
    }
    put(buf, x + 2, inner.y + 1, inner.right(), "TREND 7D (peaks)", t::sp(t::FAINT));
    let skip = [m::CPU_USER, m::CPU_SYS, m::CPU_IOWAIT];
    let mut y = inner.y + 2;
    for (i, md) in METRICS.iter().enumerate() {
        if skip.contains(&i) {
            continue;
        }
        if y >= inner.bottom() {
            break;
        }
        let c = match md.unit {
            m::Unit::Pct => t::CYAN,
            m::Unit::Bytes => t::MAGENTA,
            m::Unit::Rate => t::GREEN,
            m::Unit::Num => t::YELLOW,
        };
        let mut x = put(buf, inner.x + 1, y, inner.right(), &format!("{:<16}", md.label), t::sp(t::TEXT));
        let mut rec = app.records.get(md.key).cloned();
        for w in ["30D", "7D", "24H", "1H"] {
            if let Some((v, ts, ctx)) = app.window_peaks.get(&(md.key, w)) {
                if rec.as_ref().is_none_or(|r| *v > r.value) && *v > 0.0 {
                    rec = Some(crate::store::Record { value: *v, ts: *ts, ctx: ctx.clone() });
                }
            }
        }
        let at = match &rec {
            Some(r) => format!(
                "{:>10} ▸ {} ▸ {}",
                fmt_m(i, r.value),
                fmt_ts_short(r.ts, if now() - r.ts < 86400 { 3600 } else { 86400 * 30 }),
                truncate(&r.ctx, 10)
            ),
            None => format!("{:>10}", "—"),
        };
        x = put(buf, x, y, inner.right(), &format!("{:<32}", truncate(&at, 31)), t::bold(t::sp(c)));
        for w in ["30D", "7D", "24H", "1H"] {
            let v = app.window_peaks.get(&(md.key, w)).map(|v| fmt_m(i, v.0)).unwrap_or_else(|| "—".into());
            x = put(buf, x, y, inner.right(), &format!("{v:>wcol$}"), t::sp(t::TEXT));
        }
        let tw = inner.right().saturating_sub(x + 3);
        if tw >= 6 && !app.trend.is_empty() {
            let vals: Vec<f64> = app.trend.iter().map(|p| p.max[i]).collect();
            let n = tw as usize;
            let ds: Vec<f64> = (0..n)
                .map(|k| {
                    let a = k * vals.len() / n;
                    let b = ((k + 1) * vals.len() / n).max(a + 1).min(vals.len());
                    vals[a..b].iter().cloned().fold(0.0, f64::max)
                })
                .collect();
            let mx = ds.iter().cloned().fold(0.0, f64::max);
            spark(buf, Rect::new(x + 2, y, tw, 1), &ds, mx, c);
        }
        y += 1;
    }

    // data vault
    let inner = panel(buf, left[1], "DATA VAULT", t::PURPLE, &[(format!("{} on disk", fmt_bytes(app.db_size as f64)), t::bold(t::sp(t::PURPLE)))]);
    let keep = ["3h", "8d", "95d", "2y", "20y"];
    let res = ["1 sec", "1 min", "15 min", "1 hour", "1 day"];
    put(buf, inner.x + 1, inner.y, inner.right(), &format!("{:<8}{:<10}{:<8}{:>9}  {}", "TIER", "RES", "KEEPS", "ROWS", "OLDEST"), t::sp(t::FAINT));
    for (i, (name, n, min)) in app.tier_counts.iter().enumerate() {
        let y = inner.y + 1 + i as u16;
        if y >= inner.bottom() {
            break;
        }
        put(
            buf,
            inner.x + 1,
            y,
            inner.right(),
            &format!(
                "{:<8}{:<10}{:<8}{:>9}  {}",
                name,
                res[i],
                keep[i],
                n,
                min.map(|m| fmt_ts(m, true)).unwrap_or_else(|| "—".into())
            ),
            t::sp(t::TEXT),
        );
    }
    let y = inner.y + 6;
    if y < inner.bottom() {
        put(buf, inner.x + 1, y, inner.right(), &format!("{} disk scans stored ▸ bounded size: old rows roll up then expire", app.scan_count), t::sp(t::MUTED));
    }

    // hall of fame
    let right = split(cols[1], Direction::Vertical, &[Constraint::Percentage(50), Constraint::Percentage(50)]);
    for (r, title, by_mem) in [(right[0], "HALL OF FAME ▸ MEMORY", true), (right[1], "HALL OF FAME ▸ CPU", false)] {
        let inner = panel(buf, r, title, if by_mem { t::MAGENTA } else { t::CYAN }, &[]);
        let v = if by_mem { &app.peaks_mem } else { &app.peaks_cpu };
        let maxv = v.first().map(|p| if by_mem { p.max_rss } else { p.max_cpu }).unwrap_or(1.0).max(1e-9);
        for (i, p) in v.iter().take(inner.height as usize).enumerate() {
            let y = inner.y + i as u16;
            let val = if by_mem { p.max_rss } else { p.max_cpu };
            let when = if by_mem { p.max_rss_ts } else { p.max_cpu_ts };
            let medal = if i < 3 { ["1", "2", "3"][i] } else { " " };
            let x = put(buf, inner.x + 1, y, inner.right(), medal, t::bold(t::sp(t::YELLOW)));
            let x = put(buf, x + 1, y, inner.right(), &format!("{:<14}", truncate(&p.name, 14)), t::bold(t::sp(t::TEXT)));
            let vs = if by_mem { fmt_bytes(val) } else { format!("{val:.0}%") };
            let x = put(buf, x + 1, y, inner.right(), &format!("{vs:>8}"), t::bold(t::sp(if by_mem { t::MAGENTA } else { t::CYAN })));
            let wtxt = fmt_ago(when);
            let bw = inner.right().saturating_sub(x + 2 + wtxt.len() as u16 + 1);
            if bw > 2 {
                let c = if by_mem { t::MAGENTA } else { t::CYAN };
                gbar(buf, x + 1, y, bw, val / maxv, c.mix(t::BG, 0.5), c, t::PANEL);
            }
            put_r(buf, inner.right() - 1, y, &wtxt, t::sp(t::FAINT));
        }
        if v.is_empty() {
            put(buf, inner.x + 1, inner.y, inner.right(), "the logger records per-app peaks", t::sp(t::MUTED));
        }
    }
}

// ---------------------------------------------------------------- modal

fn modal(app: &mut App, buf: &mut Buffer, area: Rect) {
    let (w, h) = match app.modal {
        Some(Modal::Help) => (66u16, 27u16),
        _ => (54, 9),
    };
    let r = Rect::new(
        area.width.saturating_sub(w) / 2,
        area.height.saturating_sub(h) / 2,
        w.min(area.width),
        h.min(area.height),
    );
    // drop shadow
    fill(buf, Rect::new(r.x + 1, r.y + 1, r.width, r.height).intersection(area), t::Rgb(0, 0, 0));
    app.hits.push((area, Hit::ModalClose));
    match &app.modal {
        Some(Modal::Help) => {
            let inner = panel(buf, r, "HELP // CONTROLS", t::CYAN, &[("esc".into(), t::sp(t::MUTED))]);
            app.hits.push((r, Hit::Nop));
            let lines: &[(&str, &str)] = &[
                ("MOUSE", ""),
                ("click", "tabs, timeframes, rows, column headers, treemap blocks"),
                ("hover chart", "synced crosshair + values across all charts"),
                ("drag chart", "pan back through time (detail tabs)"),
                ("click chart", "overview: open that chart's tab"),
                ("wheel on chart", "zoom timeframe in/out"),
                ("double-click", "open dir / expand process group"),
                ("", ""),
                ("GLOBAL", ""),
                ("1-7 / tab", "switch view"),
                ("[ ] or - +", "zoom timeframe out / in"),
                ("← → h l", "pan a quarter-window; L or End = live"),
                ("y", "toggle auto / fixed y-axis"),
                ("G", "toggle kitty graphics / text charts"),
                ("I", "install the background logger"),
                ("", ""),
                ("PROCESSES", "/ filter · g group · c m p n w sort · r reverse"),
                ("", "K SIGTERM · X SIGKILL (asks first)"),
                ("DISK", "⏎ open · ⌫/esc up · m next mount · R rescan"),
                ("", ""),
                ("CLI", "mon status · mon scan · mon daemon · mon install"),
            ];
            for (i, (k, v)) in lines.iter().enumerate() {
                let y = inner.y + 1 + i as u16;
                if y >= inner.bottom() {
                    break;
                }
                let kc = if v.is_empty() { t::YELLOW } else { t::CYAN };
                let x = put(buf, inner.x + 2, y, inner.right(), &format!("{k:<16}"), t::bold(t::sp(kc)));
                put(buf, x, y, inner.right(), v, t::sp(t::TEXT));
            }
        }
        Some(Modal::Kill { pid, name, sig9 }) => {
            let (pid, name, sig9) = (*pid, name.clone(), *sig9);
            let accent = if sig9 { t::RED } else { t::ORANGE };
            let inner = panel(buf, r, "CONFIRM", accent, &[]);
            app.hits.push((r, Hit::Nop));
            put(buf, inner.x + 2, inner.y + 1, inner.right(), &format!("Send {} to", if sig9 { "SIGKILL" } else { "SIGTERM" }), t::sp(t::TEXT));
            put(buf, inner.x + 2, inner.y + 2, inner.right(), &format!("{name}  (pid {pid})?"), t::bold(t::sp(t::YELLOW)));
            let by = inner.y + 4;
            let x1 = put(buf, inner.x + 2, by, inner.right(), " Y  CONFIRM ", t::chip(accent));
            app.hits.push((Rect::new(inner.x + 2, by, x1 - inner.x - 2, 1), Hit::KillConfirm));
            let x2 = put(buf, x1 + 2, by, inner.right(), " ESC  CANCEL ", t::chip(t::MUTED));
            app.hits.push((Rect::new(x1 + 2, by, x2 - x1 - 2, 1), Hit::ModalClose));
        }
        None => {}
    }
}
