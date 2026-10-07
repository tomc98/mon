use anyhow::Result;
use rayon::prelude::*;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Node {
    #[serde(rename = "n")]
    pub name: String,
    #[serde(rename = "s")]
    pub size: u64,
    #[serde(rename = "f", default)]
    pub files: u64,
    #[serde(rename = "o", default, skip_serializing_if = "std::ops::Not::not")]
    pub other: bool,
    #[serde(rename = "d", default, skip_serializing_if = "std::ops::Not::not")]
    pub dir: bool,
    #[serde(rename = "c", default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Node>,
}

impl Node {
    pub fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|c| c.name == name && !c.other)
    }

    pub fn at(&self, path: &[String]) -> Option<&Node> {
        let mut n = self;
        for p in path {
            n = n.child(p)?;
        }
        Some(n)
    }
}

#[derive(Clone, Debug)]
pub struct Scan {
    pub ts: i64,
    pub root: String,
    pub fs_used: u64,
    pub scanned: u64,
    pub files: u64,
    pub dirs: u64,
    pub errors: u64,
    pub duration_ms: i64,
    pub tree: Node,
}

struct Ctx {
    dev: u64,
    files: AtomicU64,
    dirs: AtomicU64,
    errors: AtomicU64,
    inodes: Mutex<HashSet<(u64, u64)>>,
}

fn walk(path: &Path, name: String, ctx: &Ctx) -> Node {
    ctx.dirs.fetch_add(1, Ordering::Relaxed);
    let mut node = Node { name, dir: true, ..Default::default() };
    if let Ok(md) = std::fs::symlink_metadata(path) {
        node.size += md.blocks() * 512;
    }
    let rd = match std::fs::read_dir(path) {
        Ok(rd) => rd,
        Err(_) => {
            ctx.errors.fetch_add(1, Ordering::Relaxed);
            return node;
        }
    };
    let mut subdirs: Vec<(PathBuf, String)> = vec![];
    for e in rd.flatten() {
        let Ok(md) = e.metadata() else {
            ctx.errors.fetch_add(1, Ordering::Relaxed);
            continue;
        };
        let fname = e.file_name().to_string_lossy().to_string();
        if md.is_dir() {
            if md.dev() == ctx.dev {
                subdirs.push((e.path(), fname));
            }
            continue;
        }
        if md.nlink() > 1 && !ctx.inodes.lock().unwrap().insert((md.dev(), md.ino())) {
            continue;
        }
        ctx.files.fetch_add(1, Ordering::Relaxed);
        node.files += 1;
        let sz = md.blocks() * 512;
        node.size += sz;
        if sz >= 1 << 20 {
            node.children.push(Node { name: fname, size: sz, files: 1, ..Default::default() });
        }
    }
    let kids: Vec<Node> = subdirs
        .into_par_iter()
        .map(|(p, n)| walk(&p, n, ctx))
        .collect();
    for k in kids {
        node.size += k.size;
        node.files += k.files;
        node.children.push(k);
    }
    node
}

fn prune(node: &mut Node, min: u64, keep: usize) {
    node.children.sort_by(|a, b| b.size.cmp(&a.size));
    let accounted: u64 = node.children.iter().map(|c| c.size).sum();
    let own_files = node.size.saturating_sub(accounted);
    let mut rest_size = 0;
    let mut rest_n = 0;
    let mut kept = vec![];
    for (i, mut c) in std::mem::take(&mut node.children).into_iter().enumerate() {
        if i < keep && c.size >= min {
            prune(&mut c, min, keep);
            kept.push(c);
        } else {
            rest_size += c.size;
            rest_n += 1;
        }
    }
    rest_size += own_files;
    if rest_size > 0 && (!kept.is_empty() || rest_n > 0) {
        kept.push(Node {
            name: if rest_n > 0 { format!("{rest_n} smaller items") } else { "files".into() },
            size: rest_size,
            other: true,
            ..Default::default()
        });
    }
    node.children = kept;
}

