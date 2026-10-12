use crate::metrics::{self as m, N};
use crate::util::now_f;
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

#[derive(Clone, Debug, Default)]
pub struct Proc {
    pub pid: i32,
    pub ppid: i32,
    pub name: String,
    pub cmd: String,
    pub user: String,
    pub state: char,
    pub cpu: f64,
    pub rss: u64,
    pub threads: u32,
    pub start: i64,
    pub read_bps: f64,
    pub write_bps: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Fs {
    pub mount: String,
    pub dev: String,
    pub fstype: String,
    pub total: u64,
    pub used: u64,
    pub avail: u64,
}

#[derive(Clone, Debug, Default)]
pub struct NetIf {
    pub name: String,
    pub rx_bps: f64,
    pub tx_bps: f64,
    pub rx_total: u64,
    pub tx_total: u64,
    pub physical: bool,
}

#[derive(Clone, Debug, Default)]
pub struct DiskDev {
    pub name: String,
    pub read_bps: f64,
    pub write_bps: f64,
    pub busy: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Group {
    pub name: String,
    pub count: usize,
    pub cpu: f64,
    pub rss: u64,
}

#[derive(Clone, Debug, Default)]
pub struct Sample {
    pub ts: f64,
    pub vals: [f64; N],
    pub cores: Vec<f64>,
    pub load: [f64; 3],
    pub mem_total: u64,
    pub mem_avail: u64,
    pub mem_free: u64,
    pub mem_shmem: u64,
    pub swap_total: u64,
    pub fs: Vec<Fs>,
    pub nets: Vec<NetIf>,
    pub disks: Vec<DiskDev>,
    pub procs: Vec<Proc>,
    pub threads: u64,
    pub uptime: f64,
}

impl Sample {
    pub fn groups(&self) -> Vec<Group> {
        let mut map: HashMap<&str, Group> = HashMap::new();
        for p in &self.procs {
            let g = map.entry(p.name.as_str()).or_insert_with(|| Group {
                name: p.name.clone(),
                ..Default::default()
            });
            g.count += 1;
            g.cpu += p.cpu;
            g.rss += p.rss;
        }
        map.into_values().collect()
    }

    pub fn top_cpu(&self) -> (String, f64) {
        self.groups()
            .into_iter()
            .max_by(|a, b| a.cpu.total_cmp(&b.cpu))
            .map(|g| (g.name, g.cpu))
            .unwrap_or_default()
    }

    pub fn top_mem(&self) -> (String, f64) {
        self.groups()
            .into_iter()
            .max_by_key(|g| g.rss)
            .map(|g| (g.name, g.rss as f64))
            .unwrap_or_default()
    }
}

struct ProcPrev {
    start: i64,
    ticks: u64,
    io: Option<(u64, u64)>,
}

pub struct Collector {
    prev_ts: f64,
    prev_cpu: Vec<[u64; 8]>,
    prev_disk: HashMap<String, (u64, u64, u64)>,
    prev_net: HashMap<String, (u64, u64)>,
    prev_procs: HashMap<i32, ProcPrev>,
    cmd_cache: HashMap<(i32, i64), (String, String)>,
    users: HashMap<u32, String>,
    phys_disks: Vec<String>,
    clk_tck: f64,
    page: u64,
    boot_time: i64,
    my_uid: u32,
    pub with_procs: bool,
}

fn read(p: impl AsRef<Path>) -> String {
    fs::read_to_string(p).unwrap_or_default()
}

fn load_users() -> HashMap<u32, String> {
    read("/etc/passwd")
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            Some((f.get(2)?.parse().ok()?, f[0].to_string()))
        })
        .collect()
}

fn physical_disks() -> Vec<String> {
    let mut v = vec![];
    if let Ok(rd) = fs::read_dir("/sys/block") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("loop") || name.starts_with("ram") || name.starts_with("zram") {
                continue;
            }
            if e.path().join("device").exists() {
                v.push(name);
            }
        }
    }
    v.sort();
    v
}

const REAL_FS: &[&str] = &[
    "ext2", "ext3", "ext4", "xfs", "btrfs", "vfat", "zfs", "f2fs", "ntfs", "ntfs3", "exfat",
    "fuseblk", "bcachefs",
];

