use super::chart::{self, ChartSpec};
use base64::Engine;
use ratatui::layout::Rect;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use rayon::prelude::*;
use std::sync::Arc;
use tiny_skia::Pixmap;

pub enum Img {
    Chart(ChartSpec),
    Heat { rows: Arc<Vec<Vec<f32>>>, ncores: usize },
}

pub struct ImgReq {
    pub key: String,
    pub rect: Rect,
    pub hash: u64,
    pub img: Img,
}

struct Slot {
    id: u32,
    hash: u64,
    rect: Rect,
    base: Option<Arc<Pixmap>>,
}

/// The hover cursor lives in its own small opaque image placed above the chart, so moving
/// the mouse only re-sends a few cells instead of every chart. It is cut from the chart with
/// the cursor drawn in, so the composite is the same pixels as drawing it into the chart.
struct Overlay {
    key: String,
    rect: Rect,
    hash: u64,
}

struct Job {
    chart: bool,
    overlay: Option<Overlay>,
}

struct Done {
    base: Option<Arc<Pixmap>>,
    png: Option<Vec<u8>>,
    overlay: Option<Vec<u8>>,
}

pub struct Gfx {
    pub kitty: bool,
    pub cell: (u32, u32),
    slots: HashMap<String, Slot>,
    next_id: u32,
    pub bytes_sent: u64,
}

pub struct Probe {
    pub kitty: bool,
    pub cell: Option<(u32, u32)>,
}

