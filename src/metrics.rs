#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Unit {
    Pct,
    Bytes,
    Rate,
    Num,
}

pub struct MetricDef {
    pub key: &'static str,
    pub label: &'static str,
    pub unit: Unit,
}

pub const CPU: usize = 0;
pub const CPU_USER: usize = 1;
pub const CPU_SYS: usize = 2;
pub const CPU_IOWAIT: usize = 3;
pub const LOAD1: usize = 4;
pub const MEM_USED: usize = 5;
pub const MEM_CACHE: usize = 6;
pub const SWAP_USED: usize = 7;
pub const DISK_READ: usize = 8;
pub const DISK_WRITE: usize = 9;
pub const DISK_BUSY: usize = 10;
pub const NET_RX: usize = 11;
pub const NET_TX: usize = 12;
pub const FS_USED: usize = 13;
pub const PROCS: usize = 14;
pub const PSI_CPU: usize = 15;
pub const PSI_MEM: usize = 16;
pub const PSI_IO: usize = 17;
pub const N: usize = 18;

pub const METRICS: [MetricDef; N] = [
    MetricDef { key: "cpu", label: "CPU", unit: Unit::Pct },
    MetricDef { key: "cpu_user", label: "CPU user", unit: Unit::Pct },
    MetricDef { key: "cpu_sys", label: "CPU system", unit: Unit::Pct },
    MetricDef { key: "cpu_iowait", label: "CPU iowait", unit: Unit::Pct },
    MetricDef { key: "load1", label: "Load 1m", unit: Unit::Num },
    MetricDef { key: "mem_used", label: "Memory used", unit: Unit::Bytes },
    MetricDef { key: "mem_cache", label: "Page cache", unit: Unit::Bytes },
    MetricDef { key: "swap_used", label: "Swap used", unit: Unit::Bytes },
    MetricDef { key: "disk_read", label: "Disk read", unit: Unit::Rate },
    MetricDef { key: "disk_write", label: "Disk write", unit: Unit::Rate },
    MetricDef { key: "disk_busy", label: "Disk busy", unit: Unit::Pct },
    MetricDef { key: "net_rx", label: "Net down", unit: Unit::Rate },
    MetricDef { key: "net_tx", label: "Net up", unit: Unit::Rate },
    MetricDef { key: "fs_used", label: "Root disk used", unit: Unit::Bytes },
    MetricDef { key: "procs", label: "Processes", unit: Unit::Num },
    MetricDef { key: "psi_cpu", label: "CPU pressure", unit: Unit::Pct },
    MetricDef { key: "psi_mem", label: "Mem pressure", unit: Unit::Pct },
    MetricDef { key: "psi_io", label: "IO pressure", unit: Unit::Pct },
];

pub fn fmt(unit: Unit, v: f64) -> String {
    match unit {
        Unit::Pct => format!("{v:.1}%"),
        Unit::Bytes => crate::util::fmt_bytes(v),
        Unit::Rate => crate::util::fmt_rate(v),
        Unit::Num => {
            if v >= 100.0 {
                format!("{v:.0}")
            } else {
                format!("{v:.2}")
            }
        }
    }
}

pub fn fmt_m(i: usize, v: f64) -> String {
    fmt(METRICS[i].unit, v)
}