pub fn filesystems() -> Vec<Fs> {
    let mut seen = std::collections::HashSet::new();
    let mut out = vec![];
    for l in read("/proc/self/mounts").lines() {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 3 || !REAL_FS.contains(&f[2]) || !f[0].starts_with("/dev") {
            continue;
        }
        let mount = f[1].replace("\\040", " ");
        if !seen.insert(f[0].to_string()) {
            continue;
        }
        let Ok(c) = std::ffi::CString::new(mount.clone()) else {
            continue;
        };
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
            continue;
        }
        let fr = st.f_frsize as u64;
        out.push(Fs {
            mount,
            dev: f[0].to_string(),
            fstype: f[2].to_string(),
            total: st.f_blocks as u64 * fr,
            used: (st.f_blocks as u64 - st.f_bfree as u64) * fr,
            avail: st.f_bavail as u64 * fr,
        });
    }
    out.sort_by(|a, b| a.mount.cmp(&b.mount));
    out
}

/// TCP socket count per state, v4 and v6.
pub fn sockets() -> std::collections::BTreeMap<&'static str, usize> {
    let mut states = std::collections::BTreeMap::new();
    for f in ["/proc/net/tcp", "/proc/net/tcp6"] {
        for l in read(f).lines().skip(1) {
            let st = l.split_whitespace().nth(3).unwrap_or("");
            let name = match st {
                "01" => "ESTABLISHED",
                "0A" => "LISTEN",
                "06" => "TIME_WAIT",
                "08" => "CLOSE_WAIT",
                "02" | "03" => "SYN",
                _ => "OTHER",
            };
            *states.entry(name).or_default() += 1;
        }
    }
    states
}

fn psi(kind: &str) -> f64 {
    read(format!("/proc/pressure/{kind}"))
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().find_map(|t| t.strip_prefix("avg10=")))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0.0)
}

impl Collector {
    pub fn new(with_procs: bool) -> Self {
        let boot_time = read("/proc/stat")
            .lines()
            .find_map(|l| l.strip_prefix("btime ").and_then(|v| v.trim().parse().ok()))
            .unwrap_or(0);
        Collector {
            prev_ts: 0.0,
            prev_cpu: vec![],
            prev_disk: HashMap::new(),
            prev_net: HashMap::new(),
            prev_procs: HashMap::new(),
            cmd_cache: HashMap::new(),
            users: load_users(),
            phys_disks: physical_disks(),
            clk_tck: unsafe { libc::sysconf(libc::_SC_CLK_TCK) } as f64,
            page: unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64,
            boot_time,
            my_uid: unsafe { libc::getuid() },
            with_procs,
        }
    }

    pub fn sample(&mut self) -> Sample {
        let ts = now_f();
        let dt = if self.prev_ts > 0.0 { (ts - self.prev_ts).max(0.001) } else { 0.0 };
        let mut s = Sample { ts, ..Default::default() };

        // CPU
        let stat = read("/proc/stat");
        let mut cur_cpu = vec![];
        for l in stat.lines().filter(|l| l.starts_with("cpu")) {
            let mut a = [0u64; 8];
            for (i, v) in l.split_whitespace().skip(1).take(8).enumerate() {
                a[i] = v.parse().unwrap_or(0);
            }
            cur_cpu.push(a);
        }
        if self.prev_cpu.len() == cur_cpu.len() {
            for (i, (c, p)) in cur_cpu.iter().zip(&self.prev_cpu).enumerate() {
                let d: Vec<f64> = (0..8).map(|k| c[k].saturating_sub(p[k]) as f64).collect();
                let total: f64 = d.iter().sum::<f64>().max(1.0);
                let idle = d[3] + d[4];
                let busy = (total - idle) / total * 100.0;
                if i == 0 {
                    s.vals[m::CPU] = busy;
                    s.vals[m::CPU_USER] = (d[0] + d[1]) / total * 100.0;
                    s.vals[m::CPU_SYS] = (d[2] + d[5] + d[6] + d[7]) / total * 100.0;
                    s.vals[m::CPU_IOWAIT] = d[4] / total * 100.0;
                } else {
                    s.cores.push(busy);
                }
            }
        } else {
            s.cores = vec![0.0; cur_cpu.len().saturating_sub(1)];
        }
        self.prev_cpu = cur_cpu;

        // Load
        let la = read("/proc/loadavg");
        let lf: Vec<&str> = la.split_whitespace().collect();
        for i in 0..3 {
            s.load[i] = lf.get(i).and_then(|v| v.parse().ok()).unwrap_or(0.0);
        }
        s.threads = lf
            .get(3)
            .and_then(|v| v.split('/').nth(1))
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        s.vals[m::LOAD1] = s.load[0];
        s.uptime = read("/proc/uptime")
            .split_whitespace()
            .next()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.0);

