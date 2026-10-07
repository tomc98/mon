use crate::metrics::{METRICS, N};
use anyhow::Result;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::collections::HashMap;
use std::path::Path;

pub struct Tier {
    pub name: &'static str,
    pub secs: i64,
    pub keep: i64,
}

pub const TIERS: [Tier; 5] = [
    Tier { name: "s1", secs: 1, keep: 3 * 3600 },
    Tier { name: "m1", secs: 60, keep: 8 * 86400 },
    Tier { name: "m15", secs: 900, keep: 95 * 86400 },
    Tier { name: "h1", secs: 3600, keep: 732 * 86400 },
    Tier { name: "d1", secs: 86400, keep: 20 * 366 * 86400 },
];

/// Day buckets start at local midnight; shorter ones align to UTC (same thing for whole hours
/// in every whole-hour timezone).
pub fn bucket(ts: i64, secs: i64) -> i64 {
    let off = if secs >= 86400 { chrono::Local::now().offset().local_minus_utc() as i64 } else { 0 };
    (ts + off).div_euclid(secs) * secs - off
}

pub fn tier_idx(name: &str) -> usize {
    TIERS.iter().position(|t| t.name == name).unwrap_or(0)
}

#[derive(Clone, Debug)]
pub struct Point {
    pub ts: i64,
    pub avg: [f64; N],
    pub max: [f64; N],
    pub top_cpu: String,
    pub top_cpu_v: f64,
    pub top_mem: String,
    pub top_mem_v: f64,
}

impl Point {
    pub fn from_vals(ts: i64, v: [f64; N], top_cpu: (String, f64), top_mem: (String, f64)) -> Point {
        Point {
            ts,
            avg: v,
            max: v,
            top_cpu: top_cpu.0,
            top_cpu_v: top_cpu.1,
            top_mem: top_mem.0,
            top_mem_v: top_mem.1,
        }
    }
}

#[derive(Clone)]
pub struct Accum {
    pub bucket: i64,
    pub n: i64,
    pub sum: [f64; N],
    pub max: [f64; N],
    pub top_cpu: (String, f64),
    pub top_mem: (String, f64),
}

impl Accum {
    pub fn new() -> Self {
        Accum {
            bucket: -1,
            n: 0,
            sum: [0.0; N],
            max: [f64::MIN; N],
            top_cpu: (String::new(), -1.0),
            top_mem: (String::new(), -1.0),
        }
    }

    pub fn add(&mut self, v: &[f64; N], top_cpu: &(String, f64), top_mem: &(String, f64)) {
        self.n += 1;
        for i in 0..N {
            self.sum[i] += v[i];
            self.max[i] = self.max[i].max(v[i]);
        }
        if top_cpu.1 > self.top_cpu.1 {
            self.top_cpu = top_cpu.clone();
        }
        if top_mem.1 > self.top_mem.1 {
            self.top_mem = top_mem.clone();
        }
    }

    pub fn point(&self) -> Point {
        let mut avg = [0.0; N];
        for i in 0..N {
            avg[i] = self.sum[i] / self.n.max(1) as f64;
        }
        Point {
            ts: self.bucket,
            avg,
            max: self.max,
            top_cpu: self.top_cpu.0.clone(),
            top_cpu_v: self.top_cpu.1,
            top_mem: self.top_mem.0.clone(),
            top_mem_v: self.top_mem.1,
        }
    }
}

fn metric_cols() -> String {
    METRICS
        .iter()
        .map(|m| format!("{k}_a, {k}_m", k = m.key))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn open_rw(path: &Path) -> Result<Connection> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let c = Connection::open(path)?;
    c.busy_timeout(std::time::Duration::from_secs(5))?;
    c.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    c.pragma_update(None, "journal_mode", "WAL")?;
    c.pragma_update(None, "synchronous", "NORMAL")?;
    c.pragma_update(None, "journal_size_limit", 8 * 1024 * 1024)?;
    init_schema(&c)?;
    Ok(c)
}

pub fn open_ro(path: &Path) -> Result<Connection> {
    let c = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    c.busy_timeout(std::time::Duration::from_secs(2))?;
    Ok(c)
}