/// Ask the terminal whether it speaks the kitty graphics protocol and how big a cell is.
/// Must run in raw mode, before the event reader starts.
pub fn probe() -> Probe {
    let mut out = io::stdout();
    let _ = out.write_all(b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[16t\x1b[c");
    let _ = out.flush();
    let mut got = Vec::new();
    let start = std::time::Instant::now();
    loop {
        let left = 800i64 - start.elapsed().as_millis() as i64;
        if left <= 0 {
            break;
        }
        let mut pfd = libc::pollfd { fd: 0, events: libc::POLLIN, revents: 0 };
        let r = unsafe { libc::poll(&mut pfd, 1, left as i32) };
        if r <= 0 {
            break;
        }
        let mut b = [0u8; 1024];
        let n = unsafe { libc::read(0, b.as_mut_ptr() as *mut libc::c_void, b.len()) };
        if n <= 0 {
            break;
        }
        got.extend_from_slice(&b[..n as usize]);
        let s = String::from_utf8_lossy(&got);
        if let Some(i) = s.find("\x1b[?") {
            if s[i..].contains('c') {
                break;
            }
        }
    }
    let s = String::from_utf8_lossy(&got).to_string();
    let kitty = s.contains("_Gi=31;OK");
    let mut cell = None;
    if let Some(i) = s.find("\x1b[6;") {
        let rest = &s[i + 4..];
        if let Some(e) = rest.find('t') {
            let p: Vec<u32> = rest[..e].split(';').filter_map(|v| v.parse().ok()).collect();
            if p.len() == 2 && p[0] > 0 && p[1] > 0 {
                cell = Some((p[1], p[0]));
            }
        }
    }
    if cell.is_none() {
        if let Ok(ws) = crossterm::terminal::window_size() {
            if ws.width > 0 && ws.columns > 0 && ws.height > 0 && ws.rows > 0 {
                cell = Some(((ws.width / ws.columns) as u32, (ws.height / ws.rows) as u32));
            }
        }
    }
    Probe { kitty, cell }
}

impl Gfx {
    pub fn new(kitty: bool, cell: Option<(u32, u32)>) -> Self {
        Gfx {
            kitty,
            cell: cell.unwrap_or((14, 28)),
            slots: HashMap::new(),
            next_id: 7000,
            bytes_sent: 0,
        }
    }

    pub fn render(&self, r: &ImgReq) -> Pixmap {
        let (pw, ph) = (r.rect.width as u32 * self.cell.0, r.rect.height as u32 * self.cell.1);
        match &r.img {
            Img::Chart(spec) => chart::render(spec, pw, ph),
            Img::Heat { rows, ncores } => chart::render_heat(rows, *ncores, pw, ph),
        }
    }

    /// Cell rect and pixel columns of the cursor strip for a chart request, if it shows one.
    fn overlay_at(&self, r: &ImgReq) -> Option<(Rect, (u32, u32))> {
        let Img::Chart(spec) = &r.img else { return None };
        let cw = self.cell.0;
        let (lo, hi) = chart::cursor_px(spec, r.rect.width as u32 * cw, r.rect.height as u32 * self.cell.1)?;
        let (c0, c1) = (lo / cw, hi.div_ceil(cw).min(r.rect.width as u32));
        if c1 <= c0 {
            return None;
        }
        let rect = Rect::new(r.rect.x + c0 as u16, r.rect.y, (c1 - c0) as u16, r.rect.height);
        Some((rect, (c0 * cw, c1 * cw)))
    }

    /// The cursor strip's pixels, scanlines applied, given the chart's `render` output.
    pub fn overlay(&self, r: &ImgReq, base: &Pixmap) -> Option<(Rect, Pixmap)> {
        let Img::Chart(spec) = &r.img else { return None };
        let (rect, (x0, x1)) = self.overlay_at(r)?;
        let mut full = base.clone();
        chart::draw_cursor(spec, &mut full);
        let w = full.width() as usize;
        let mut strip = Pixmap::new(x1 - x0, full.height())?;
        let sw = strip.width() as usize * 4;
        for (dst, src) in strip.data_mut().chunks_exact_mut(sw).zip(full.data().chunks_exact(w * 4)) {
            dst.copy_from_slice(&src[x0 as usize * 4..x1 as usize * 4]);
        }
        chart::scanlines(&mut strip);
        Some((rect, strip))
    }

    pub fn flush(&mut self, reqs: Vec<ImgReq>, out: &mut impl Write) -> io::Result<()> {
        let reqs: Vec<ImgReq> = reqs.into_iter().filter(|r| r.rect.width > 0 && r.rect.height > 0).collect();
        let mut used = HashSet::new();
        let mut jobs = Vec::with_capacity(reqs.len());
        for r in &reqs {
            used.insert(r.key.clone());
            let chart = !self.slots.get(&r.key).is_some_and(|s| s.hash == r.hash && s.rect == r.rect);
            let overlay = self.overlay_at(r).and_then(|(rect, px)| {
                let Img::Chart(spec) = &r.img else { return None };
                let key = format!("{}#cursor", r.key);
                let hash = hash_of((r.hash, r.rect, rect, px, spec.cursor));
                used.insert(key.clone());
                let same = self.slots.get(&key).is_some_and(|s| s.hash == hash && s.rect == rect);
                (chart || !same).then_some(Overlay { key, rect, hash })
            });
            jobs.push(Job { chart, overlay });
        }
        let done: Vec<Option<Done>> = reqs
            .par_iter()
            .zip(&jobs)
            .map(|(r, job)| {
                if !job.chart && job.overlay.is_none() {
                    return None;
                }
                let base = if job.chart {
                    Arc::new(self.render(r))
                } else {
                    self.slots.get(&r.key)?.base.clone()?
                };
                let scan = matches!(r.img, Img::Chart(_));
                let png = job.chart.then(|| encode(&base, scan));
                let overlay = job.overlay.as_ref().and_then(|_| self.overlay(r, &base)).map(|(_, pm)| encode(&pm, false));
                Some(Done { base: scan.then_some(base), png, overlay })
            })
            .collect();

        let mut buf: Vec<u8> = Vec::new();
        for ((r, job), d) in reqs.into_iter().zip(jobs).zip(done) {
            let Some(d) = d else { continue };
            if let Some(png) = d.png {
                let id = self.next();
                write!(buf, "\x1b[{};{}H", r.rect.y + 1, r.rect.x + 1)?;
                transmit(&mut buf, id, &png, r.rect.width, r.rect.height, 0)?;
                let slot = Slot { id, hash: r.hash, rect: r.rect, base: d.base };
                if let Some(old) = self.slots.insert(r.key, slot) {
                    delete(&mut buf, old.id)?;
                }
            }
            if let (Some(o), Some(png)) = (job.overlay, d.overlay) {
                let id = self.next();
                write!(buf, "\x1b[{};{}H", o.rect.y + 1, o.rect.x + 1)?;
                transmit(&mut buf, id, &png, o.rect.width, o.rect.height, 1)?;
                if let Some(old) = self.slots.insert(o.key, Slot { id, hash: o.hash, rect: o.rect, base: None }) {
                    delete(&mut buf, old.id)?;
                }
            }
        }
        let stale: Vec<String> = self.slots.keys().filter(|k| !used.contains(*k)).cloned().collect();
        for k in stale {
            if let Some(s) = self.slots.remove(&k) {
                delete(&mut buf, s.id)?;
            }
        }
        if !buf.is_empty() {
            self.bytes_sent += buf.len() as u64;
            out.write_all(&buf)?;
            out.flush()?;
        }
        Ok(())
    }

    fn next(&mut self) -> u32 {
        self.next_id = if self.next_id >= 4_000_000 { 7000 } else { self.next_id + 1 };
        self.next_id
    }

    pub fn clear_all(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.slots.clear();
        out.write_all(b"\x1b_Ga=d,d=A,q=2\x1b\\")?;
        out.flush()
    }
}

/// Opaque RGB PNG: drops the alpha channel tiny-skia would write and lets the filter heuristic
/// pick per-row filters, which matters for these mostly row-uniform images. `scan` applies
/// `chart::scanlines` on the way.
pub fn encode(pm: &Pixmap, scan: bool) -> Vec<u8> {
    let w = pm.width() as usize;
    let mut rgb = Vec::with_capacity(w * pm.height() as usize * 3);
    for (y, row) in pm.data().chunks_exact(w * 4).enumerate() {
        if scan && y % 3 == 2 {
            rgb.extend(row.chunks_exact(4).flat_map(|p| {
                [(p[0] as f32 * 0.78) as u8, (p[1] as f32 * 0.78) as u8, (p[2] as f32 * 0.78) as u8]
            }));
        } else {
            rgb.extend(row.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]));
        }
    }
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, pm.width(), pm.height());
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Balanced);
        if let Ok(mut w) = enc.write_header() {
            let _ = w.write_image_data(&rgb);
        }
    }
    out
}

