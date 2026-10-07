use super::chart::{self, ChartSpec};
use base64::Engine;
use ratatui::layout::Rect;
use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::sync::Arc;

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

    pub fn render(&self, r: &ImgReq) -> tiny_skia::Pixmap {
        let (pw, ph) = (r.rect.width as u32 * self.cell.0, r.rect.height as u32 * self.cell.1);
        match &r.img {
            Img::Chart(spec) => chart::render(spec, pw, ph),
            Img::Heat { rows, ncores } => chart::render_heat(rows, *ncores, pw, ph),
        }
    }

    pub fn flush(&mut self, reqs: Vec<ImgReq>, out: &mut impl Write) -> io::Result<()> {
        let mut buf: Vec<u8> = Vec::new();
        let mut used = HashSet::new();
        for r in reqs {
            if r.rect.width == 0 || r.rect.height == 0 {
                continue;
            }
            used.insert(r.key.clone());
            if let Some(s) = self.slots.get(&r.key) {
                if s.hash == r.hash && s.rect == r.rect {
                    continue;
                }
            }
            let pm = self.render(&r);
            let png = encode(&pm);
            self.next_id = if self.next_id >= 4_000_000 { 7000 } else { self.next_id + 1 };
            let id = self.next_id;
            write!(buf, "\x1b[{};{}H", r.rect.y + 1, r.rect.x + 1)?;
            transmit(&mut buf, id, &png, r.rect.width, r.rect.height)?;
            if let Some(old) = self.slots.insert(r.key, Slot { id, hash: r.hash, rect: r.rect }) {
                delete(&mut buf, old.id)?;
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

    pub fn clear_all(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.slots.clear();
        out.write_all(b"\x1b_Ga=d,d=A,q=2\x1b\\")?;
        out.flush()
    }

    pub fn invalidate(&mut self) {
        for s in self.slots.values_mut() {
            s.hash = 0;
        }
    }
}

/// Opaque RGB PNG: drops the alpha channel tiny-skia would write and lets the filter heuristic
/// pick per-row filters, which matters for these mostly row-uniform images.
pub fn encode(pm: &tiny_skia::Pixmap) -> Vec<u8> {
    let rgb: Vec<u8> = pm.data().chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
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

fn transmit(buf: &mut Vec<u8>, id: u32, png: &[u8], cols: u16, rows: u16) -> io::Result<()> {
    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
    let chunks: Vec<&[u8]> = b64.as_bytes().chunks(4096).collect();
    for (i, ch) in chunks.iter().enumerate() {
        let more = if i + 1 < chunks.len() { 1 } else { 0 };
        if i == 0 {
            write!(buf, "\x1b_Ga=T,f=100,t=d,i={id},p=1,c={cols},r={rows},C=1,q=2,m={more};")?;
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
