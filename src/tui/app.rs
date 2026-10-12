use super::chart::Series;
use super::gfx::{Gfx, ImgReq};
use super::theme::Rgb;
use crate::collect::{Collector, Group, Proc, Sample};
use crate::scan::{self, Scan};
use crate::store::{self, Point, ProcPeak, Record, TIERS};
use crate::util::{self, now};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use rusqlite::Connection;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::process::Child;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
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

pub type Scans = HashMap<String, Arc<(Scan, Option<Scan>, Option<Scan>)>>;

pub struct DiskView {
    pub mount: usize,
    pub path: Vec<String>,
    pub sel: usize,
    pub scroll: usize,
    pub scans: Scans,
    pub loaded: Option<Instant>,
    loading: Option<Receiver<Scans>>,
    pub scanning: Option<(Child, Instant)>,
}

/// One sample plus everything derived from it, built on the sampler thread.
struct Fresh {
    at: i64,
    s: Sample,
    top_cpu: (String, f64),
    top_mem: (String, f64),
    groups_cpu: Vec<Group>,
    groups_mem: Vec<Group>,
    sockets: Option<BTreeMap<&'static str, usize>>,
}

fn digest(s: Sample, at: i64, net: bool) -> Fresh {
    let mut groups_cpu = s.groups();
    groups_cpu.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then(b.rss.cmp(&a.rss)));
    let mut groups_mem = s.groups();
    groups_mem.sort_by(|a, b| b.rss.cmp(&a.rss));
    Fresh {
        at,
        top_cpu: s.top_cpu(),
        top_mem: s.top_mem(),
        s,
        groups_cpu,
        groups_mem,
        sockets: net.then(crate::collect::sockets),
    }
}

struct RecordsData {
    records: HashMap<String, Record>,
    peaks: Vec<ProcPeak>,
    peaks_mem: Vec<ProcPeak>,
    peaks_cpu: Vec<ProcPeak>,
    tier_counts: Vec<(String, i64, Option<i64>)>,
    trend: Vec<Point>,
    scan_count: i64,
    window_peaks: HashMap<(&'static str, &'static str), (f64, i64, String)>,
}

fn records_data(db: &Connection) -> RecordsData {
    let peaks = store::load_proc_peaks(db).unwrap_or_default();
    let mut peaks_mem = peaks.clone();
    peaks_mem.sort_by(|a, b| b.max_rss.total_cmp(&a.max_rss));
    let mut peaks_cpu = peaks.clone();
    peaks_cpu.sort_by(|a, b| b.max_cpu.total_cmp(&a.max_cpu));
    let mut trend = store::read_points(db, "m15", now() - 7 * 86400, now()).unwrap_or_default();
    if trend.len() < 30 {
        trend = store::read_points(db, "m1", now() - 86400, now()).unwrap_or_default();
    }
    if trend.len() < 30 {
        trend = store::read_points(db, "s1", now() - 3600, now()).unwrap_or_default();
    }
    let mut d = RecordsData {
        records: store::load_records(db).unwrap_or_default(),
        peaks,
        peaks_mem,
        peaks_cpu,
        tier_counts: store::tier_counts(db),
        trend,
        scan_count: db.query_row("SELECT count(*) FROM disk_scans", [], |r| r.get(0)).unwrap_or(0),
        window_peaks: HashMap::new(),
    };
    let n = now();
    for m in crate::metrics::METRICS.iter() {
        for (w, tier, since) in [
            ("1H", "s1", n - 3600),
            ("24H", "m1", n - 86400),
            ("7D", "m1", n - 7 * 86400),
            ("30D", "m15", n - 30 * 86400),
        ] {
            if let Some(v) = store::window_peak(db, tier, m.key, since) {
                d.window_peaks.insert((m.key, w), v);
            }
        }
    }
    d
}

fn scans_for(db: &Connection, mounts: &[String]) -> Scans {
    let mut out = HashMap::new();
    for m in mounts {
        if let Some(l) = scan::latest(db, m) {
            let d1 = scan::nearest_before(db, m, l.ts - 20 * 3600);
            let d7 = scan::nearest_before(db, m, l.ts - 6 * 86400);
            out.insert(m.clone(), Arc::new((l, d1, d7)));
        }
    }
    out
}