        // Memory
        let mut mi: HashMap<&str, u64> = HashMap::new();
        let meminfo = read("/proc/meminfo");
        for l in meminfo.lines() {
            let mut it = l.split_whitespace();
            if let (Some(k), Some(v)) = (it.next(), it.next()) {
                mi.insert(k.trim_end_matches(':'), v.parse::<u64>().unwrap_or(0) * 1024);
            }
        }
        let g = |k: &str| *mi.get(k).unwrap_or(&0);
        s.mem_total = g("MemTotal");
        s.mem_avail = g("MemAvailable");
        s.mem_free = g("MemFree");
        s.mem_shmem = g("Shmem");
        s.swap_total = g("SwapTotal");
        s.vals[m::MEM_USED] = s.mem_total.saturating_sub(s.mem_avail) as f64;
        s.vals[m::MEM_CACHE] = (g("Buffers") + g("Cached") + g("SReclaimable")) as f64;
        s.vals[m::SWAP_USED] = s.swap_total.saturating_sub(g("SwapFree")) as f64;

        // Disk IO
        let mut busy_max: f64 = 0.0;
        for l in read("/proc/diskstats").lines() {
            let f: Vec<&str> = l.split_whitespace().collect();
            if f.len() < 13 || !self.phys_disks.iter().any(|d| d == f[2]) {
                continue;
            }
            let rd = f[5].parse::<u64>().unwrap_or(0) * 512;
            let wr = f[9].parse::<u64>().unwrap_or(0) * 512;
            let ticks = f[12].parse::<u64>().unwrap_or(0);
            let mut dev = DiskDev {
                name: f[2].to_string(),
                ..Default::default()
            };
            if let Some(&(prd, pwr, pt)) = self.prev_disk.get(f[2]) {
                if dt > 0.0 {
                    dev.read_bps = rd.saturating_sub(prd) as f64 / dt;
                    dev.write_bps = wr.saturating_sub(pwr) as f64 / dt;
                    dev.busy = (ticks.saturating_sub(pt) as f64 / (dt * 1000.0) * 100.0).min(100.0);
                }
            }
            self.prev_disk.insert(f[2].to_string(), (rd, wr, ticks));
            s.vals[m::DISK_READ] += dev.read_bps;
            s.vals[m::DISK_WRITE] += dev.write_bps;
            busy_max = busy_max.max(dev.busy);
            s.disks.push(dev);
        }
        s.vals[m::DISK_BUSY] = busy_max;

        // Network
        for l in read("/proc/net/dev").lines().skip(2) {
            let Some((name, rest)) = l.split_once(':') else { continue };
            let name = name.trim();
            let f: Vec<u64> = rest.split_whitespace().map(|v| v.parse().unwrap_or(0)).collect();
            if f.len() < 9 {
                continue;
            }
            let (rx, tx) = (f[0], f[8]);
            let mut n = NetIf {
                name: name.to_string(),
                rx_total: rx,
                tx_total: tx,
                physical: Path::new(&format!("/sys/class/net/{name}/device")).exists(),
                ..Default::default()
            };
            if let Some(&(prx, ptx)) = self.prev_net.get(name) {
                if dt > 0.0 {
                    n.rx_bps = rx.saturating_sub(prx) as f64 / dt;
                    n.tx_bps = tx.saturating_sub(ptx) as f64 / dt;
                }
            }
            self.prev_net.insert(name.to_string(), (rx, tx));
            s.nets.push(n);
        }
        let any_phys = s.nets.iter().any(|n| n.physical);
        for n in &s.nets {
            if n.name != "lo" && (n.physical || !any_phys) {
                s.vals[m::NET_RX] += n.rx_bps;
                s.vals[m::NET_TX] += n.tx_bps;
            }
        }

        // Filesystems
        s.fs = filesystems();
        s.vals[m::FS_USED] = s
            .fs
            .iter()
            .find(|f| f.mount == "/")
            .map(|f| f.used as f64)
            .unwrap_or(0.0);

        s.vals[m::PSI_CPU] = psi("cpu");
        s.vals[m::PSI_MEM] = psi("memory");
        s.vals[m::PSI_IO] = psi("io");