fn transmit(buf: &mut Vec<u8>, id: u32, png: &[u8], cols: u16, rows: u16, z: i32) -> io::Result<()> {
    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
    let chunks: Vec<&[u8]> = b64.as_bytes().chunks(4096).collect();
    for (i, ch) in chunks.iter().enumerate() {
        let more = if i + 1 < chunks.len() { 1 } else { 0 };
        if i == 0 {
            write!(buf, "\x1b_Ga=T,f=100,t=d,i={id},p=1,c={cols},r={rows},z={z},C=1,q=2,m={more};")?;
        } else {
            write!(buf, "\x1b_Gm={more};")?;
        }
        buf.extend_from_slice(ch);
        buf.extend_from_slice(b"\x1b\\");
    }
    Ok(())
}

fn delete(buf: &mut Vec<u8>, id: u32) -> io::Result<()> {
    write!(buf, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\")
}

fn hash_of(v: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut hs = std::hash::DefaultHasher::new();
    v.hash(&mut hs);
    hs.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::chart::fixtures;

    fn decode(png: &[u8]) -> Vec<u8> {
        let mut d = png::Decoder::new(std::io::Cursor::new(png)).read_info().unwrap();
        let mut px = vec![0; d.output_buffer_size().unwrap()];
        let info = d.next_frame(&mut px).unwrap();
        assert_eq!(info.color_type, png::ColorType::Rgb);
        px.truncate(info.buffer_size());
        px
    }

    fn rgb(pm: &Pixmap) -> Vec<u8> {
        pm.data().chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect()
    }

    fn req(spec: &ChartSpec, cols: u16, rows: u16) -> ImgReq {
        ImgReq { key: "c".into(), rect: Rect::new(3, 2, cols, rows), hash: 1, img: Img::Chart(spec.clone()) }
    }

    /// What the terminal shows: the chart PNG with the cursor PNG pasted over its cells.
    fn shown(spec: &ChartSpec, w: u32, h: u32, cw: u32) -> Vec<u8> {
        let gfx = Gfx::new(true, Some((cw, h)));
        let r = req(spec, (w / cw) as u16, 1);
        let base = gfx.render(&r);
        let mut px = decode(&encode(&base, true));
        if let Some((rect, strip)) = gfx.overlay(&r, &base) {
            let strip = decode(&encode(&strip, false));
            let (x0, sw) = ((rect.x - r.rect.x) as usize * cw as usize, rect.width as usize * cw as usize);
            for y in 0..h as usize {
                let dst = (y * w as usize + x0) * 3;
                px[dst..dst + sw * 3].copy_from_slice(&strip[y * sw * 3..(y + 1) * sw * 3]);
            }
        }
        px
    }

    fn drawn_in(spec: &ChartSpec, w: u32, h: u32) -> Vec<u8> {
        let mut pm = chart::render(spec, w, h);
        chart::draw_cursor(spec, &mut pm);
        chart::scanlines(&mut pm);
        rgb(&pm)
    }

    #[test]
    fn cursor_overlay_matches_drawn_in() {
        let mut n = 0;
        for (name, spec, w, h) in fixtures::charts() {
            if !name.starts_with("small") && !name.starts_with("odd") {
                continue;
            }
            let want = drawn_in(&spec, w, h);
            for cw in (5..=40).filter(|c| w % c == 0) {
                assert!(shown(&spec, w, h, cw) == want, "{name} cell width {cw}");
                n += 1;
            }
        }
        assert!(n > 50);
    }

    #[test]
    fn cursor_is_not_part_of_chart_hash() {
        let (_, mut spec, w, h) = fixtures::charts().remove(0);
        let k = spec.key(w, h);
        spec.cursor = Some(spec.t0 + 10);
        assert_eq!(spec.key(w, h), k);
    }

    #[test]
    fn heat_png_is_lossless() {
        for (name, rows, n, w, h) in fixtures::heats() {
            let pm = chart::render_heat(&rows, n, w, h);
            assert!(decode(&encode(&pm, false)) == rgb(&pm), "{name}");
        }
    }

    #[test]
    fn flush_sends_only_the_cursor_on_hover_move() {
        let (_, mut spec, w, h) = fixtures::charts().into_iter().find(|c| c.0 == "big-cpu-mid").unwrap();
        let mut gfx = Gfx::new(true, Some((10, 20)));
        let (cols, rows) = ((w / 10) as u16, (h / 20) as u16);
        let mut out = vec![];
        gfx.flush(vec![req(&spec, cols, rows)], &mut out).unwrap();
        let full = out.len();
        assert_eq!(gfx.slots.len(), 2);
        spec.cursor = spec.cursor.map(|c| c + 20);
        out.clear();
        gfx.flush(vec![req(&spec, cols, rows)], &mut out).unwrap();
        assert!(out.len() * 10 < full, "{} vs {full}", out.len());
        assert!(String::from_utf8_lossy(&out).contains("z=1"));
        spec.cursor = None;
        out.clear();
        gfx.flush(vec![req(&spec, cols, rows)], &mut out).unwrap();
        assert_eq!(gfx.slots.len(), 1);
        assert!(String::from_utf8_lossy(&out).starts_with("\x1b_Ga=d,d=I"));
    }
}

