pub mod app;
pub mod chart;
pub mod gfx;
pub mod theme;
pub mod views;

use anyhow::Result;
use app::{App, TABS};
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind, MouseEventKind};
use crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{cursor, execute};
use gfx::Gfx;
use ratatui::backend::{CrosstermBackend, TestBackend};
use ratatui::buffer::Buffer;
use ratatui::style::Color;
use ratatui::Terminal;
use std::io::{self, Write};
use std::time::{Duration, Instant};
use theme as t;

const SPLASH: Duration = Duration::from_millis(900);
/// Redraw cadence with no input: blinks, glitch, toast expiry, splash and the scan spinner.
const ANIM: Duration = Duration::from_millis(250);

fn restore() {
    let mut out = io::stdout();
    let _ = out.write_all(b"\x1b_Ga=d,d=A,q=2\x1b\\");
    let _ = execute!(out, DisableMouseCapture, LeaveAlternateScreen, cursor::Show);
    let _ = terminal::disable_raw_mode();
}

pub fn run(gfx_mode: &str, cell: Option<String>) -> Result<()> {
    terminal::enable_raw_mode()?;
    let probe = if gfx_mode == "text" {
        gfx::Probe { kitty: false, cell: None }
    } else {
        gfx::probe()
    };
    let kitty = match gfx_mode {
        "kitty" => true,
        "text" => false,
        _ => probe.kitty,
    };
    let mut out = io::stdout();
    execute!(out, EnterAlternateScreen, EnableMouseCapture, cursor::Hide)?;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        hook(info);
    }));
    let forced = cell.and_then(|c| {
        let (w, h) = c.split_once('x')?;
        Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
    });
    let res = main_loop(Gfx::new(kitty, forced.or(probe.cell)));
    restore();
    res
}

fn main_loop(gfx: Gfx) -> Result<()> {
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    term.clear()?;
    let mut app = App::new(gfx);
    let mut next_tick = Instant::now() + Duration::from_millis(500);
    let mut images_shown = false;
    let mut dirty = true;
    let mut drawn = Instant::now();
    loop {
        let mut out = io::stdout();
        if dirty || drawn.elapsed() >= ANIM {
            out.write_all(b"\x1b[?2026h")?;
            term.draw(|f| {
                if app.started.elapsed() < SPLASH {
                    splash(&app, f.buffer_mut());
                    app.img_reqs.clear();
                } else {
                    views::draw(&mut app, f.buffer_mut());
                }
            })?;
            let reqs = std::mem::take(&mut app.img_reqs);
            if app.gfx.kitty {
                app.gfx.flush(reqs, &mut out)?;
                images_shown = true;
            } else if images_shown {
                app.gfx.clear_all(&mut out)?;
                images_shown = false;
            }
            out.write_all(b"\x1b[?2026l")?;
            out.flush()?;
            dirty = false;
            drawn = Instant::now();
        }

        let now = Instant::now();
        let mut timeout = next_tick.min(drawn + ANIM).saturating_duration_since(now);
        if app.busy() {
            timeout = timeout.min(Duration::from_millis(5));
        }
        if event::poll(timeout)? {
            loop {
                match event::read()? {
                    Event::Key(k) if k.kind != KeyEventKind::Release => {
                        app.on_key(k);
                        dirty = true;
                    }
                    Event::Mouse(m) => {
                        let hover = app.hover_ts;
                        app.on_mouse(m);
                        dirty |= m.kind != MouseEventKind::Moved || app.hover_ts != hover;
                    }
                    Event::Resize(_, _) => {
                        dirty = true;
                        term.autoresize()?;
                        term.clear()?;
                        app.gfx.clear_all(&mut out)?;
                        if let Ok(ws) = crossterm::terminal::window_size() {
                            if ws.width > 0 && ws.columns > 0 && ws.height > 0 && ws.rows > 0 {
                                app.gfx.cell = ((ws.width / ws.columns) as u32, (ws.height / ws.rows) as u32);
                            }
                        }
                    }
                    _ => {}
                }
                if app.quit || !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
        if app.quit {
            break;
        }
        if Instant::now() >= next_tick {
            app.tick();
            app.update_hover();
            dirty = true;
            next_tick += Duration::from_secs(1);
            if next_tick < Instant::now() {
                next_tick = Instant::now() + Duration::from_secs(1);
            }
        }
        if app.poll() {
            app.update_hover();
            dirty = true;
        }
    }
    Ok(())
}

fn splash(app: &App, buf: &mut Buffer) {
    let area = buf.area;
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            buf[(x, y)].set_char(' ').set_bg(t::BG.c());
        }
    }
    let el = app.started.elapsed().as_millis() as usize;
    let art = [
        "███╗   ███╗ ██████╗ ███╗   ██╗",
        "████╗ ████║██╔═══██╗████╗  ██║",
        "██╔████╔██║██║   ██║██╔██╗ ██║",
        "██║╚██╔╝██║██║   ██║██║╚██╗██║",
        "██║ ╚═╝ ██║╚██████╔╝██║ ╚████║",
        "╚═╝     ╚═╝ ╚═════╝ ╚═╝  ╚═══╝",
    ];
    let w = 30u16;
    let x0 = area.width.saturating_sub(w) / 2;
    let y0 = area.height.saturating_sub(16) / 2;
    for (i, line) in art.iter().enumerate() {
        let reveal = (el / 12).saturating_sub(i * 3);
        for (j, ch) in line.chars().enumerate() {
            if j >= reveal || x0 + (j as u16) >= area.right() {
                break;
            }
            let c = t::MAGENTA.mix(t::CYAN, j as f32 / w as f32);
            buf[(x0 + j as u16, y0 + i as u16)].set_char(ch).set_fg(c.c());
        }
    }
    let s = &app.cur;
    let lines = [
        ("graphics link", if app.gfx.kitty { format!("KITTY ▸ {}x{}px cells", app.gfx.cell.0, app.gfx.cell.1) } else { "TEXT MODE".into() }),
        ("cpu topology", format!("{} threads", s.cores.len())),
        ("memory banks", crate::util::fmt_bytes(s.mem_total as f64)),
        ("filesystems", format!("{} mounted", s.fs.len())),
        ("chrono vault", if app.db.is_some() { "LINKED".into() } else { "NO HISTORY YET".into() }),
    ];
    let ly = y0 + 8;
    put(buf, x0.saturating_sub(4), ly - 1, "// NEURAL SYSTEM MONITOR v2.077", t::MUTED);
    for (i, (k, v)) in lines.iter().enumerate() {
        if el < 200 + i * 110 {
            break;
        }
        let y = ly + 1 + i as u16;
        let dots = ".".repeat(22 - k.len());
        put(buf, x0.saturating_sub(4), y, &format!("> {k} {dots} "), t::FAINT);
        put(buf, x0 + 22, y, v, t::GREEN);
    }
}