        if self.with_procs {
            self.procs(&mut s, dt);
        } else {
            s.vals[m::PROCS] = fs::read_dir("/proc")
                .map(|rd| {
                    rd.flatten()
                        .filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
                        .count() as f64
                })
                .unwrap_or(0.0);
        }
        self.prev_ts = ts;
        s
    }

    fn procs(&mut self, s: &mut Sample, dt: f64) {
        let mut next_prev = HashMap::with_capacity(self.prev_procs.len());
        let Ok(rd) = fs::read_dir("/proc") else { return };
        for e in rd.flatten() {
            let fname = e.file_name();
            let Some(pid) = fname.to_str().and_then(|v| v.parse::<i32>().ok()) else {
                continue;
            };
            let base = e.path();
            let Ok(stat) = fs::read_to_string(base.join("stat")) else { continue };
            let (Some(o), Some(c)) = (stat.find('('), stat.rfind(')')) else { continue };
            let comm = &stat[o + 1..c];
            let rest: Vec<&str> = stat[c + 2..].split_whitespace().collect();
            if rest.len() < 22 {
                continue;
            }
            let state = rest[0].chars().next().unwrap_or('?');
            let ppid = rest[1].parse().unwrap_or(0);
            let ticks = rest[11].parse::<u64>().unwrap_or(0) + rest[12].parse::<u64>().unwrap_or(0);
            let threads = rest[17].parse().unwrap_or(1);
            let start_ticks = rest[19].parse::<u64>().unwrap_or(0);
            let rss = rest[21].parse::<u64>().unwrap_or(0) * self.page;
            let start = self.boot_time + (start_ticks as f64 / self.clk_tck) as i64;
            let uid = e.metadata().map(|md| md.uid()).unwrap_or(0);

            let key = (pid, start);
            let (name, cmd) = match self.cmd_cache.get(&key) {
                Some(v) => v.clone(),
                None => {
                    let raw = fs::read(base.join("cmdline")).unwrap_or_default();
                    let parts: Vec<String> = raw
                        .split(|&b| b == 0)
                        .filter(|p| !p.is_empty())
                        .map(|p| String::from_utf8_lossy(p).to_string())
                        .collect();
                    let v = if parts.is_empty() {
                        (format!("[{comm}]"), format!("[{comm}]"))
                    } else {
                        let a0 = parts[0].split(' ').next().unwrap_or("");
                        let b = a0.rsplit('/').next().unwrap_or(a0).trim_end_matches(':');
                        let name = if b.is_empty() { comm.to_string() } else { b.to_string() };
                        (name, parts.join(" "))
                    };
                    self.cmd_cache.insert(key, v.clone());
                    v
                }
            };

            let io = if uid == self.my_uid || self.my_uid == 0 {
                fs::read_to_string(base.join("io")).ok().map(|t| {
                    let mut r: u64 = 0;
                    let mut w: u64 = 0;
                    for l in t.lines() {
                        if let Some(v) = l.strip_prefix("read_bytes: ") {
                            r = v.trim().parse().unwrap_or(0);
                        } else if let Some(v) = l.strip_prefix("write_bytes: ") {
                            w = v.trim().parse().unwrap_or(0);
                        }
                    }
                    (r, w)
                })
            } else {
                None
            };

            let mut p = Proc {
                pid,
                ppid,
                name,
                cmd,
                user: self.users.get(&uid).cloned().unwrap_or_else(|| uid.to_string()),
                state,
                rss,
                threads,
                start,
                ..Default::default()
            };
            if let Some(pv) = self.prev_procs.get(&pid).filter(|pv| pv.start == start) {
                if dt > 0.0 {
                    p.cpu = ticks.saturating_sub(pv.ticks) as f64 / self.clk_tck / dt * 100.0;
                    if let (Some((r, w)), Some((pr, pw))) = (io, pv.io) {
                        p.read_bps = r.saturating_sub(pr) as f64 / dt;
                        p.write_bps = w.saturating_sub(pw) as f64 / dt;
                    }
                }
            }
            next_prev.insert(pid, ProcPrev { start, ticks, io });
            s.procs.push(p);
        }
        self.prev_procs = next_prev;
        if self.cmd_cache.len() > s.procs.len() * 2 + 1000 {
            let live: std::collections::HashSet<(i32, i64)> =
                s.procs.iter().map(|p| (p.pid, p.start)).collect();
            self.cmd_cache.retain(|k, _| live.contains(k));
        }
        s.vals[m::PROCS] = s.procs.len() as f64;
    }
}