/// DB rows for `[lo, t1]`: the range of `base` to keep, plus rows read after it. `base` is an
/// earlier read of the same tier whose window started at or before `lo`. Its last row is read
/// again because the logger keeps updating the newest bucket; older rows never change.
fn db_rows(db: &Connection, tier: &str, lo: i64, t1: i64, base: &[Point]) -> Option<(std::ops::Range<usize>, Vec<Point>)> {
    let from = base.last().map_or(lo, |p| p.ts.max(lo));
    let keep = base.partition_point(|p| p.ts < lo)..base.partition_point(|p| p.ts < from);
    let fresh = store::read_points(db, tier, from, t1).ok()?;
    Some((keep, fresh))
}

type ViewKey = (u64, SortKey, bool, String);
/// y range and idle stats text of a chart, keyed by a hash of what they depend on.
pub type ChartMemo = (u64, (f64, f64, String));

fn sort_procs(procs: &[Proc], filter: &str, k: SortKey, desc: bool) -> Vec<usize> {
    let f = filter.to_lowercase();
    let mut v: Vec<usize> = (0..procs.len())
        .filter(|&i| {
            let p = &procs[i];
            f.is_empty()
                || p.name.to_lowercase().contains(&f)
                || p.cmd.to_lowercase().contains(&f)
                || p.user.to_lowercase().contains(&f)
                || p.pid.to_string() == f
        })
        .collect();
    let lower: Vec<String> = if k == SortKey::Name { procs.iter().map(|p| p.name.to_lowercase()).collect() } else { vec![] };
    v.sort_by(|&ia, &ib| {
        let (a, b) = (&procs[ia], &procs[ib]);
        let o = match k {
            SortKey::Pid => a.pid.cmp(&b.pid),
            SortKey::User => a.user.cmp(&b.user),
            SortKey::Name => lower[ia].cmp(&lower[ib]),
            SortKey::Cpu => a.cpu.total_cmp(&b.cpu).then(a.rss.cmp(&b.rss)),
            SortKey::Mem | SortKey::Count => a.rss.cmp(&b.rss),
            SortKey::Threads => a.threads.cmp(&b.threads),
            SortKey::Read => a.read_bps.total_cmp(&b.read_bps),
            SortKey::Write => a.write_bps.total_cmp(&b.write_bps),
            SortKey::Age => b.start.cmp(&a.start),
        };
        if desc { o.reverse() } else { o }
    });
    v
}

