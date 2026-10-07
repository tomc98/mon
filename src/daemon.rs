use crate::collect::Collector;
use crate::metrics::{METRICS, N};
use crate::store::{self, Accum, ProcPeak, Record, TIERS};
use crate::util::{self, now};
use anyhow::{bail, Result};
use std::collections::HashMap;
use std::os::unix::io::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const SCAN_EVERY: i64 = 3600;

pub fn lock() -> Result<std::fs::File> {
    std::fs::create_dir_all(util::data_dir())?;
    let f = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(util::data_dir().join("daemon.lock"))?;
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        bail!("another mon daemon is already running");
    }
    Ok(f)
}

pub fn run() -> Result<()> {
    let _lock = lock()?;
    let mut db = store::open_rw(&util::db_path())?;
    store::set_meta(&db, "daemon_pid", &std::process::id().to_string())?;
    store::set_meta(&db, "daemon_started", &now().to_string())?;
    eprintln!("mon daemon: logging to {}", util::db_path().display());

    let mut col = Collector::new(true);
    let mut accs: Vec<Accum> = TIERS.iter().map(|_| Accum::new()).collect();
    let mut records = store::load_records(&db)?;
    let mut records_dirty = false;
    let mut peaks: HashMap<String, ProcPeak> = store::load_proc_peaks(&db)?
        .into_iter()
        .map(|p| (p.name.clone(), p))
        .collect();
    let mut last_records_flush = Instant::now();
    let mut last_peaks_flush = Instant::now();
    let mut last_prune = Instant::now() - Duration::from_secs(3600);
    let mut scan_child: Option<Child> = None;
    let mut next_scan = match crate::scan::last_scan_ts(&db) {
        Some(t) if now() - t < SCAN_EVERY => t + SCAN_EVERY,
        _ => now() + 30,
    };

    let mut cores: std::collections::VecDeque<Vec<u8>> = std::collections::VecDeque::new();
    col.sample();
    loop {
        let frac = util::now_f().fract();
        std::thread::sleep(Duration::from_secs_f64(1.0 - frac + 0.005));
        let s = col.sample();
        let ts = s.ts as i64;
        cores.push_back(s.cores.iter().map(|&v| (v * 2.55).round().clamp(0.0, 255.0) as u8).collect());
        while cores.len() > 600 {
            cores.pop_front();
        }
        util::write_cores(&cores);
        let top_cpu = s.top_cpu();
        let top_mem = s.top_mem();

        let tx = db.transaction()?;
        for (i, t) in TIERS.iter().enumerate() {
            let bucket = store::bucket(ts, t.secs);
            let a = &mut accs[i];
            if a.bucket != bucket {
                if a.n > 0 {
                    store::write_point(&tx, t.name, &a.point(), a.n)?;
                }
                *a = Accum::new();
                a.bucket = bucket;
            }
            a.add(&s.vals, &top_cpu, &top_mem);
        }
        // s1 rows are written immediately so readers see a live stream. Coarser tiers
        // flush their partial bucket every minute; the upsert merges partials, so a
        // restart loses at most a minute.
        let flush_all = ts % 60 == 0;
        for (i, t) in TIERS.iter().enumerate() {
            if i == 0 || flush_all {
                let a = &mut accs[i];
                if a.n > 0 {
                    store::write_point(&tx, t.name, &a.point(), a.n)?;
                }
                let bucket = a.bucket;
                *a = Accum::new();
                a.bucket = bucket;
            }
        }
        tx.commit()?;

        for i in 0..N {
            let key = METRICS[i].key;
            let v = s.vals[i];
            let cur = records.get(key).map(|r| r.value).unwrap_or(f64::MIN);
            if v > cur && v > 0.0 {
                let ctx = if key.starts_with("mem") || key.starts_with("swap") {
                    top_mem.0.clone()
                } else {
                    top_cpu.0.clone()
                };
                records.insert(key.to_string(), Record { value: v, ts, ctx });
                records_dirty = true;
            }
        }
        for (k, v) in [("mem_total", s.mem_total as f64), ("swap_total", s.swap_total as f64)] {
            records.insert(k.into(), Record { value: v, ts, ctx: String::new() });
        }
        for g in s.groups() {
            let p = peaks.entry(g.name.clone()).or_insert_with(|| ProcPeak {
                name: g.name.clone(),
                ..Default::default()
            });
            p.last_seen = ts;
            if g.cpu > p.max_cpu {
                p.max_cpu = g.cpu;
                p.max_cpu_ts = ts;
            }
            if g.rss as f64 > p.max_rss {
                p.max_rss = g.rss as f64;
                p.max_rss_ts = ts;
            }
        }

        if records_dirty && last_records_flush.elapsed() > Duration::from_secs(10) {
            let tx = db.transaction()?;
            for (k, r) in &records {
                store::save_record(&tx, k, r)?;
            }
            tx.commit()?;
            records_dirty = false;
            last_records_flush = Instant::now();
        }
        if last_peaks_flush.elapsed() > Duration::from_secs(60) {
            if peaks.len() > 400 {
                let mut by_rss: Vec<&ProcPeak> = peaks.values().collect();
                by_rss.sort_by(|a, b| b.max_rss.total_cmp(&a.max_rss));
                let mut keep: std::collections::HashSet<String> =
                    by_rss.iter().take(200).map(|p| p.name.clone()).collect();
                let mut by_cpu: Vec<&ProcPeak> = peaks.values().collect();
                by_cpu.sort_by(|a, b| b.max_cpu.total_cmp(&a.max_cpu));
                keep.extend(by_cpu.iter().take(200).map(|p| p.name.clone()));
                peaks.retain(|k, _| keep.contains(k));
            }
            let v: Vec<ProcPeak> = peaks.values().cloned().collect();
            store::save_proc_peaks(&mut db, &v)?;
            last_peaks_flush = Instant::now();
        }
        if last_prune.elapsed() > Duration::from_secs(300) {
            store::prune(&db, ts)?;
            last_prune = Instant::now();
        }

        if let Some(ch) = scan_child.as_mut() {
            if !matches!(ch.try_wait(), Ok(None)) {
                scan_child = None;
            }
        }
        if scan_child.is_none() && ts >= next_scan {
            scan_child = spawn_scan().ok();
            next_scan = ts + SCAN_EVERY;
        }
    }
}

