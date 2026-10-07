use chrono::{Local, TimeZone};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn now_f() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn now() -> i64 {
    now_f() as i64
}

pub fn data_dir() -> PathBuf {
    if let Ok(p) = std::env::var("MON_DATA_DIR") {
        return PathBuf::from(p);
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".local/share/mon")
}

/// Per-core history ring shared by the logger with the TUI. Lives on tmpfs: it's rewritten
/// every second and only matters while the machine is up.
pub fn cores_path() -> PathBuf {
    let uid = unsafe { libc::getuid() };
    let run = PathBuf::from(format!("/run/user/{uid}"));
    if run.is_dir() { run.join("mon-cores.bin") } else { std::env::temp_dir().join(format!("mon-cores-{uid}.bin")) }
}

pub fn write_cores(hist: &std::collections::VecDeque<Vec<u8>>) {
    let n = hist.back().map(|v| v.len()).unwrap_or(0);
    let mut buf = Vec::with_capacity(8 + hist.len() * n);
    buf.extend_from_slice(&(n as u32).to_le_bytes());
    buf.extend_from_slice(&(hist.len() as u32).to_le_bytes());
    for row in hist {
        let mut r = row.clone();
        r.resize(n, 0);
        buf.extend_from_slice(&r);
    }
    let p = cores_path();
    let tmp = p.with_extension("tmp");
    if std::fs::write(&tmp, &buf).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

pub fn read_cores() -> Vec<Vec<f32>> {
    let p = cores_path();
    let fresh = std::fs::metadata(&p)
        .and_then(|m| m.modified())
        .map(|t| t.elapsed().map(|e| e.as_secs() < 5).unwrap_or(false))
        .unwrap_or(false);
    let Ok(b) = std::fs::read(&p) else { return vec![] };
    if !fresh || b.len() < 8 {
        return vec![];
    }
    let n = u32::from_le_bytes(b[0..4].try_into().unwrap()) as usize;
    let count = u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize;
    if n == 0 || b.len() < 8 + n * count {
        return vec![];
    }
    b[8..8 + n * count]
        .chunks(n)
        .map(|r| r.iter().map(|&v| v as f32 / 2.55).collect())
        .collect()
}

pub fn db_path() -> PathBuf {
    data_dir().join("mon.db")
}

pub fn fmt_bytes(b: f64) -> String {
    let units = ["B", "K", "M", "G", "T", "P"];
    let mut v = b.abs();
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    let sign = if b < 0.0 { "-" } else { "" };
    if i == 0 {
        format!("{sign}{v:.0}{}", units[i])
    } else if v >= 100.0 {
        format!("{sign}{v:.0}{}", units[i])
    } else if v >= 10.0 {
        format!("{sign}{v:.1}{}", units[i])
    } else {
        format!("{sign}{v:.2}{}", units[i])
    }
}

pub fn fmt_rate(b: f64) -> String {
    format!("{}/s", fmt_bytes(b))
}

pub fn fmt_dur(secs: i64) -> String {
    let s = secs.max(0);
    let (d, h, m, sec) = (s / 86400, (s % 86400) / 3600, (s % 3600) / 60, s % 60);
    if d > 0 {
        format!("{d}d{h:02}h")
    } else if h > 0 {
        format!("{h}h{m:02}m")
    } else if m > 0 {
        format!("{m}m{sec:02}s")
    } else {
        format!("{sec}s")
    }
}

pub fn fmt_ago(ts: i64) -> String {
    let d = now() - ts;
    if d < 5 {
        "now".into()
    } else {
        format!("{} ago", fmt_dur(d))
    }
}

pub fn fmt_ts(ts: i64, with_date: bool) -> String {
    match Local.timestamp_opt(ts, 0).single() {
        Some(t) if with_date => t.format("%Y-%m-%d %H:%M:%S").to_string(),
        Some(t) => t.format("%H:%M:%S").to_string(),
        None => "?".into(),
    }
}

pub fn fmt_ts_short(ts: i64, span: i64) -> String {
    let Some(t) = Local.timestamp_opt(ts, 0).single() else {
        return "?".into();
    };
    if span <= 3 * 3600 {
        t.format("%H:%M:%S").to_string()
    } else if span <= 2 * 86400 {
        t.format("%H:%M").to_string()
    } else if span <= 120 * 86400 {
        t.format("%b %d").to_string()
    } else {
        t.format("%Y-%m").to_string()
    }
}

pub fn truncate(s: &str, w: usize) -> String {
    if s.chars().count() <= w {
        s.to_string()
    } else if w == 0 {
        String::new()
    } else {
        let mut o: String = s.chars().take(w - 1).collect();
        o.push('…');
        o
    }
}

pub fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "localhost".into())
}
