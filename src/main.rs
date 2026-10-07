mod collect;
mod daemon;
mod metrics;
mod scan;
mod store;
mod tui;
mod util;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "mon", about = "System usage monitor // logger + TUI", version)]
struct Cli {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    /// Graphics mode: auto, kitty, or text
    #[arg(long, default_value = "auto", global = true)]
    gfx: String,
    /// Pixel size of one terminal cell (e.g. 16x32), for terminals that don't report it
    #[arg(long, global = true)]
    cell: Option<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the background logger (normally via systemd)
    Daemon,
    /// Install and start the logger as a systemd user service
    Install,
    /// Scan disk usage of every real filesystem
    Scan {
        /// Save the result to the database
        #[arg(long)]
        store: bool,
        /// Only scan this mount point
        root: Option<String>,
    },
    /// Print logger status, database size, and all-time records
    Status,
    /// Report what the terminal says about kitty graphics and cell size
    #[command(hide = true)]
    Probe,
    /// Render a tab to a PNG (development aid)
    #[command(hide = true)]
    Shot {
        #[arg(default_value = "1")]
        tab: usize,
        #[arg(long, default_value = "/tmp/mon-shot.png")]
        out: String,
        #[arg(long, default_value_t = 200)]
        cols: u16,
        #[arg(long, default_value_t = 56)]
        rows: u16,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        None => tui::run(&cli.gfx, cli.cell.or_else(|| std::env::var("MON_CELL").ok())),
        Some(Cmd::Daemon) => daemon::run(),
        Some(Cmd::Install) => daemon::install(),
        Some(Cmd::Scan { store, root }) => {
            let roots = match root {
                Some(r) => vec![r],
                None => scan::scan_roots(),
            };
            let db = if store { Some(store::open_rw(&util::db_path())?) } else { None };
            for r in roots {
                let s = scan::scan(&r)?;
                println!(
                    "{:<12} scanned {:>9} of {:>9} used  {} files  {} dirs  {} unreadable  {} ms",
                    s.root,
                    util::fmt_bytes(s.scanned as f64),
                    util::fmt_bytes(s.fs_used as f64),
                    s.files,
                    s.dirs,
                    s.errors,
                    s.duration_ms
                );
                if let Some(db) = &db {
                    scan::store(db, &s)?;
                }
            }
            Ok(())
        }
        Some(Cmd::Status) => status(),
        Some(Cmd::Probe) => {
            crossterm::terminal::enable_raw_mode()?;
            let p = tui::gfx::probe();
            crossterm::terminal::disable_raw_mode()?;
            println!("kitty graphics: {}  cell px: {:?}", if p.kitty { "YES" } else { "no" }, p.cell);
            Ok(())
        }
        Some(Cmd::Shot { tab, out, cols, rows }) => tui::shot(tab, &out, cols, rows),
    }
}

fn status() -> Result<()> {
    let p = util::db_path();
    if !p.exists() {
        println!("no database at {} — run `mon install`", p.display());
        return Ok(());
    }
    let size: u64 = ["", "-wal", "-shm"]
        .iter()
        .filter_map(|s| std::fs::metadata(format!("{}{s}", p.display())).ok())
        .map(|m| m.len())
        .sum();
    let c = store::open_ro(&p)?;
    let last = store::last_ts(&c, "s1");
    let online = last.is_some_and(|t| util::now() - t < 5);
    println!("database  {}  ({})", p.display(), util::fmt_bytes(size as f64));
    println!(
        "logger    {}  last sample {}",
        if online { "ONLINE" } else { "OFFLINE" },
        last.map(util::fmt_ago).unwrap_or_else(|| "never".into())
    );
    for (t, n, min) in store::tier_counts(&c) {
        println!(
            "  tier {t:<4} {n:>7} rows  since {}",
            min.map(|m| util::fmt_ts(m, true)).unwrap_or_else(|| "-".into())
        );
    }
    let recs = store::load_records(&c)?;
    println!("all-time peaks:");
    for m in metrics::METRICS.iter() {
        if let Some(r) = recs.get(m.key) {
            println!(
                "  {:<16} {:>12}  {}  {}",
                m.label,
                metrics::fmt(m.unit, r.value),
                util::fmt_ts(r.ts, true),
                r.ctx
            );
        }
    }
    Ok(())
}