pub fn spawn_scan() -> Result<Child> {
    let exe = std::env::current_exe()?;
    let mut cmd = if which("ionice") {
        let mut c = Command::new("nice");
        c.args(["-n", "19", "ionice", "-c", "3"]).arg(exe);
        c
    } else {
        let mut c = Command::new("nice");
        c.args(["-n", "19"]).arg(exe);
        c
    };
    Ok(cmd
        .args(["scan", "--store"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?)
}

fn which(bin: &str) -> bool {
    std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .any(|d| std::path::Path::new(d).join(bin).exists())
}

pub fn install() -> Result<()> {
    let exe = std::env::current_exe()?;
    let home = std::env::var("HOME")?;
    let dir = std::path::PathBuf::from(&home).join(".config/systemd/user");
    std::fs::create_dir_all(&dir)?;
    // systemd doesn't inherit the shell's TZ; carry it so day buckets match the TUI's local time
    let tz = std::env::var("TZ").map(|t| format!("Environment=TZ={t}\n")).unwrap_or_default();
    let unit = format!(
        "[Unit]\nDescription=mon system usage logger\n\n[Service]\nExecStart={} daemon\n{tz}Restart=always\nRestartSec=5\nNice=5\n\n[Install]\nWantedBy=default.target\n",
        exe.display()
    );
    std::fs::write(dir.join("mon.service"), unit)?;
    let ok = Command::new("systemctl").args(["--user", "daemon-reload"]).status()?.success()
        && Command::new("systemctl")
            .args(["--user", "enable", "--now", "mon.service"])
            .status()?
            .success();
    if !ok {
        bail!("systemctl failed");
    }
    let _ = Command::new("systemctl").args(["--user", "restart", "mon.service"]).status();
    let user = std::env::var("USER").unwrap_or_default();
    let lingering = Command::new("loginctl")
        .args(["show-user", &user, "-p", "Linger"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("yes"))
        .unwrap_or(false);
    println!("mon.service installed and running (logs: journalctl --user -u mon)");
    if !lingering {
        println!("note: run `sudo loginctl enable-linger {user}` so it keeps logging while you're logged out");
    }
    Ok(())
}