fn init_schema(c: &Connection) -> Result<()> {
    for t in &TIERS {
        c.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS t_{} (ts INTEGER PRIMARY KEY, n INTEGER NOT NULL,
             top_cpu TEXT, top_cpu_v REAL, top_mem TEXT, top_mem_v REAL)",
            t.name
        ))?;
        let existing: Vec<String> = c
            .prepare(&format!("PRAGMA table_info(t_{})", t.name))?
            .query_map([], |r| r.get::<_, String>(1))?
            .collect::<std::result::Result<_, _>>()?;
        for m in METRICS.iter() {
            for suf in ["a", "m"] {
                let col = format!("{}_{}", m.key, suf);
                if !existing.contains(&col) {
                    c.execute_batch(&format!("ALTER TABLE t_{} ADD COLUMN {col} REAL", t.name))?;
                }
            }
        }
    }
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS records (metric TEXT PRIMARY KEY, value REAL, ts INTEGER, ctx TEXT);
         CREATE TABLE IF NOT EXISTS proc_peaks (name TEXT PRIMARY KEY, max_cpu REAL, max_cpu_ts INTEGER,
            max_rss REAL, max_rss_ts INTEGER, last_seen INTEGER);
         CREATE TABLE IF NOT EXISTS disk_scans (id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER, root TEXT,
            fs_used INTEGER, scanned INTEGER, files INTEGER, dirs INTEGER, errors INTEGER, duration_ms INTEGER,
            tree BLOB);
         CREATE INDEX IF NOT EXISTS disk_scans_root_ts ON disk_scans(root, ts);
         CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT);",
    )?;
    Ok(())
}

pub fn write_point(c: &Connection, tier: &str, p: &Point, n: i64) -> Result<()> {
    let mcols = metric_cols();
    let ph: Vec<String> = (0..N * 2).map(|i| format!("?{}", i + 7)).collect();
    let mut upd = vec![
        "top_cpu = CASE WHEN excluded.top_cpu_v > top_cpu_v THEN excluded.top_cpu ELSE top_cpu END".to_string(),
        "top_cpu_v = max(top_cpu_v, excluded.top_cpu_v)".to_string(),
        "top_mem = CASE WHEN excluded.top_mem_v > top_mem_v THEN excluded.top_mem ELSE top_mem END".to_string(),
        "top_mem_v = max(top_mem_v, excluded.top_mem_v)".to_string(),
    ];
    for m in METRICS.iter() {
        let k = m.key;
        upd.push(format!("{k}_a = ({k}_a * n + excluded.{k}_a * excluded.n) / (n + excluded.n)"));
        upd.push(format!("{k}_m = max({k}_m, excluded.{k}_m)"));
    }
    upd.push("n = n + excluded.n".into());
    let sql = format!(
        "INSERT INTO t_{tier} (ts, n, top_cpu, top_cpu_v, top_mem, top_mem_v, {mcols}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, {})
         ON CONFLICT(ts) DO UPDATE SET {}",
        ph.join(", "),
        upd.join(", ")
    );
    let mut st = c.prepare_cached(&sql)?;
    let mut vals: Vec<rusqlite::types::Value> = vec![
        p.ts.into(),
        n.into(),
        p.top_cpu.clone().into(),
        p.top_cpu_v.into(),
        p.top_mem.clone().into(),
        p.top_mem_v.into(),
    ];
    for i in 0..N {
        vals.push(p.avg[i].into());
        vals.push(p.max[i].into());
    }
    st.execute(rusqlite::params_from_iter(vals))?;
    Ok(())
}