fn put(buf: &mut Buffer, x: u16, y: u16, s: &str, c: t::Rgb) {
    if y < buf.area.bottom() && x < buf.area.right() {
        let w = buf.area.right() - x;
        buf.set_stringn(x, y, s, w as usize, ratatui::style::Style::default().fg(c.c()).bg(t::BG.c()));
    }
}

// ------------------------------------------------------------------ screenshot (dev aid)

pub fn shot(tab: usize, out: &str, cols: u16, rows: u16) -> Result<()> {
    let cell = std::env::var("MON_SHOT_CELL")
        .ok()
        .and_then(|c| {
            let (w, h) = c.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        })
        .unwrap_or((10u32, 20u32));
    let mut app = App::new(Gfx::new(true, Some(cell)));
    std::thread::sleep(Duration::from_millis(1000));
    app.tick();
    app.settle();
    app.started = Instant::now() - Duration::from_secs(10);
    app.set_tab(TABS[tab.clamp(1, 7) - 1].0);
    if let Ok(r) = std::env::var("MON_SHOT_RANGE") {
        if let Some(i) = app::RANGES.iter().position(|x| x.label == r) {
            app.range = i;
            app.refresh_series(true);
        }
    }
    if std::env::var("MON_SHOT_TEXT").is_ok() {
        app.gfx.kitty = false;
    }
    let mut term = Terminal::new(TestBackend::new(cols, rows))?;
    term.draw(|f| views::draw(&mut app, f.buffer_mut()))?;
    if let Ok(h) = std::env::var("MON_SHOT_HOVER") {
        let v: Vec<u16> = h.split(',').filter_map(|v| v.parse().ok()).collect();
        if v.len() == 2 {
            app.mouse = Some((v[0], v[1]));
            app.update_hover();
            term.draw(|f| views::draw(&mut app, f.buffer_mut()))?;
        }
    }
    let buf = term.backend().buffer().clone();
    let (cw, ch) = cell;
    let mut pm = tiny_skia::Pixmap::new(cols as u32 * cw, rows as u32 * ch).unwrap();
    let reg = std::fs::read("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf")?;
    let bold = std::fs::read("/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf").unwrap_or(reg.clone());
    let fr = fontdue::Font::from_bytes(reg, fontdue::FontSettings::default()).map_err(anyhow::Error::msg)?;
    let fb = fontdue::Font::from_bytes(bold, fontdue::FontSettings::default()).map_err(anyhow::Error::msg)?;
    let px = 16.0;
    let lm = fr.horizontal_line_metrics(px).unwrap();
    let baseline = ((ch as f32 - (lm.ascent - lm.descent)) / 2.0 + lm.ascent).round() as i32;
    let rgb = |c: Color, d: t::Rgb| match c {
        Color::Rgb(r, g, b) => t::Rgb(r, g, b),
        _ => d,
    };
    let w = pm.width() as usize;
    let data = pm.data_mut();
    for y in 0..rows {
        for x in 0..cols {
            let c = &buf[(x, y)];
            let bg = rgb(c.bg, t::BG);
            let fg = rgb(c.fg, t::TEXT);
            for py in 0..ch {
                for px_ in 0..cw {
                    let i = (((y as u32 * ch + py) as usize) * w + (x as u32 * cw + px_) as usize) * 4;
                    data[i..i + 4].copy_from_slice(&[bg.0, bg.1, bg.2, 255]);
                }
            }
            let sym = c.symbol().chars().next().unwrap_or(' ');
            if sym == ' ' {
                continue;
            }
            let font = if c.modifier.contains(ratatui::style::Modifier::BOLD) { &fb } else { &fr };
            let (m, bmp) = font.rasterize(sym, px);
            let gx = x as i32 * cw as i32 + m.xmin;
            let gy = y as i32 * ch as i32 + baseline - m.height as i32 - m.ymin;
            for by in 0..m.height {
                for bx in 0..m.width {
                    let a = bmp[by * m.width + bx] as f32 / 255.0;
                    let (px_x, px_y) = (gx + bx as i32, gy + by as i32);
                    if a <= 0.0 || px_x < 0 || px_y < 0 || px_x as usize >= w || px_y as u32 >= rows as u32 * ch {
                        continue;
                    }
                    let i = (px_y as usize * w + px_x as usize) * 4;
                    for k in 0..3 {
                        let f = [fg.0, fg.1, fg.2][k] as f32;
                        data[i + k] = (data[i + k] as f32 * (1.0 - a) + f * a) as u8;
                    }
                }
            }
        }
    }
    let reqs = std::mem::take(&mut app.img_reqs);
    let mut total_png = 0;
    let sizes = std::env::var("MON_SHOT_SIZES").is_ok();
    for r in &reqs {
        let t0 = Instant::now();
        let base = app.gfx.render(r);
        let render = t0.elapsed();
        let scan = matches!(r.img, gfx::Img::Chart(_));
        let t0 = Instant::now();
        let sz = gfx::encode(&base, scan).len();
        if sizes {
            println!(
                "  {:<10} {}x{}px  {:>7} bytes  render {:?}  encode {:?}",
                r.key,
                base.width(),
                base.height(),
                sz,
                render,
                t0.elapsed()
            );
        }
        total_png += sz;
        let mut img = base.clone();
        if scan {
            chart::scanlines(&mut img);
        }
        let mut layers = vec![(r.rect, img)];
        let t0 = Instant::now();
        if let Some((rect, strip)) = app.gfx.overlay(r, &base) {
            let sz = gfx::encode(&strip, false).len();
            if sizes {
                let key = format!("{}#cursor", r.key);
                println!("  {:<10} {}x{}px  {:>7} bytes  render+encode {:?}", key, strip.width(), strip.height(), sz, t0.elapsed());
            }
            layers.push((rect, strip));
        }
        for (rect, img) in layers {
            pm.draw_pixmap(
                (rect.x as u32 * cw) as i32,
                (rect.y as u32 * ch) as i32,
                img.as_ref(),
                &tiny_skia::PixmapPaint::default(),
                tiny_skia::Transform::identity(),
                None,
            );
        }
    }
    pm.save_png(out)?;
    println!("wrote {out}  ({} images, {} bytes of PNG per full refresh)", reqs.len(), total_png);
    Ok(())
}