fn group_procs(procs: &[Proc], idx: &[usize], k: SortKey, desc: bool) -> Vec<GroupRow> {
    let mut map: HashMap<String, GroupRow> = HashMap::new();
    for p in idx.iter().map(|&i| &procs[i]) {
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
    let mut v: Vec<(String, GroupRow)> = map.into_values().map(|g| (g.name.to_lowercase(), g)).collect();
    v.sort_by(|(la, a), (lb, b)| {
        let o = match k {
            SortKey::Name | SortKey::Pid | SortKey::User => la.cmp(lb),
            SortKey::Cpu => a.cpu.total_cmp(&b.cpu),
            SortKey::Mem => a.rss.cmp(&b.rss),
            SortKey::Count => a.count.cmp(&b.count),
            SortKey::Threads => a.threads.cmp(&b.threads),
            SortKey::Read => a.read.total_cmp(&b.read),
            SortKey::Write => a.write.total_cmp(&b.write),
            SortKey::Age => b.oldest.cmp(&a.oldest),
        };
        if desc { o.reverse() } else { o }
    });
    v.into_iter().map(|(_, g)| g).collect()
}

pub struct App {
    pub tab: Tab,
    pub range: usize,
    pub pan: i64,
    pub fixed_scale: bool,
    pub gfx: Gfx,
    sampler: SyncSender<(i64, bool)>,
    fresh: Receiver<Fresh>,
    sampling: u32,
    pub seq: u64,
    pub cur: Sample,
    pub groups_cpu: Vec<Group>,
    pub groups_mem: Vec<Group>,
    pub sockets: Option<BTreeMap<&'static str, usize>>,
    pub live: VecDeque<Point>,
    pub cores: VecDeque<Vec<f32>>,
    pub proc_hist: HashMap<i32, VecDeque<(f64, u64)>>,
    pub series: Arc<Series>,
    series_key: (usize, i64),
    series_at: Instant,
    series_db: Option<(i64, i64, usize)>,
    series_force: bool,
    version: u64,
    pub chart_memo: HashMap<&'static str, ChartMemo>,
    pub heat_memo: HashMap<&'static str, (u64, Arc<Vec<Vec<f32>>>)>,
    pub db: Option<Connection>,
    db_tried: Instant,
    pub db_last: Option<i64>,
    pub db_size: u64,
    pub first_ts: Option<i64>,
    pub records: HashMap<String, Record>,
    pub window_peaks: HashMap<(&'static str, &'static str), (f64, i64, String)>,
    pub peaks: Vec<ProcPeak>,
    pub peaks_mem: Vec<ProcPeak>,
    pub peaks_cpu: Vec<ProcPeak>,
    pub trend: Vec<Point>,
    pub tier_counts: Vec<(String, i64, Option<i64>)>,
    pub scan_count: i64,
    records_at: Option<Instant>,
    records_rx: Option<Receiver<RecordsData>>,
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
    procs_cache: Option<(ViewKey, Arc<Vec<usize>>)>,
    groups_cache: Option<(ViewKey, Arc<Vec<GroupRow>>)>,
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
        let first = digest(col.sample(), now(), false);
        let (sampler, requests) = mpsc::sync_channel::<(i64, bool)>(1);
        let (tx, fresh) = mpsc::channel();
        std::thread::spawn(move || {
            for (at, net) in requests {
                if tx.send(digest(col.sample(), at, net)).is_err() {
                    break;
                }
            }
        });
        let mut a = App {
            tab: Tab::Overview,
            range: 1,
            pan: 0,
            fixed_scale: false,
            gfx,
            sampler,
            fresh,
            sampling: 0,
            seq: 0,
            cur: first.s,
            groups_cpu: first.groups_cpu,
            groups_mem: first.groups_mem,
            sockets: None,
            live: VecDeque::new(),
            cores: VecDeque::new(),
            proc_hist: HashMap::new(),
            series: Arc::new(Series { version: 0, step: 1, pts: vec![] }),
            series_key: (usize::MAX, 0),
            series_at: Instant::now(),
            series_db: None,
            series_force: false,
            version: 1,
            chart_memo: HashMap::new(),
            heat_memo: HashMap::new(),
            db: None,
            db_tried: Instant::now() - Duration::from_secs(60),
            db_last: None,
            db_size: 0,
            first_ts: None,
            records: HashMap::new(),
            window_peaks: HashMap::new(),
            peaks: vec![],
            peaks_mem: vec![],
            peaks_cpu: vec![],
            trend: vec![],
            tier_counts: vec![],
            scan_count: 0,
            records_at: None,
            records_rx: None,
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
            procs_cache: None,
            groups_cache: None,
            proc_scroll: 0,
            proc_rows_visible: 20,
            disk: DiskView {
                mount: 0,
                path: vec![],
                sel: 0,
                scroll: 0,
                scans: HashMap::new(),
                loaded: None,
                loading: None,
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
        a.open_db();
        // Warm the disk tab's scans; the first visit still reloads them.
        if a.db.is_some() {
            a.spawn_scan_load();
        }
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

    /// Ask the sampler for a fresh sample; `poll` takes it in. Called once per second.
    pub fn tick(&mut self) {
        if self.sampler.try_send((now(), self.tab == Tab::Net)).is_ok() {
            self.sampling += 1;
        }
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
    }

    fn on_sample(&mut self, f: Fresh) {
        self.tick_ts = f.at;
        let s = f.s;
        let p = Point::from_vals(s.ts as i64, s.vals, f.top_cpu, f.top_mem);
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
        self.groups_cpu = f.groups_cpu;
        self.groups_mem = f.groups_mem;
        self.sockets = f.sockets;
        self.seq += 1;
        self.refresh_series(false);
    }

    /// Take in whatever the background workers have finished. True when there is something new to draw.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        loop {
            match self.fresh.try_recv() {
                Ok(f) => {
                    self.sampling = self.sampling.saturating_sub(1);
                    self.on_sample(f);
                    changed = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.sampling = 0;
                    break;
                }
            }
        }
        if let Some(rx) = &self.disk.loading {
            match rx.try_recv() {
                Ok(s) => {
                    self.disk.scans = s;
                    self.disk.loading = None;
                    changed = true;
                }
                Err(TryRecvError::Disconnected) => self.disk.loading = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.records_rx {
            match rx.try_recv() {
                Ok(d) => {
                    self.set_records(d);
                    self.records_rx = None;
                    changed = true;
                }
                Err(TryRecvError::Disconnected) => self.records_rx = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        changed
    }

    /// Something is in flight on a background thread.
    pub fn busy(&self) -> bool {
        self.sampling > 0 || self.disk.loading.is_some() || self.records_rx.is_some()
    }

    /// Block until the background work in flight has landed.
    pub fn settle(&mut self) {
        while self.busy() {
            if !self.poll() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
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
        self.series_force = false;
        let (t0, t1) = self.window();
        let step = TIERS[store::tier_idx(r.tier)].secs;
        let lo = t0 - step;
        // Following live, only the rows past the last one already held need reading.
        let base = match self.series_db {
            Some((plo, pt1, n)) if !force && key == self.series_key && self.pan == 0 && lo >= plo && t1 >= pt1 => {
                &self.series.pts[..n]
            }
            _ => &[],
        };
        let (keep, fresh, from_db) = match self.db.as_ref().and_then(|db| db_rows(db, r.tier, lo, t1, base)) {
            Some((keep, fresh)) => (keep, fresh, true),
            None => (0..0, vec![], false),
        };
        let kept = &self.series.pts[keep.clone()];
        // Fill from the in-process sampler wherever the logger has no data yet.
        let last = fresh.last().or(kept.last()).map(|p| p.ts).unwrap_or(i64::MIN);
        let mut fill = vec![];
        if step == 1 {
            fill.extend(self.live.iter().filter(|p| p.ts > last && p.ts >= t0 && p.ts <= t1).cloned());
        } else if kept.is_empty() && fresh.is_empty() && !self.live.is_empty() {
            let mut acc = store::Accum::new();
            for p in &self.live {
                let b = store::bucket(p.ts, step);
                if acc.bucket != b {
                    if acc.n > 0 {
                        fill.push(acc.point());
                    }
                    acc = store::Accum::new();
                    acc.bucket = b;
                }
                acc.add(&p.avg, &(p.top_cpu.clone(), p.top_cpu_v), &(p.top_mem.clone(), p.top_mem_v));
            }
            if acc.n > 0 {
                fill.push(acc.point());
            }
        }
        let n = kept.len() + fresh.len() + fill.len();
        let first = kept.first().or(fresh.first()).or(fill.first()).map(|p| p.ts);
        let tail = fill.last().or(fresh.last()).or(kept.last()).map(|p| (p.ts, p.avg[0].to_bits()));
        let same = key == self.series_key
            && self.series.pts.len() == n
            && self.series.pts.first().map(|p| p.ts) == first
            && self.series.pts.last().map(|p| (p.ts, p.avg[0].to_bits())) == tail;
        if !same {
            let db_n = kept.len() + fresh.len();
            let mut pts = match Arc::get_mut(&mut self.series) {
                Some(s) => {
                    let mut v = std::mem::take(&mut s.pts);
                    v.truncate(keep.end);
                    v.drain(..keep.start);
                    v
                }
                None => self.series.pts[keep].to_vec(),
            };
            pts.extend(fresh);
            pts.extend(fill);
            self.series_db = from_db.then_some((lo, t1, db_n));
            self.version += 1;
            self.series = Arc::new(Series { version: self.version, step, pts });
        }
        self.series_key = key;
        self.series_at = Instant::now();
    }

    /// Run a refresh that input asked for; called once per frame so a burst of drag or wheel
    /// events costs one read.
    pub fn sync_series(&mut self) {
        if std::mem::take(&mut self.series_force) {
            self.refresh_series(true);
        }
    }

    /// The first load runs inline so the tab never opens empty; later ones run on a thread
    /// and the previous numbers stay up until they land.
    pub fn refresh_records(&mut self) {
        if self.records_rx.is_some() || self.records_at.is_some_and(|t| t.elapsed() < Duration::from_secs(30)) {
            return;
        }
        let first = self.records_at.is_none();
        self.records_at = Some(Instant::now());
        let Some(db) = &self.db else { return };
        if first {
            let d = records_data(db);
            self.set_records(d);
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.records_rx = Some(rx);
        std::thread::spawn(move || {
            if let Ok(db) = store::open_ro(&util::db_path()) {
                let _ = tx.send(records_data(&db));
            }
        });
    }

    fn set_records(&mut self, d: RecordsData) {
        self.records = d.records;
        self.peaks = d.peaks;
        self.peaks_mem = d.peaks_mem;
        self.peaks_cpu = d.peaks_cpu;
        self.tier_counts = d.tier_counts;
        self.trend = d.trend;
        self.scan_count = d.scan_count;
        self.window_peaks = d.window_peaks;
    }

    /// Scans load on a thread; the ones already held stay up until the new set lands.
    pub fn load_scans(&mut self) {
        if self.disk.scans.is_empty() {
            // nothing to show meanwhile: wait for it, as the inline load did
            if let Some(s) = self.disk.loading.take().and_then(|rx| rx.recv().ok()) {
                self.disk.scans = s;
            }
        }
        if self.disk.loading.is_some() ||self.disk.loaded.is_some_and(|t| t.elapsed() < Duration::from_secs(300)) {
            return;
        }
        self.disk.loaded = Some(Instant::now());
        if self.db.is_some() {
            self.spawn_scan_load();
        }
    }

    fn spawn_scan_load(&mut self) {
        let mounts: Vec<String> = self.cur.fs.iter().map(|f| f.mount.clone()).collect();
        let (tx, rx) = mpsc::channel();
        self.disk.loading = Some(rx);
        std::thread::spawn(move || {
            if let Ok(db) = store::open_ro(&util::db_path()) {
                let _ = tx.send(scans_for(&db, &mounts));
            }
        });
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
        self.series_force = true;
    }

    fn pan_by(&mut self, frac: f64) {
        let d = (self.span() as f64 * frac) as i64;
        self.pan = (self.pan + d).max(0);
        self.series_force = true;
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

    fn view_key(&self) -> ViewKey {
        (self.seq, self.sort, self.sort_desc, self.filter.clone())
    }

    /// Indices into `cur.procs`, filtered and sorted; cached until the sample or the view changes.
    pub fn visible_procs(&mut self) -> Arc<Vec<usize>> {
        let key = self.view_key();
        if let Some((_, v)) = self.procs_cache.as_ref().filter(|(k, _)| *k == key) {
            return v.clone();
        }
        let v = Arc::new(sort_procs(&self.cur.procs, &self.filter, self.sort, self.sort_desc));
        self.procs_cache = Some((key, v.clone()));
        v
    }

    pub fn visible_groups(&mut self) -> Arc<Vec<GroupRow>> {
        let key = self.view_key();
        if let Some((_, v)) = self.groups_cache.as_ref().filter(|(k, _)| *k == key) {
            return v.clone();
        }
        let idx = self.visible_procs();
        let v = Arc::new(group_procs(&self.cur.procs, &idx, self.sort, self.sort_desc));
        self.groups_cache = Some((key, v.clone()));
        v
    }

    fn proc_move(&mut self, d: i64) {
        let (n, cur) = if self.group {
            let g = self.visible_groups();
            (g.len(), g.iter().position(|g| Some(&g.name) == self.sel_group.as_ref()))
        } else {
            let v = self.visible_procs();
            (v.len(), v.iter().position(|&i| Some(self.cur.procs[i].pid) == self.sel_pid))
        };
        if n == 0 {
            return;
        }
        let i = cur.map(|i| i as i64 + d).unwrap_or(0);
        let i = i.clamp(0, n as i64 - 1) as usize;
        if self.group {
            self.sel_group = Some(self.visible_groups()[i].name.clone());
        } else {
            let p = self.visible_procs()[i];
            self.sel_pid = Some(self.cur.procs[p].pid);
        }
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

    pub fn disk_children(&self) -> &[scan::Node] {
        let Some(root) = self.disk_root() else { return &[] };
        let Some(s) = self.disk.scans.get(root) else { return &[] };
        s.0.tree.at(&self.disk.path).map(|n| n.children.as_slice()).unwrap_or_default()
    }

    fn disk_enter(&mut self, name: &str) {
        if self.disk_children().iter().any(|c| c.name == name && c.dir && !c.other && !c.children.is_empty()) {
            self.disk.path.push(name.to_string());
            self.disk.sel = 0;
            self.disk.scroll = 0;
        }
    }

    fn disk_up(&mut self) {
        if let Some(n) = self.disk.path.pop() {
            self.disk.sel = self.disk_children().iter().position(|c| c.name == n).unwrap_or(0);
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
                self.series_force = true;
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
                if let Some(name) = self.disk_children().get(self.disk.sel).map(|c| c.name.clone()) {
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
                        self.series_force = true;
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
                self.series_force = true;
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
                    if let Some(n) = self.disk_children().get(i).map(|c| c.name.clone()) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::N;

    fn pt(ts: i64, v: f64) -> Point {
        let mut vals = [0.0; N];
        vals[0] = v;
        vals[5] = v * 3.0;
        Point::from_vals(ts, vals, (format!("c{}", ts % 7), v), (format!("m{}", ts % 5), v * 2.0))
    }

    fn flat(pts: &[Point]) -> Vec<String> {
        pts.iter().map(|p| format!("{} {:?} {:?} {} {} {} {}", p.ts, p.avg, p.max, p.top_cpu, p.top_cpu_v, p.top_mem, p.top_mem_v)).collect()
    }

    #[test]
    fn incremental_series_read_equals_full_read() {
        let path = std::env::temp_dir().join(format!("mon-test-series-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = store::open_rw(&path).unwrap();
        for (tier, step) in [("s1", 1), ("m1", 60)] {
            let at = |i: i64| 1_000_000 + i * step;
            for i in 0..100 {
                store::write_point(&db, tier, &pt(at(i), i as f64), 1).unwrap();
            }
            let base = store::read_points(&db, tier, at(-5), at(99)).unwrap();
            // the logger merges into the newest bucket and moves on
            store::write_point(&db, tier, &pt(at(99), 500.0), 1).unwrap();
            for i in 100..160 {
                store::write_point(&db, tier, &pt(at(i), (i * 3 % 17) as f64), 1).unwrap();
            }
            for (lo, t1) in [(at(-5), at(99)), (at(30), at(160)), (at(99), at(130)), (at(100), at(160)), (at(150), at(200))] {
                let (keep, fresh) = db_rows(&db, tier, lo, t1, &base).unwrap();
                let mut merged = base[keep].to_vec();
                merged.extend(fresh);
                let full = store::read_points(&db, tier, lo, t1).unwrap();
                assert!(flat(&merged) == flat(&full), "{tier} [{lo}, {t1}]");
            }
            let (keep, fresh) = db_rows(&db, tier, at(10), at(50), &[]).unwrap();
            assert!(keep.is_empty() && flat(&fresh) == flat(&store::read_points(&db, tier, at(10), at(50)).unwrap()));
        }
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    fn procs() -> Vec<Proc> {
        let names = ["Firefox", "bash", "firefox", "Xorg", "bash", "zsh", "cargo", "rustc", "BASH", "node"];
        let users = ["tom", "root", "tom", "daemon"];
        (0..300)
            .map(|i| Proc {
                pid: 1000 + (i * 37 % 300) as i32,
                ppid: 1,
                name: names[i % names.len()].to_string(),
                cmd: format!("/usr/bin/{} --flag {}", names[(i * 3) % names.len()], i % 11),
                user: users[i % users.len()].to_string(),
                state: 'S',
                cpu: (i % 4) as f64 * 0.5,
                rss: (i % 6) as u64 * 1024,
                threads: (i % 3) as u32 + 1,
                start: 1_700_000_000 + (i % 9) as i64,
                read_bps: (i % 5) as f64,
                write_bps: (i % 2) as f64,
            })
            .collect()
    }

    const KEYS: [SortKey; 10] = [
        SortKey::Pid,
        SortKey::User,
        SortKey::Name,
        SortKey::Cpu,
        SortKey::Mem,
        SortKey::Threads,
        SortKey::Read,
        SortKey::Write,
        SortKey::Age,
        SortKey::Count,
    ];

    /// The per-frame filter and sort the cache replaced, verbatim.
    fn reference(procs: &[Proc], filter: &str, k: SortKey, desc: bool) -> Vec<i32> {
        let f = filter.to_lowercase();
        let mut v: Vec<&Proc> = procs
            .iter()
            .filter(|p| {
                f.is_empty()
                    || p.name.to_lowercase().contains(&f)
                    || p.cmd.to_lowercase().contains(&f)
                    || p.user.to_lowercase().contains(&f)
                    || p.pid.to_string() == f
            })
            .collect();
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
            if desc { o.reverse() } else { o }
        });
        v.iter().map(|p| p.pid).collect()
    }

    #[test]
    fn cached_proc_list_matches_uncached_sort() {
        let ps = procs();
        for k in KEYS {
            for desc in [false, true] {
                for f in ["", "bash", "FIRE", "root", "1037", "--flag 3", "nomatch"] {
                    let got: Vec<i32> = sort_procs(&ps, f, k, desc).iter().map(|&i| ps[i].pid).collect();
                    assert_eq!(got, reference(&ps, f, k, desc), "{k:?} desc={desc} filter={f:?}");
                }
            }
        }
    }

    #[test]
    fn groups_match_uncached_grouping() {
        let ps = procs();
        for k in KEYS {
            for desc in [false, true] {
                let idx = sort_procs(&ps, "", k, desc);
                let g = group_procs(&ps, &idx, k, desc);
                let mut names: Vec<&str> = g.iter().map(|g| g.name.as_str()).collect();
                names.sort();
                names.dedup();
                assert_eq!(names.len(), g.len());
                assert_eq!(g.iter().map(|g| g.count).sum::<usize>(), ps.len());
                let ord = |a: &GroupRow, b: &GroupRow| {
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
                    if desc { o.reverse() } else { o }
                };
                assert!(g.windows(2).all(|w| ord(&w[0], &w[1]) != std::cmp::Ordering::Greater), "{k:?} desc={desc}");
            }
        }
    }

    #[test]
    fn series_near_matches_linear_scan() {
        for (step, n) in [(1, 700), (60, 300), (7, 50)] {
            let s = crate::tui::chart::fixtures::series(step, n, true, step > 1);
            let (lo, hi) = (s.pts[0].ts - 5 * step, s.pts[s.pts.len() - 1].ts + 5 * step);
            for ts in lo..=hi {
                let st = s.step.max(1);
                let want = s.pts.iter().filter(|p| (p.ts - ts).abs() <= st * 2).min_by_key(|p| (p.ts + st / 2 - ts).abs());
                assert!(std::ptr::eq(s.near(ts).map_or(std::ptr::null(), |p| p), want.map_or(std::ptr::null(), |p| p)), "step {step} ts {ts}");
            }
        }
    }
}