pub fn read_points(c: &Connection, tier: &str, t0: i64, t1: i64) -> Result<Vec<Point>> {
    let sql = format!(
        "SELECT ts, top_cpu, top_cpu_v, top_mem, top_mem_v, {} FROM t_{tier} WHERE ts >= ?1 AND ts <= ?2 ORDER BY ts",
        metric_cols()
    );
    let mut st = c.prepare_cached(&sql)?;
    let rows = st.query_map(params![t0, t1], |r| {
        let mut avg = [0.0; N];
        let mut max = [0.0; N];
        for i in 0..N {
            avg[i] = r.get::<_, Option<f64>>(5 + i * 2)?.unwrap_or(0.0);
            max[i] = r.get::<_, Option<f64>>(6 + i * 2)?.unwrap_or(0.0);
        }
        Ok(Point {
            ts: r.get(0)?,
            top_cpu: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            top_cpu_v: r.get::<_, Option<f64>>(2)?.unwrap_or(0.0),
            top_mem: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            top_mem_v: r.get::<_, Option<f64>>(4)?.unwrap_or(0.0),
            avg,
            max,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

pub fn first_ts(c: &Connection) -> Option<i64> {
    c.query_row("SELECT min(ts) FROM t_d1", [], |r| r.get::<_, Option<i64>>(0))
        .ok()
        .flatten()
}

pub fn last_ts(c: &Connection, tier: &str) -> Option<i64> {
    c.query_row(&format!("SELECT max(ts) FROM t_{tier}"), [], |r| r.get::<_, Option<i64>>(0))
        .ok()
        .flatten()
}

pub fn prune(c: &Connection, now: i64) -> Result<()> {
    for t in &TIERS {
        c.execute(&format!("DELETE FROM t_{} WHERE ts < ?1", t.name), params![now - t.keep])?;
    }
    c.execute_batch("PRAGMA incremental_vacuum(500);")?;
    Ok(())
}

#[derive(Clone, Debug, Default)]
pub struct Record {
    pub value: f64,
    pub ts: i64,
    pub ctx: String,
}

pub fn load_records(c: &Connection) -> Result<HashMap<String, Record>> {
    let mut st = c.prepare("SELECT metric, value, ts, ctx FROM records")?;
    let rows = st.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            Record {
                value: r.get(1)?,
                ts: r.get(2)?,
                ctx: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
            },
        ))
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

pub fn save_record(c: &Connection, metric: &str, r: &Record) -> Result<()> {
    c.execute(
        "INSERT OR REPLACE INTO records (metric, value, ts, ctx) VALUES (?1, ?2, ?3, ?4)",
        params![metric, r.value, r.ts, r.ctx],
    )?;
    Ok(())
}

pub fn window_peak(c: &Connection, tier: &str, metric: &str, since: i64) -> Option<(f64, i64, String)> {
    let ctx_col = if metric.starts_with("mem") || metric.starts_with("swap") { "top_mem" } else { "top_cpu" };
    c.query_row(
        &format!(
            "SELECT {metric}_m, ts, {ctx_col} FROM t_{tier} WHERE ts >= ?1 ORDER BY {metric}_m DESC LIMIT 1"
        ),
        params![since],
        |r| {
            Ok((
                r.get::<_, Option<f64>>(0)?.unwrap_or(0.0),
                r.get(1)?,
                r.get::<_, Option<String>>(2)?.unwrap_or_default(),
            ))
        },
    )
    .optional()
    .ok()
    .flatten()
}

#[derive(Clone, Debug, Default)]
pub struct ProcPeak {
    pub name: String,
    pub max_cpu: f64,
    pub max_cpu_ts: i64,
    pub max_rss: f64,
    pub max_rss_ts: i64,
    pub last_seen: i64,
}

pub fn load_proc_peaks(c: &Connection) -> Result<Vec<ProcPeak>> {
    let mut st = c.prepare(
        "SELECT name, max_cpu, max_cpu_ts, max_rss, max_rss_ts, last_seen FROM proc_peaks",
    )?;
    let rows = st.query_map([], |r| {
        Ok(ProcPeak {
            name: r.get(0)?,
            max_cpu: r.get(1)?,
            max_cpu_ts: r.get(2)?,
            max_rss: r.get(3)?,
            max_rss_ts: r.get(4)?,
            last_seen: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

pub fn save_proc_peaks(c: &mut Connection, peaks: &[ProcPeak]) -> Result<()> {
    let tx = c.transaction()?;
    tx.execute("DELETE FROM proc_peaks", [])?;
    {
        let mut st = tx.prepare(
            "INSERT INTO proc_peaks (name, max_cpu, max_cpu_ts, max_rss, max_rss_ts, last_seen) VALUES (?1,?2,?3,?4,?5,?6)",
        )?;
        for p in peaks {
            st.execute(params![p.name, p.max_cpu, p.max_cpu_ts, p.max_rss, p.max_rss_ts, p.last_seen])?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub fn set_meta(c: &Connection, k: &str, v: &str) -> Result<()> {
    c.execute("INSERT OR REPLACE INTO meta (k, v) VALUES (?1, ?2)", params![k, v])?;
    Ok(())
}

pub fn tier_counts(c: &Connection) -> Vec<(String, i64, Option<i64>)> {
    TIERS
        .iter()
        .map(|t| {
            let (n, min) = c
                .query_row(&format!("SELECT count(*), min(ts) FROM t_{}", t.name), [], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?))
                })
                .unwrap_or((0, None));
            (t.name.to_string(), n, min)
        })
        .collect()
}
