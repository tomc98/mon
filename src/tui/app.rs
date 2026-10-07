use super::chart::Series;
use super::gfx::{Gfx, ImgReq};
use super::theme::Rgb;
use crate::collect::{Collector, Sample};
use crate::scan::{self, Scan};
use crate::store::{self, Point, ProcPeak, Record, TIERS};
use crate::util::{self, now};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use rusqlite::Connection;
use std::collections::{HashMap, VecDeque};
use std::process::Child;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Overview,
    Cpu,
    Mem,
    Disk,
    Net,
    Procs,
    Records,
}

pub const TABS: [(Tab, &str); 7] = [
    (Tab::Overview, "OVERVIEW"),
    (Tab::Cpu, "CPU"),
    (Tab::Mem, "MEMORY"),
    (Tab::Disk, "DISK"),
    (Tab::Net, "NETWORK"),
    (Tab::Procs, "PROCESSES"),
    (Tab::Records, "RECORDS"),
];

pub struct Range {
    pub label: &'static str,
    pub span: i64,
    pub tier: &'static str,
}

pub const RANGES: [Range; 10] = [
    Range { label: "1M", span: 60, tier: "s1" },
    Range { label: "5M", span: 300, tier: "s1" },
    Range { label: "15M", span: 900, tier: "s1" },
    Range { label: "1H", span: 3600, tier: "s1" },
    Range { label: "6H", span: 21600, tier: "m1" },
    Range { label: "1D", span: 86400, tier: "m1" },
    Range { label: "1W", span: 604800, tier: "m1" },
    Range { label: "1MO", span: 2592000, tier: "m15" },
    Range { label: "1Y", span: 31536000, tier: "h1" },
    Range { label: "ALL", span: 0, tier: "d1" },
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortKey {
    Pid,
    User,
    Name,
    Cpu,
    Mem,
    Threads,
    Read,
    Write,
    Age,
    Count,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    Tab(Tab),
    Range(usize),
    Live,
    PanBack,
    PanFwd,
    Chart(Tab),
    ProcRow(i32),
    GroupRow(String),
    ProcSort(SortKey),
    ProcGroup,
    ProcFilter,
    Kill(i32, bool),
    KillConfirm,
    ModalClose,
    Mount(usize),
    DiskRow(usize),
    DiskCrumb(usize),
    DiskEnter(String),
    Rescan,
    Gfx,
    Help,
    Install,
    Scale,
    ProcJump(String),
    Nop,
}

pub enum Modal {
    Help,
    Kill { pid: i32, name: String, sig9: bool },
}

pub struct DiskView {
    pub mount: usize,
    pub path: Vec<String>,
    pub sel: usize,
    pub scroll: usize,
    pub scans: HashMap<String, (Scan, Option<Scan>, Option<Scan>)>,
    pub loaded: Option<Instant>,
    pub scanning: Option<(Child, Instant)>,
}

pub struct App {
    pub tab: Tab,
    pub range: usize,
    pub pan: i64,
    pub fixed_scale: bool,
    pub gfx: Gfx,
    pub col: Collector,
    pub cur: Sample,
    pub live: VecDeque<Point>,
    pub cores: VecDeque<Vec<f32>>,
    pub cores_arc: Arc<Vec<Vec<f32>>>,
    pub proc_hist: HashMap<i32, VecDeque<(f64, u64)>>,
    pub series: Arc<Series>,
    series_key: (usize, i64),
    series_at: Instant,
    version: u64,
    pub db: Option<Connection>,
    db_tried: Instant,
    pub db_last: Option<i64>,
    pub db_size: u64,
    pub first_ts: Option<i64>,
    pub records: HashMap<String, Record>,
    pub window_peaks: HashMap<(String, &'static str), (f64, i64, String)>,
    pub peaks: Vec<ProcPeak>,
    pub trend: Vec<Point>,
    pub tier_counts: Vec<(String, i64, Option<i64>)>,
    pub scan_count: i64,
    records_at: Option<Instant>,
    pub hits: Vec<(Rect, Hit)>,
    pub chart_rects: Vec<(Rect, i64, i64)>,
    pub img_reqs: Vec<ImgReq>,
    pub mouse: Option<(u16, u16)>,
    pub hover_ts: Option<i64>,
    drag: Option<(u16, i64, u16)>,
    last_click: Option<(Instant, Hit)>,
    pub sort: SortKey,
    pub sort_desc: bool,
    pub group: bool,
    pub filter: String,
    pub filter_edit: bool,
    pub sel_pid: Option<i32>,
    pub sel_group: Option<String>,
    pub proc_scroll: usize,
    pub proc_rows_visible: usize,
    pub disk: DiskView,
    pub modal: Option<Modal>,
    pub toast: Option<(String, Instant, Rgb)>,
    pub quit: bool,
    pub started: Instant,
    pub frame: u64,
    tick_ts: i64,
}

pub fn contains(r: Rect, x: u16, y: u16) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

impl App {
    pub fn new(gfx: Gfx) -> Self {
        let mut col = Collector::new(true);
        let cur = col.sample();
        let mut a = App {
            tab: Tab::Overview,
            range: 1,
            pan: 0,
            fixed_scale: false,
            gfx,
            col,
            cur,
            live: VecDeque::new(),
            cores: VecDeque::new(),
            cores_arc: Arc::new(vec![]),
            proc_hist: HashMap::new(),
            series: Arc::new(Series { version: 0, step: 1, pts: vec![] }),
            series_key: (usize::MAX, 0),
            series_at: Instant::now(),
            version: 1,
            db: None,
            db_tried: Instant::now() - Duration::from_secs(60),
            db_last: None,
            db_size: 0,
            first_ts: None,
            records: HashMap::new(),
            window_peaks: HashMap::new(),
            peaks: vec![],
            trend: vec![],
            tier_counts: vec![],
            scan_count: 0,
            records_at: None,
            hits: vec![],
            chart_rects: vec![],
            img_reqs: vec![],
            mouse: None,
            hover_ts: None,
            drag: None,
            last_click: None,
            sort: SortKey::Cpu,
            sort_desc: true,
            group: false,
            filter: String::new(),
            filter_edit: false,
            sel_pid: None,
            sel_group: None,
            proc_scroll: 0,
            proc_rows_visible: 20,
            disk: DiskView {
                mount: 0,
                path: vec![],
                sel: 0,
                scroll: 0,
                scans: HashMap::new(),
                loaded: None,
                scanning: None,
            },
            modal: None,
            toast: None,
            quit: false,
            started: Instant::now(),
            frame: 0,
            tick_ts: now(),
        };
        a.cores = util::read_cores().into();
        a.cores_arc = Arc::new(a.cores.iter().cloned().collect());
        a.open_db();
        a
    }

    pub fn open_db(&mut self) {
        if self.db.is_some() || self.db_tried.elapsed() < Duration::from_secs(10) {
            return;
        }
        self.db_tried = Instant::now();
        let p = util::db_path();
        if p.exists() {
            self.db = store::open_ro(&p).ok();
            if let Some(db) = &self.db {
                self.first_ts = store::first_ts(db);
            }
        }
    }

    pub fn logger_online(&self) -> bool {
        self.db_last.is_some_and(|t| now() - t <= 5)
    }

    pub fn toast(&mut self, msg: impl Into<String>, c: Rgb) {
        self.toast = Some((msg.into(), Instant::now(), c));
    }

    /// Take a fresh sample. Called once per second.
    pub fn tick(&mut self) {
        self.tick_ts = now();
        let s = self.col.sample();
        let p = Point::from_vals(s.ts as i64, s.vals, s.top_cpu(), s.top_mem());
        if self.live.back().is_none_or(|l| l.ts != p.ts) {
            self.live.push_back(p);
        }
        while self.live.len() > 3600 {
            self.live.pop_front();
        }
        self.cores.push_back(s.cores.iter().map(|&v| v as f32).collect());
        while self.cores.len() > 600 {
            self.cores.pop_front();
        }
        self.cores_arc = Arc::new(self.cores.iter().cloned().collect());
        let mut alive = std::collections::HashSet::new();
        for p in &s.procs {
            alive.insert(p.pid);
            let h = self.proc_hist.entry(p.pid).or_default();
            h.push_back((p.cpu, p.rss));
            while h.len() > 180 {
                h.pop_front();
            }
        }
        self.proc_hist.retain(|k, _| alive.contains(k));
        self.cur = s;

        self.open_db();
        if let Some(db) = &self.db {
            self.db_last = store::last_ts(db, "s1");
            let p = util::db_path();
            self.db_size = ["", "-wal"]
                .iter()
                .filter_map(|s| std::fs::metadata(format!("{}{s}", p.display())).ok())
                .map(|m| m.len())
                .sum();
        }
        if let Some((ch, _)) = self.disk.scanning.as_mut() {
            if !matches!(ch.try_wait(), Ok(None)) {
                self.disk.scanning = None;
                self.disk.loaded = None;
                self.toast("disk scan complete", super::theme::GREEN);
            }
        }
        self.refresh_series(false);
    }

    /// How often a live chart actually needs to move: about one pixel column's worth of time.
    pub fn refresh_secs(&self) -> i64 {
        let r = &RANGES[self.range];
        if r.span > 0 { (r.span / 900).clamp(1, 60) } else { 300 }
    }

    pub fn window(&self) -> (i64, i64) {
        let r = &RANGES[self.range];
        let q = self.refresh_secs();
        let t1 = (self.tick_ts - self.pan).div_euclid(q) * q;
        let span = if r.span > 0 {
            r.span
        } else {
            let first = self.first_ts.unwrap_or(t1 - 86400);
            (t1 - first).max(86400)
        };
        (t1 - span, t1)
    }

    pub fn span(&self) -> i64 {
        let (a, b) = self.window();
        b - a
    }

    pub fn refresh_series(&mut self, force: bool) {
        let r = &RANGES[self.range];
        let key = (self.range, self.pan);
        let every = Duration::from_millis(if r.tier == "s1" { self.refresh_secs() as u64 * 1000 - 100 } else { 20_000 });
        if !force && key == self.series_key && self.series_at.elapsed() < every {
            return;
        }
        let (t0, t1) = self.window();
        let step = TIERS[store::tier_idx(r.tier)].secs;
        let mut pts = match &self.db {
            Some(db) => store::read_points(db, r.tier, t0 - step, t1).unwrap_or_default(),
            None => vec![],
        };
        // Fill from the in-process sampler wherever the logger has no data yet.
        let last = pts.last().map(|p| p.ts).unwrap_or(i64::MIN);
        if step == 1 {
            pts.extend(self.live.iter().filter(|p| p.ts > last && p.ts >= t0 && p.ts <= t1).cloned());
        } else if pts.is_empty() && !self.live.is_empty() {
            let mut acc = store::Accum::new();
            for p in &self.live {
                let b = store::bucket(p.ts, step);
                if acc.bucket != b {
                    if acc.n > 0 {
                        pts.push(acc.point());
                    }
                    acc = store::Accum::new();
                    acc.bucket = b;
                }
                acc.add(&p.avg, &(p.top_cpu.clone(), p.top_cpu_v), &(p.top_mem.clone(), p.top_mem_v));
            }
            if acc.n > 0 {
                pts.push(acc.point());
            }
        }
        let same = key == self.series_key
            && self.series.pts.len() == pts.len()
            && self.series.pts.first().map(|p| p.ts) == pts.first().map(|p| p.ts)
            && self.series.pts.last().map(|p| (p.ts, p.avg[0].to_bits())) == pts.last().map(|p| (p.ts, p.avg[0].to_bits()));
        if !same {
            self.version += 1;
            self.series = Arc::new(Series { version: self.version, step, pts });
        }
        self.series_key = key;
        self.series_at = Instant::now();
    }

    pub fn refresh_records(&mut self) {
        if self.records_at.is_some_and(|t| t.elapsed() < Duration::from_secs(30)) {
            return;
        }
        self.records_at = Some(Instant::now());
        let Some(db) = &self.db else { return };
        self.records = store::load_records(db).unwrap_or_default();
        self.peaks = store::load_proc_peaks(db).unwrap_or_default();
        self.tier_counts = store::tier_counts(db);
        self.trend = store::read_points(db, "m15", now() - 7 * 86400, now()).unwrap_or_default();
        if self.trend.len() < 30 {
            self.trend = store::read_points(db, "m1", now() - 86400, now()).unwrap_or_default();
        }
        if self.trend.len() < 30 {
            self.trend = store::read_points(db, "s1", now() - 3600, now()).unwrap_or_default();
        }
        self.scan_count = db
            .query_row("SELECT count(*) FROM disk_scans", [], |r| r.get(0))
            .unwrap_or(0);
        let n = now();
        self.window_peaks.clear();
        for m in crate::metrics::METRICS.iter() {
            for (w, tier, since) in [
                ("1H", "s1", n - 3600),
                ("24H", "m1", n - 86400),
                ("7D", "m1", n - 7 * 86400),
                ("30D", "m15", n - 30 * 86400),
            ] {
                if let Some(v) = store::window_peak(db, tier, m.key, since) {
                    self.window_peaks.insert((m.key.to_string(), w), v);
                }
            }
        }
    }

    pub fn load_scans(&mut self) {
        if self.disk.loaded.is_some_and(|t| t.elapsed() < Duration::from_secs(300)) {
            return;
        }
        self.disk.loaded = Some(Instant::now());
        let Some(db) = &self.db else { return };
        self.disk.scans.clear();
        for f in &self.cur.fs {
            if let Some(l) = scan::latest(db, &f.mount) {
                let d1 = scan::nearest_before(db, &f.mount, l.ts - 20 * 3600);
                let d7 = scan::nearest_before(db, &f.mount, l.ts - 6 * 86400);
                self.disk.scans.insert(f.mount.clone(), (l, d1, d7));
            }
        }
    }

    pub fn start_scan(&mut self) {
        if self.disk.scanning.is_some() {
            return;
        }
        let root = self.cur.fs.get(self.disk.mount).map(|f| f.mount.clone()).unwrap_or("/".into());
        let exe = std::env::current_exe().unwrap_or_else(|_| "mon".into());
        match std::process::Command::new(exe)
            .args(["scan", "--store", &root])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(ch) => {
                self.disk.scanning = Some((ch, Instant::now()));
                self.toast(format!("scanning {root} …"), super::theme::CYAN);
                if self.db.is_none() {
                    self.db_tried = Instant::now() - Duration::from_secs(60);
                }
            }
            Err(e) => self.toast(format!("scan failed: {e}"), super::theme::RED),
        }
    }

    fn set_range(&mut self, r: usize) {
        let old_span = self.span();
        self.range = r.min(RANGES.len() - 1);
        if self.pan > 0 {
            // keep the right edge roughly stable relative to the window size
            self.pan = (self.pan as f64 * self.span() as f64 / old_span.max(1) as f64) as i64;
        }
        self.refresh_series(true);
        self.gfx.invalidate();
    }

    fn pan_by(&mut self, frac: f64) {
        let d = (self.span() as f64 * frac) as i64;
        self.pan = (self.pan + d).max(0);
        self.refresh_series(true);
    }

    pub fn set_tab(&mut self, t: Tab) {
        self.tab = t;
        self.modal = None;
        self.filter_edit = false;
    }

    fn install(&mut self) {
        let exe = std::env::current_exe().unwrap_or_else(|_| "mon".into());
        match std::process::Command::new(exe).arg("install").output() {
            Ok(o) if o.status.success() => {
                self.toast("logger installed — recording history", super::theme::GREEN);
                self.db_tried = Instant::now() - Duration::from_secs(60);
            }
            Ok(o) => self.toast(
                format!("install failed: {}", String::from_utf8_lossy(&o.stderr).trim()),
                super::theme::RED,
            ),
            Err(e) => self.toast(format!("install failed: {e}"), super::theme::RED),
        }
    }

    // ---------- processes ----------

    pub fn visible_procs(&self) -> Vec<&crate::collect::Proc> {
        let f = self.filter.to_lowercase();
        let mut v: Vec<&crate::collect::Proc> = self
            .cur
            .procs
            .iter()
            .filter(|p| {
                f.is_empty()
                    || p.name.to_lowercase().contains(&f)
                    || p.cmd.to_lowercase().contains(&f)
                    || p.user.to_lowercase().contains(&f)
                    || p.pid.to_string() == f
            })
            .collect();
        let k = self.sort;
        v.sort_by(|a, b| {
            let o = match k {
                SortKey::Pid => a.pid.cmp(&b.pid),
                SortKey::User => a.user.cmp(&b.user),
                SortKey::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortKey::Cpu => a.cpu.total_cmp(&b.cpu).then(a.rss.cmp(&b.rss)),
                SortKey::Mem | SortKey::Count => a.rss.cmp(&b.rss),
                SortKey::Threads => a.threads.cmp(&b.threads),
                SortKey::Read => a.read_bps.total_cmp(&b.read_bps),
                SortKey::Write => a.write_bps.total_cmp(&b.write_bps),
                SortKey::Age => b.start.cmp(&a.start),
            };
            if self.sort_desc { o.reverse() } else { o }
        });
        v
    }

    pub fn visible_groups(&self) -> Vec<GroupRow> {
        let mut map: HashMap<String, GroupRow> = HashMap::new();
        for p in self.visible_procs() {
            let g = map.entry(p.name.clone()).or_insert_with(|| GroupRow {
                name: p.name.clone(),
                ..Default::default()
            });
            g.count += 1;
            g.cpu += p.cpu;
            g.rss += p.rss;
            g.threads += p.threads as u64;
            g.read += p.read_bps;
            g.write += p.write_bps;
            g.oldest = if g.oldest == 0 { p.start } else { g.oldest.min(p.start) };
            g.users.insert(p.user.clone());
        }
        let mut v: Vec<GroupRow> = map.into_values().collect();
        let k = self.sort;
        v.sort_by(|a, b| {
            let o = match k {
                SortKey::Name | SortKey::Pid | SortKey::User => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortKey::Cpu => a.cpu.total_cmp(&b.cpu),
                SortKey::Mem => a.rss.cmp(&b.rss),
                SortKey::Count => a.count.cmp(&b.count),
                SortKey::Threads => a.threads.cmp(&b.threads),
                SortKey::Read => a.read.total_cmp(&b.read),
                SortKey::Write => a.write.total_cmp(&b.write),
                SortKey::Age => b.oldest.cmp(&a.oldest),
            };
            if self.sort_desc { o.reverse() } else { o }
        });
        v
    }

    fn proc_keys(&self) -> Vec<Hit> {
        if self.group {
            self.visible_groups().into_iter().map(|g| Hit::GroupRow(g.name)).collect()
        } else {
            self.visible_procs().into_iter().map(|p| Hit::ProcRow(p.pid)).collect()
        }
    }

    fn proc_sel_index(&self, keys: &[Hit]) -> Option<usize> {
        keys.iter().position(|k| match k {
            Hit::ProcRow(p) => Some(*p) == self.sel_pid,
            Hit::GroupRow(n) => Some(n) == self.sel_group.as_ref(),
            _ => false,
        })
    }

    fn proc_move(&mut self, d: i64) {
        let keys = self.proc_keys();
        if keys.is_empty() {
            return;
        }
        let i = self.proc_sel_index(&keys).map(|i| i as i64 + d).unwrap_or(0);
        let i = i.clamp(0, keys.len() as i64 - 1) as usize;
        self.select_proc(&keys[i]);
        if i < self.proc_scroll {
            self.proc_scroll = i;
        } else if i >= self.proc_scroll + self.proc_rows_visible {
            self.proc_scroll = i + 1 - self.proc_rows_visible;
        }
    }

    fn select_proc(&mut self, h: &Hit) {
        match h {
            Hit::ProcRow(p) => self.sel_pid = Some(*p),
            Hit::GroupRow(n) => self.sel_group = Some(n.clone()),
            _ => {}
        }
    }

    fn sort_by(&mut self, k: SortKey) {
        if self.sort == k {
            self.sort_desc = !self.sort_desc;
        } else {
            self.sort = k;
            self.sort_desc = !matches!(k, SortKey::Name | SortKey::User | SortKey::Pid);
        }
    }

    fn ask_kill(&mut self, sig9: bool) {
        let target = if self.group { None } else { self.sel_pid };
        if let Some(pid) = target {
            let name = self.cur.procs.iter().find(|p| p.pid == pid).map(|p| p.name.clone()).unwrap_or_default();
            self.modal = Some(Modal::Kill { pid, name, sig9 });
        } else {
            self.toast("select a single process to kill (group view is off: g)", super::theme::ORANGE);
        }
    }

    fn do_kill(&mut self) {
        if let Some(Modal::Kill { pid, name, sig9 }) = self.modal.take() {
            let sig = if sig9 { libc::SIGKILL } else { libc::SIGTERM };
            let r = unsafe { libc::kill(pid, sig) };
            if r == 0 {
                self.toast(
                    format!("sent {} to {name} ({pid})", if sig9 { "SIGKILL" } else { "SIGTERM" }),
                    super::theme::GREEN,
                );
            } else {
                let e = std::io::Error::last_os_error();
                self.toast(format!("kill {pid} failed: {e}"), super::theme::RED);
            }
        }
    }

    // ---------- disk ----------

    pub fn disk_root(&self) -> Option<&str> {
        self.cur.fs.get(self.disk.mount).map(|f| f.mount.as_str())
    }

    pub fn disk_children(&self) -> Vec<scan::Node> {
        let Some(root) = self.disk_root() else { return vec![] };
        let Some((s, _, _)) = self.disk.scans.get(root) else { return vec![] };
        s.tree.at(&self.disk.path).map(|n| n.children.clone()).unwrap_or_default()
    }

    fn disk_enter(&mut self, name: &str) {
        let kids = self.disk_children();
        if kids.iter().any(|c| c.name == name && c.dir && !c.other && !c.children.is_empty()) {
            self.disk.path.push(name.to_string());
            self.disk.sel = 0;
            self.disk.scroll = 0;
        }
    }

    fn disk_up(&mut self) {
        if let Some(n) = self.disk.path.pop() {
            let kids = self.disk_children();
            self.disk.sel = kids.iter().position(|c| c.name == n).unwrap_or(0);
            self.disk.scroll = self.disk.sel.saturating_sub(3);
        }
    }

    // ---------- input ----------

    pub fn on_key(&mut self, k: KeyEvent) {
        if k.modifiers.contains(KeyModifiers::CONTROL) && k.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        if let Some(m) = &self.modal {
            match (m, k.code) {
                (Modal::Kill { .. }, KeyCode::Char('y') | KeyCode::Enter) => self.do_kill(),
                _ => self.modal = None,
            }
            return;
        }
        if self.filter_edit {
            match k.code {
                KeyCode::Esc => {
                    self.filter.clear();
                    self.filter_edit = false;
                }
                KeyCode::Enter => self.filter_edit = false,
                KeyCode::Backspace => {
                    self.filter.pop();
                }
                KeyCode::Char(c) => self.filter.push(c),
                _ => {}
            }
            self.proc_scroll = 0;
            return;
        }
        let tab = self.tab;
        match k.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Esc if tab == Tab::Disk && !self.disk.path.is_empty() => self.disk_up(),
            KeyCode::Esc if tab == Tab::Procs && !self.filter.is_empty() => self.filter.clear(),
            KeyCode::Esc => {}
            KeyCode::Char(c @ '1'..='7') => self.set_tab(TABS[(c as u8 - b'1') as usize].0),
            KeyCode::Tab => {
                let i = TABS.iter().position(|t| t.0 == tab).unwrap_or(0);
                self.set_tab(TABS[(i + 1) % TABS.len()].0);
            }
            KeyCode::BackTab => {
                let i = TABS.iter().position(|t| t.0 == tab).unwrap_or(0);
                self.set_tab(TABS[(i + TABS.len() - 1) % TABS.len()].0);
            }
            KeyCode::Char('[') | KeyCode::Char('-') => self.set_range(self.range + 1),
            KeyCode::Char(']') | KeyCode::Char('+') | KeyCode::Char('=') => {
                self.set_range(self.range.saturating_sub(1))
            }
            KeyCode::Left | KeyCode::Char('h') => self.pan_by(0.25),
            KeyCode::Right | KeyCode::Char('l') => self.pan_by(-0.25),
            KeyCode::End | KeyCode::Char('L') => {
                self.pan = 0;
                self.refresh_series(true);
            }
            KeyCode::Char('y') => {
                self.fixed_scale = !self.fixed_scale;
                self.toast(
                    if self.fixed_scale { "y-axis: fixed (0-100% / total)" } else { "y-axis: auto-scale" },
                    super::theme::CYAN,
                );
            }
            KeyCode::Char('G') => self.toggle_gfx(),
            KeyCode::Char('?') => self.modal = Some(Modal::Help),
            KeyCode::Char('I') => self.install(),
            _ => match tab {
                Tab::Procs => self.proc_key(k),
                Tab::Disk => self.disk_key(k),
                _ => {}
            },
        }
    }

    fn toggle_gfx(&mut self) {
        self.gfx.kitty = !self.gfx.kitty;
        self.toast(
            if self.gfx.kitty { "graphics: kitty images" } else { "graphics: text cells" },
            super::theme::CYAN,
        );
    }

    fn proc_key(&mut self, k: KeyEvent) {
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => self.proc_move(-1),
            KeyCode::Down | KeyCode::Char('j') => self.proc_move(1),
            KeyCode::PageUp => self.proc_move(-(self.proc_rows_visible as i64)),
            KeyCode::PageDown => self.proc_move(self.proc_rows_visible as i64),
            KeyCode::Home => self.proc_move(-100000),
            KeyCode::Char('/') => self.filter_edit = true,
            KeyCode::Char('g') => {
                self.group = !self.group;
                self.proc_scroll = 0;
            }
            KeyCode::Char('c') => self.sort_by(SortKey::Cpu),
            KeyCode::Char('m') => self.sort_by(SortKey::Mem),
            KeyCode::Char('p') => self.sort_by(SortKey::Pid),
            KeyCode::Char('n') => self.sort_by(SortKey::Name),
            KeyCode::Char('w') => self.sort_by(SortKey::Write),
            KeyCode::Char('a') => self.sort_by(SortKey::Age),
            KeyCode::Char('r') => self.sort_desc = !self.sort_desc,
            KeyCode::Char('K') => self.ask_kill(false),
            KeyCode::Char('X') => self.ask_kill(true),
            _ => {}
        }
    }

    fn disk_key(&mut self, k: KeyEvent) {
        let n = self.disk_children().len();
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => self.disk.sel = self.disk.sel.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.disk.sel = (self.disk.sel + 1).min(n.saturating_sub(1)),
            KeyCode::Enter => {
                if let Some(c) = self.disk_children().get(self.disk.sel) {
                    let name = c.name.clone();
                    self.disk_enter(&name);
                }
            }
            KeyCode::Backspace => self.disk_up(),
            KeyCode::Char('m') => {
                self.disk.mount = (self.disk.mount + 1) % self.cur.fs.len().max(1);
                self.disk.path.clear();
                self.disk.sel = 0;
            }
            KeyCode::Char('R') | KeyCode::Char('r') => self.start_scan(),
            _ => {}
        }
    }

    fn hit_at(&self, x: u16, y: u16) -> Option<Hit> {
        self.hits.iter().rev().find(|(r, _)| contains(*r, x, y)).map(|(_, h)| h.clone())
    }

    fn chart_at(&self, x: u16, y: u16) -> Option<(Rect, i64, i64)> {
        self.chart_rects.iter().find(|(r, _, _)| contains(*r, x, y)).copied()
    }

    pub fn on_mouse(&mut self, m: MouseEvent) {
        let (x, y) = (m.column, m.row);
        match m.kind {
            MouseEventKind::Moved => {
                self.mouse = Some((x, y));
                self.update_hover();
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.mouse = Some((x, y));
                let hit = self.hit_at(x, y);
                let double = match (&self.last_click, &hit) {
                    (Some((t, h)), Some(h2)) => t.elapsed() < Duration::from_millis(400) && h == h2,
                    _ => false,
                };
                if let Some(h) = hit.clone() {
                    self.last_click = Some((Instant::now(), h.clone()));
                    self.click(h, double);
                } else if self.modal.is_some() {
                    self.modal = None;
                } else if let Some((r, _, _)) = self.chart_at(x, y) {
                    self.drag = Some((x, self.pan, r.width));
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some((x0, pan0, w)) = self.drag {
                    let dx = x as i64 - x0 as i64;
                    let pan = (pan0 + dx * self.span() / w.max(1) as i64).max(0);
                    if pan != self.pan {
                        self.pan = pan;
                        self.refresh_series(true);
                    }
                }
                self.mouse = Some((x, y));
            }
            MouseEventKind::Up(_) => self.drag = None,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = m.kind == MouseEventKind::ScrollUp;
                if self.chart_at(x, y).is_some() {
                    self.set_range(if up { self.range.saturating_sub(1) } else { self.range + 1 });
                } else if self.tab == Tab::Procs {
                    self.proc_move(if up { -3 } else { 3 });
                } else if self.tab == Tab::Disk {
                    let n = self.disk_children().len();
                    self.disk.sel = if up {
                        self.disk.sel.saturating_sub(1)
                    } else {
                        (self.disk.sel + 1).min(n.saturating_sub(1))
                    };
                }
            }
            _ => {}
        }
    }

    pub fn update_hover(&mut self) {
        self.hover_ts = None;
        if let Some((x, y)) = self.mouse {
            if let Some((r, t0, t1)) = self.chart_at(x, y) {
                let frac = (x - r.x) as f64 / r.width.max(1) as f64 + 0.5 / r.width.max(1) as f64;
                let ts = t0 + ((t1 - t0) as f64 * frac) as i64;
                // snap to series resolution so hover only re-renders on a real change
                let step = (self.span() / (r.width as i64 * self.gfx.cell.0 as i64).max(1)).max(self.series.step);
                self.hover_ts = Some(ts.div_euclid(step) * step);
            }
        }
    }

    fn click(&mut self, h: Hit, double: bool) {
        match h {
            Hit::Tab(t) | Hit::Chart(t) => self.set_tab(t),
            Hit::Range(i) => self.set_range(i),
            Hit::Live => {
                self.pan = 0;
                self.refresh_series(true);
            }
            Hit::PanBack => self.pan_by(0.25),
            Hit::PanFwd => self.pan_by(-0.25),
            Hit::ProcRow(_) | Hit::GroupRow(_) => {
                if double {
                    if let Hit::GroupRow(n) = &h {
                        self.filter = n.clone();
                        self.group = false;
                        self.proc_scroll = 0;
                    }
                }
                self.select_proc(&h);
            }
            Hit::ProcSort(k) => self.sort_by(k),
            Hit::ProcGroup => {
                self.group = !self.group;
                self.proc_scroll = 0;
            }
            Hit::ProcFilter => self.filter_edit = true,
            Hit::Kill(pid, sig9) => {
                self.sel_pid = Some(pid);
                self.ask_kill(sig9);
            }
            Hit::KillConfirm => self.do_kill(),
            Hit::ModalClose => self.modal = None,
            Hit::Mount(i) => {
                self.disk.mount = i;
                self.disk.path.clear();
                self.disk.sel = 0;
                self.disk.scroll = 0;
            }
            Hit::DiskRow(i) => {
                if double || self.disk.sel == i {
                    if let Some(c) = self.disk_children().get(i) {
                        let n = c.name.clone();
                        self.disk_enter(&n);
                        return;
                    }
                }
                self.disk.sel = i;
            }
            Hit::DiskEnter(n) => self.disk_enter(&n),
            Hit::DiskCrumb(d) => {
                while self.disk.path.len() > d {
                    self.disk_up();
                }
            }
            Hit::Rescan => self.start_scan(),
            Hit::Gfx => self.toggle_gfx(),
            Hit::Help => self.modal = Some(Modal::Help),
            Hit::Install => self.install(),
            Hit::Scale => self.fixed_scale = !self.fixed_scale,
            Hit::ProcJump(n) => {
                self.set_tab(Tab::Procs);
                self.group = false;
                self.filter = n;
                self.proc_scroll = 0;
                self.sel_pid = None;
            }
            Hit::Nop => {}
        }
    }
}

#[derive(Default, Clone)]
pub struct GroupRow {
    pub name: String,
    pub count: usize,
    pub cpu: f64,
    pub rss: u64,
    pub threads: u64,
    pub read: f64,
    pub write: f64,
    pub oldest: i64,
    pub users: std::collections::BTreeSet<String>,
}