pub fn scan(root: &str) -> Result<Scan> {
    let t0 = std::time::Instant::now();
    let md = std::fs::metadata(root)?;
    let ctx = Ctx {
        dev: md.dev(),
        files: AtomicU64::new(0),
        dirs: AtomicU64::new(0),
        errors: AtomicU64::new(0),
        inodes: Mutex::new(HashSet::new()),
    };
    let pool = rayon::ThreadPoolBuilder::new().num_threads(8).build()?;
    let mut tree = pool.install(|| walk(Path::new(root), root.to_string(), &ctx));
    let scanned = tree.size;
    let min = (scanned / 20000).max(1 << 20);
    prune(&mut tree, min, 60);
    let fs_used = crate::collect::filesystems()
        .into_iter()
        .find(|f| f.mount == root)
        .map(|f| f.used)
        .unwrap_or(scanned);
    Ok(Scan {
        ts: crate::util::now(),
        root: root.to_string(),
        fs_used,
        scanned,
        files: ctx.files.load(Ordering::Relaxed),
        dirs: ctx.dirs.load(Ordering::Relaxed),
        errors: ctx.errors.load(Ordering::Relaxed),
        duration_ms: t0.elapsed().as_millis() as i64,
        tree,
    })
}

pub fn store(c: &Connection, s: &Scan) -> Result<()> {
    let json = serde_json::to_vec(&s.tree)?;
    let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&json)?;
    let blob = enc.finish()?;
    c.execute(
        "INSERT INTO disk_scans (ts, root, fs_used, scanned, files, dirs, errors, duration_ms, tree)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![s.ts, s.root, s.fs_used as i64, s.scanned as i64, s.files as i64, s.dirs as i64,
                s.errors as i64, s.duration_ms, blob],
    )?;
    // Keep everything from the last 48h, then the newest scan per day for 90 days.
    c.execute(
        "DELETE FROM disk_scans WHERE root = ?1 AND ts < ?2 AND (ts < ?3 OR id NOT IN (
            SELECT max(id) FROM disk_scans WHERE root = ?1 GROUP BY ts / 86400))",
        params![s.root, s.ts - 48 * 3600, s.ts - 90 * 86400],
    )?;
    Ok(())
}

fn decode(blob: &[u8]) -> Option<Node> {
    let mut d = flate2::read::ZlibDecoder::new(blob);
    let mut buf = vec![];
    d.read_to_end(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

fn row_to_scan(r: &rusqlite::Row) -> rusqlite::Result<Scan> {
    let blob: Vec<u8> = r.get(9)?;
    Ok(Scan {
        ts: r.get(1)?,
        root: r.get(2)?,
        fs_used: r.get::<_, i64>(3)? as u64,
        scanned: r.get::<_, i64>(4)? as u64,
        files: r.get::<_, i64>(5)? as u64,
        dirs: r.get::<_, i64>(6)? as u64,
        errors: r.get::<_, i64>(7)? as u64,
        duration_ms: r.get(8)?,
        tree: decode(&blob).unwrap_or_default(),
    })
}

const COLS: &str = "id, ts, root, fs_used, scanned, files, dirs, errors, duration_ms, tree";

pub fn latest(c: &Connection, root: &str) -> Option<Scan> {
    c.query_row(
        &format!("SELECT {COLS} FROM disk_scans WHERE root = ?1 ORDER BY ts DESC LIMIT 1"),
        params![root],
        row_to_scan,
    )
    .ok()
}

pub fn nearest_before(c: &Connection, root: &str, ts: i64) -> Option<Scan> {
    c.query_row(
        &format!("SELECT {COLS} FROM disk_scans WHERE root = ?1 AND ts <= ?2 ORDER BY ts DESC LIMIT 1"),
        params![root, ts],
        row_to_scan,
    )
    .ok()
}

pub fn last_scan_ts(c: &Connection) -> Option<i64> {
    c.query_row("SELECT max(ts) FROM disk_scans", [], |r| r.get::<_, Option<i64>>(0))
        .ok()
        .flatten()
}

pub fn scan_roots() -> Vec<String> {
    crate::collect::filesystems()
        .into_iter()
        .filter(|f| f.used > 256 << 20)
        .map(|f| f.mount)
        .collect()
}
