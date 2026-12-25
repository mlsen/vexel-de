use std::collections::{HashMap, VecDeque};
use std::fs;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::process::Command;

use vexel_i18n::format_decimal;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserServiceInfo {
    pub unit: String,
    pub load: String,
    pub active: String,
    pub sub: String,
    pub description: String,
}

pub fn parse_systemctl_units(raw: &str) -> Vec<UserServiceInfo> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim().trim_start_matches(['●', '×', '*']).trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(unit) = parts.next() else {
            continue;
        };
        if !unit.ends_with(".service") {
            continue;
        }
        let Some(load) = parts.next() else {
            continue;
        };
        let Some(active) = parts.next() else {
            continue;
        };
        let Some(sub) = parts.next() else {
            continue;
        };
        let description = parts.collect::<Vec<_>>().join(" ");
        out.push(UserServiceInfo {
            unit: unit.to_string(),
            load: load.to_string(),
            active: active.to_string(),
            sub: sub.to_string(),
            description,
        });
    }
    out.sort_by(|a, b| {
        let rank = |s: &str| match s {
            "failed" => 0,
            "active" => 1,
            _ => 2,
        };
        rank(&a.active)
            .cmp(&rank(&b.active))
            .then_with(|| a.unit.cmp(&b.unit))
    });
    out
}

pub fn list_user_services() -> Result<Vec<UserServiceInfo>, String> {
    let output = vexel_protocol::sys::run_cmd_timeout(
        "systemctl",
        &[
            "--user",
            "list-units",
            "--type=service",
            "--all",
            "--no-legend",
            "--no-pager",
            "--plain",
        ],
        std::time::Duration::from_secs(8),
    );
    service_list_result(output)
}

fn service_list_result(
    output: Option<std::process::Output>,
) -> Result<Vec<UserServiceInfo>, String> {
    let failed = || vexel_i18n::t("taskmgr.err_service_list");
    let output = output.ok_or_else(failed)?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        let message = error.trim().lines().next().unwrap_or_default();
        return Err(if message.is_empty() {
            failed()
        } else {
            message.to_string()
        });
    }
    Ok(parse_systemctl_units(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

pub fn control_user_service(unit: &str, action: &str) -> Result<(), String> {
    let out = Command::new("systemctl")
        .args(["--user", action, "--", unit])
        .output()
        .map_err(|e| vexel_i18n::tf("taskmgr.err_systemctl", &[("error", &e.to_string())]))?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            let command = format!("systemctl --user {action} {unit}");
            vexel_i18n::tf("taskmgr.err_command", &[("command", &command)])
        } else {
            stderr
        })
    }
}

pub const HISTORY_LEN: usize = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcSortCol {
    Name,
    Pid,
    Cpu,
    Mem,
    State,
}

#[derive(Debug, Clone)]
pub struct ProcEntry {
    pub pid: i32,
    /// Start time in clock ticks since boot: together with the pid it identifies the
    /// process, the pid alone is reused once the process is gone.
    pub starttime: u64,
    pub name: String,
    pub cmdline: String,
    pub state: char,
    pub cpu_pct: f32,
    pub rss_kib: u64,
    pub pss_kib: Option<u64>,
    pub threads: u32,
}

impl ProcEntry {
    /// The query is lowercased once for the entire process table.
    pub fn matches_filter(&self, query: &str) -> bool {
        self.name.to_lowercase().contains(query)
            || self.cmdline.to_lowercase().contains(query)
            || (query.bytes().all(|b| b.is_ascii_digit()) && self.pid.to_string().contains(query))
    }

    pub fn display_mem_kib(&self) -> u64 {
        self.pss_kib.unwrap_or(self.rss_kib)
    }

    pub fn is_vexel(&self) -> bool {
        self.name.starts_with("vexel-")
    }

    /// Core always-running desktop environment daemons covered by the 50 MiB DE budget
    /// (excludes on-demand user apps like `vexel-taskmgr`, `vexel-files`, `vexel-view`, etc.).
    pub fn is_vexel_core(&self) -> bool {
        matches!(
            self.name.as_str(),
            "vexel-wm" | "vexel-shell" | "vexel-polkit"
        )
    }
}

#[derive(Debug, Clone, Default)]
struct CpuTicks {
    total: u64,
    idle: u64,
}

#[derive(Debug, Clone)]
pub struct SystemSnapshot {
    pub cpu_total_pct: f32,
    pub per_core_pct: Vec<f32>,
    pub mem_total_kib: u64,
    pub mem_used_kib: u64,
    pub mem_cached_kib: u64,
    pub swap_total_kib: u64,
    pub swap_used_kib: u64,
    pub load_avg: String,
    pub uptime_str: String,
    pub kernel_str: String,
    pub total_procs: usize,
    pub total_threads: u32,
    pub vexel_pss_kib: u64,
    pub vexel_core_pss_kib: u64,
    pub processes: Vec<ProcEntry>,
    pub cpu_history: VecDeque<f32>,
    pub mem_history: VecDeque<f32>,
}

/// PSS (`smaps_rollup`) is read only every this many samples: reading it walks the
/// target's whole VMA tree under its `mmap_lock` (incl. the compositor's).
const PSS_EVERY_N_SAMPLES: u64 = 5;

/// Per-process data that never changes for a given (pid, starttime): display name +
/// command line, so `/proc/<pid>/cmdline` is read once per process instead of every second.
struct ProcIdentity {
    starttime: u64,
    /// Kernel comm at the time of reading; changes on `exec`, which invalidates the entry.
    comm: String,
    name: String,
    cmdline: String,
}

struct PssCacheEntry {
    starttime: u64,
    pss_kib: Option<u64>,
    sampled_at: u64,
}

pub struct MetricsSampler {
    prev_total: CpuTicks,
    prev_cores: Vec<CpuTicks>,
    /// pid -> (start time, CPU ticks) at the last process scan.
    prev_proc_ticks: HashMap<i32, (u64, u64)>,
    /// Total CPU ticks at the last process scan: the denominator for per-process
    /// CPU%, which must span the same interval as `prev_proc_ticks` (samples on
    /// the Services tab update `prev_total` without scanning processes).
    proc_scan_total: u64,
    page_size_kib: u64,
    num_cpus: f32,
    kernel_str: String,
    cpu_history: VecDeque<f32>,
    mem_history: VecDeque<f32>,
    identities: HashMap<i32, ProcIdentity>,
    pss_cache: HashMap<i32, PssCacheEntry>,
    sample_count: u64,
}

impl MetricsSampler {
    pub fn new() -> Self {
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
        let (total, cores) = read_cpu_ticks();
        let proc_scan_total = total.total;
        let num_cpus = cores.len().max(1) as f32;
        let kernel_str = read_kernel_release();

        let cpu_history = VecDeque::with_capacity(HISTORY_LEN);
        let mem_history = VecDeque::with_capacity(HISTORY_LEN);

        Self {
            prev_total: total,
            prev_cores: cores,
            prev_proc_ticks: HashMap::new(),
            proc_scan_total,
            page_size_kib: page_size / 1024,
            num_cpus,
            kernel_str,
            cpu_history,
            mem_history,
            identities: HashMap::new(),
            pss_cache: HashMap::new(),
            sample_count: 0,
        }
    }

    pub fn sample(
        &mut self,
        sort_col: ProcSortCol,
        sort_asc: bool,
        scan_procs: bool,
    ) -> SystemSnapshot {
        let (cur_total, cur_cores) = read_cpu_ticks();
        let total_delta = cur_total.total.saturating_sub(self.proc_scan_total);
        let cur_total_ticks = cur_total.total;
        let cpu_total_pct = calc_cpu_pct(&self.prev_total, &cur_total);

        let mut per_core_pct = Vec::with_capacity(cur_cores.len());
        for (i, c) in cur_cores.iter().enumerate() {
            let pct = self
                .prev_cores
                .get(i)
                .map(|p| calc_cpu_pct(p, c))
                .unwrap_or(0.0);
            per_core_pct.push(pct);
        }
        self.prev_total = cur_total;
        self.prev_cores = cur_cores;

        let (mem_total_kib, mem_used_kib, mem_cached_kib, swap_total_kib, swap_used_kib) =
            read_meminfo();
        let mem_pct = if mem_total_kib > 0 {
            (mem_used_kib as f32 / mem_total_kib as f32) * 100.0
        } else {
            0.0
        };

        if self.cpu_history.len() >= HISTORY_LEN {
            self.cpu_history.pop_front();
        }
        self.cpu_history.push_back(cpu_total_pct);

        if self.mem_history.len() >= HISTORY_LEN {
            self.mem_history.pop_front();
        }
        self.mem_history.push_back(mem_pct);

        let mut new_proc_ticks = HashMap::with_capacity(self.prev_proc_ticks.len().max(128));
        let mut all_procs = Vec::with_capacity(256);
        let mut total_threads: u32 = 0;
        let mut vexel_pss_kib: u64 = 0;
        let mut vexel_core_pss_kib: u64 = 0;

        // `scan_procs == false` (e.g. Services tab): only the system totals are refreshed; the
        // per-process fields stay empty and the caller keeps its previous list.
        let entries = if scan_procs {
            fs::read_dir("/proc").ok()
        } else {
            None
        };
        if let Some(entries) = entries {
            for entry in entries.flatten() {
                let fname = entry.file_name();
                let Some(s) = fname.to_str() else {
                    continue;
                };
                let Ok(pid) = s.parse::<i32>() else {
                    continue;
                };
                if let Some((mut proc_entry, ticks, starttime)) =
                    read_proc_entry(pid, self.page_size_kib, &mut self.identities)
                {
                    total_threads = total_threads.saturating_add(proc_entry.threads);
                    // Only against the same process: a pid reused since the last scan would
                    // otherwise be charged the difference to its predecessor's ticks.
                    if let Some(&(_, prev_t)) = self
                        .prev_proc_ticks
                        .get(&pid)
                        .filter(|(prev_start, _)| *prev_start == starttime)
                    {
                        if total_delta > 0 {
                            let dp = ticks.saturating_sub(prev_t);
                            proc_entry.cpu_pct =
                                ((dp as f32 / total_delta as f32) * 100.0 * self.num_cpus)
                                    .clamp(0.0, 100.0 * self.num_cpus);
                        }
                    }
                    if proc_entry.is_vexel() {
                        let sample_no = self.sample_count;
                        let cached = self.pss_cache.get(&pid).filter(|c| {
                            c.starttime == starttime
                                && sample_no.saturating_sub(c.sampled_at) < PSS_EVERY_N_SAMPLES
                        });
                        let pss = match cached {
                            Some(c) => c.pss_kib,
                            None => {
                                let pss = read_proc_pss_kib(pid);
                                self.pss_cache.insert(
                                    pid,
                                    PssCacheEntry {
                                        starttime,
                                        pss_kib: pss,
                                        sampled_at: sample_no,
                                    },
                                );
                                pss
                            }
                        };
                        proc_entry.pss_kib = pss;
                        let mem = pss.unwrap_or(proc_entry.rss_kib);
                        vexel_pss_kib += mem;
                        if proc_entry.is_vexel_core() {
                            vexel_core_pss_kib += mem;
                        }
                    }
                    new_proc_ticks.insert(pid, (starttime, ticks));
                    all_procs.push(proc_entry);
                }
            }
        }
        if scan_procs {
            // Forget exited processes (a reused pid gets a new starttime anyway).
            self.identities
                .retain(|pid, _| new_proc_ticks.contains_key(pid));
            self.pss_cache
                .retain(|pid, _| new_proc_ticks.contains_key(pid));
            self.prev_proc_ticks = new_proc_ticks;
            self.proc_scan_total = cur_total_ticks;
            self.sample_count = self.sample_count.wrapping_add(1);
        }
        let total_procs = all_procs.len();

        sort_processes(&mut all_procs, sort_col, sort_asc);

        SystemSnapshot {
            cpu_total_pct,
            per_core_pct,
            mem_total_kib,
            mem_used_kib,
            mem_cached_kib,
            swap_total_kib,
            swap_used_kib,
            load_avg: read_loadavg(),
            uptime_str: read_uptime_str(),
            kernel_str: self.kernel_str.clone(),
            total_procs,
            total_threads,
            vexel_pss_kib,
            vexel_core_pss_kib,
            processes: all_procs,
            cpu_history: self.cpu_history.clone(),
            mem_history: self.mem_history.clone(),
        }
    }
}

/// ASCII case-insensitive name order without allocating lowercase copies per comparison.
fn cmp_name_ci(a: &str, b: &str) -> std::cmp::Ordering {
    a.bytes()
        .map(|c| c.to_ascii_lowercase())
        .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
}

pub fn sort_processes(list: &mut [ProcEntry], col: ProcSortCol, asc: bool) {
    list.sort_by(|a, b| {
        let ord = match col {
            ProcSortCol::Name => cmp_name_ci(&a.name, &b.name),
            ProcSortCol::Pid => a.pid.cmp(&b.pid),
            ProcSortCol::Cpu => a
                .cpu_pct
                .partial_cmp(&b.cpu_pct)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.display_mem_kib().cmp(&b.display_mem_kib())),
            ProcSortCol::Mem => a
                .display_mem_kib()
                .cmp(&b.display_mem_kib())
                .then_with(|| cmp_name_ci(&a.name, &b.name)),
            ProcSortCol::State => a.state.cmp(&b.state),
        };
        if asc {
            ord
        } else {
            ord.reverse()
        }
    });
}

/// Sends `sig` to the process that had `pid` *and* `starttime` when it was listed.
///
/// The list is up to a second old (much older while refresh is paused or a confirmation
/// is open), and a pid is handed out again after its process exits. The process is
/// therefore pinned with a pidfd first; if it then still has the listed start time, the
/// signal goes through the pidfd and cannot reach any other process.
pub fn send_signal(pid: i32, starttime: u64, sig: i32) -> Result<(), String> {
    if pid <= 1 || pid == std::process::id() as i32 {
        return Err(vexel_i18n::t("taskmgr.protected_proc"));
    }
    let fail =
        |err: std::io::Error| vexel_i18n::tf("taskmgr.err_signal", &[("error", &err.to_string())]);
    let gone = || fail(std::io::Error::from_raw_os_error(libc::ESRCH));

    let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if raw < 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::ENOSYS) {
            return Err(fail(err));
        }
        // Kernel without pidfds (< 5.3): check as late as possible, then signal by pid.
        if read_proc_starttime(pid) != Some(starttime) {
            return Err(gone());
        }
        return if unsafe { libc::kill(pid, sig) } == 0 {
            Ok(())
        } else {
            Err(fail(std::io::Error::last_os_error()))
        };
    }
    let pidfd = unsafe { OwnedFd::from_raw_fd(raw as RawFd) };
    if read_proc_starttime(pid) != Some(starttime) {
        return Err(gone());
    }
    let ret = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            sig,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    };
    if ret == 0 {
        Ok(())
    } else {
        Err(fail(std::io::Error::last_os_error()))
    }
}

pub fn format_kib(kib: u64) -> String {
    if kib >= 1024 * 1024 {
        format!("{} GiB", format_decimal(kib as f64 / (1024.0 * 1024.0), 2))
    } else if kib >= 1024 {
        format!("{} MiB", format_decimal(kib as f64 / 1024.0, 1))
    } else {
        format!("{kib} KiB")
    }
}

fn calc_cpu_pct(prev: &CpuTicks, cur: &CpuTicks) -> f32 {
    let dt = cur.total.saturating_sub(prev.total);
    let di = cur.idle.saturating_sub(prev.idle);
    if dt == 0 {
        return 0.0;
    }
    (((dt.saturating_sub(di)) as f32 / dt as f32) * 100.0).clamp(0.0, 100.0)
}

fn parse_cpu_line(line: &str) -> Option<CpuTicks> {
    let mut nums = line
        .split_whitespace()
        .skip(1)
        .filter_map(|t| t.parse::<u64>().ok());
    let user = nums.next()?;
    let nice = nums.next()?;
    let system = nums.next()?;
    let idle = nums.next()?;
    let iowait = nums.next().unwrap_or(0);
    let irq = nums.next().unwrap_or(0);
    let softirq = nums.next().unwrap_or(0);
    let steal = nums.next().unwrap_or(0);
    let total = user + nice + system + idle + iowait + irq + softirq + steal;
    Some(CpuTicks {
        total,
        idle: idle + iowait,
    })
}

fn read_cpu_ticks() -> (CpuTicks, Vec<CpuTicks>) {
    let Ok(raw) = fs::read_to_string("/proc/stat") else {
        return (CpuTicks::default(), Vec::new());
    };
    let mut total = CpuTicks::default();
    let mut cores = Vec::new();
    for line in raw.lines() {
        if line.starts_with("cpu ") {
            if let Some(t) = parse_cpu_line(line) {
                total = t;
            }
        } else if line.starts_with("cpu") {
            if let Some(t) = parse_cpu_line(line) {
                cores.push(t);
            }
        } else {
            break;
        }
    }
    (total, cores)
}

fn read_meminfo() -> (u64, u64, u64, u64, u64) {
    let Ok(raw) = fs::read_to_string("/proc/meminfo") else {
        return (0, 0, 0, 0, 0);
    };
    let mut total = 0u64;
    let mut avail = 0u64;
    let mut buffers = 0u64;
    let mut cached = 0u64;
    let mut swap_total = 0u64;
    let mut swap_free = 0u64;

    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let key = parts.next().unwrap_or("");
        let val = parts
            .next()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        match key {
            "MemTotal:" => total = val,
            "MemAvailable:" => avail = val,
            "Buffers:" => buffers = val,
            "Cached:" => cached = val,
            "SwapTotal:" => swap_total = val,
            "SwapFree:" => swap_free = val,
            _ => {}
        }
    }
    let used = total.saturating_sub(avail);
    let swap_used = swap_total.saturating_sub(swap_free);
    (total, used, buffers + cached, swap_total, swap_used)
}

/// Processes whose death ends the desktop session (compositor, shell, Xwayland, init).
pub fn is_session_critical(pid: i32, name: &str) -> bool {
    const SESSION: [&str; 5] = [
        "vexel-wm",
        "vexel-shell",
        "Xwayland",
        "xwayland-satellite",
        "systemd",
    ];
    pid <= 1 || SESSION.contains(&name)
}

/// Process name for display and matching. Nix `makeWrapper` binaries run as
/// `.vexel-wm-wrapped` (kernel comm truncated to `.vexel-wm-wrapp`) but keep the
/// real name in argv[0]: prefer that basename when the comm is its hidden wrapper.
fn display_name(comm: &str, cmdline: Option<&str>) -> String {
    if let Some(hidden) = comm.strip_prefix('.') {
        let argv0 = cmdline
            .and_then(|c| c.split(' ').next())
            .unwrap_or_default();
        let base = argv0.rsplit('/').next().unwrap_or_default();
        if !base.is_empty() && hidden.starts_with(base) {
            return base.to_string();
        }
    }
    comm.to_string()
}

/// Splits `/proc/<pid>/stat` into the comm (which may itself contain spaces and
/// parentheses) and the fields after it, starting with the state.
fn split_proc_stat(stat: &str) -> Option<(&str, Vec<&str>)> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    if close <= open {
        return None;
    }
    let comm = &stat[open + 1..close];
    let rest = stat.get(close + 2..)?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    if fields.len() < 22 {
        return None;
    }
    Some((comm, fields))
}

/// Start time (clock ticks since boot) of the process that has `pid` right now.
fn read_proc_starttime(pid: i32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, fields) = split_proc_stat(&stat)?;
    fields[19].parse().ok()
}

fn read_proc_entry(
    pid: i32,
    page_size_kib: u64,
    identities: &mut HashMap<i32, ProcIdentity>,
) -> Option<(ProcEntry, u64, u64)> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (comm, fields) = split_proc_stat(&stat)?;
    let state = fields[0].chars().next().unwrap_or('?');
    let utime: u64 = fields[11].parse().unwrap_or(0);
    let stime: u64 = fields[12].parse().unwrap_or(0);
    let threads: u32 = fields[17].parse().unwrap_or(1);
    let starttime: u64 = fields[19].parse().unwrap_or(0);
    let rss_pages: u64 = fields[21].parse().unwrap_or(0);
    let rss_kib = rss_pages.saturating_mul(page_size_kib);

    let fresh = identities
        .get(&pid)
        .is_some_and(|id| id.starttime == starttime && id.comm == comm);
    if !fresh {
        let cmdline = fs::read(format!("/proc/{pid}/cmdline"))
            .ok()
            .map(|bytes| {
                bytes
                    .split(|&b| b == 0)
                    .filter(|s| !s.is_empty())
                    .map(|s| String::from_utf8_lossy(s).into_owned())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .filter(|s| !s.is_empty());
        let name = display_name(comm, cmdline.as_deref());
        let cmdline = cmdline.unwrap_or_else(|| format!("[{name}]"));
        identities.insert(
            pid,
            ProcIdentity {
                starttime,
                comm: comm.to_string(),
                name,
                cmdline,
            },
        );
    }
    let ident = identities.get(&pid)?;

    Some((
        ProcEntry {
            pid,
            starttime,
            name: ident.name.clone(),
            cmdline: ident.cmdline.clone(),
            state,
            cpu_pct: 0.0,
            rss_kib,
            pss_kib: None,
            threads,
        },
        utime.saturating_add(stime),
        starttime,
    ))
}

fn read_proc_pss_kib(pid: i32) -> Option<u64> {
    let content = fs::read_to_string(format!("/proc/{pid}/smaps_rollup")).ok()?;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("Pss:") {
            if let Some(val) = rest.split_whitespace().next() {
                if let Ok(kib) = val.parse::<u64>() {
                    return Some(kib);
                }
            }
        }
    }
    None
}

fn read_loadavg() -> String {
    fs::read_to_string("/proc/loadavg")
        .ok()
        .map(|s| s.split_whitespace().take(3).collect::<Vec<_>>().join("  "))
        .unwrap_or_else(|| "—".into())
}

fn read_uptime_str() -> String {
    let secs = fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or(0.0) as u64;
    let days = secs / 86400;
    let hours = (secs % 86400) / 3600;
    let mins = (secs % 3600) / 60;
    if days > 0 {
        format!("{days}d {hours:02}h {mins:02}m")
    } else {
        format!("{hours:02}h {mins:02}m")
    }
}

fn read_kernel_release() -> String {
    fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| format!("Linux {}", s.trim()))
        .unwrap_or_else(|_| "Linux".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_sizes_follow_the_language() {
        vexel_i18n::set_locale("de");
        assert_eq!(format_kib(512), "512 KiB");
        assert_eq!(format_kib(1536), "1,5 MiB");
        assert_eq!(format_kib(3 << 20), "3,00 GiB");
        vexel_i18n::set_locale("en");
        assert_eq!(format_kib(1536), "1.5 MiB");
    }

    #[test]
    fn session_critical_processes() {
        assert!(is_session_critical(1, "systemd"));
        assert!(is_session_critical(1706, "vexel-wm"));
        assert!(is_session_critical(2549, "vexel-shell"));
        assert!(!is_session_critical(7441, "vexel-taskmgr"));
        assert!(!is_session_critical(4242, "firefox"));
    }

    #[test]
    fn stat_comm_may_contain_spaces_and_parentheses() {
        let stat =
            "4242 (tmux: server (1) x) S 1 4242 4242 0 -1 4194560 100 0 0 0 7 3 0 0 20 0 1 0 \
                    987654 1000000 250 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0";
        let (comm, fields) = split_proc_stat(stat).unwrap();
        assert_eq!(comm, "tmux: server (1) x");
        assert_eq!(fields[0], "S");
        assert_eq!(fields[11], "7"); // utime
        assert_eq!(fields[19], "987654"); // starttime
        assert_eq!(fields[21], "250"); // rss pages
        assert!(split_proc_stat("4242 (truncated) S 1 2").is_none());
    }

    #[test]
    fn signal_only_reaches_the_listed_process() {
        let mut child = Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let pid = child.id() as i32;
        let start = read_proc_starttime(pid).expect("child is running");

        // Same pid, other start time: what the list showed is gone, the pid was reused.
        assert!(send_signal(pid, start + 1, libc::SIGTERM).is_err());
        assert!(child.try_wait().unwrap().is_none(), "wrong process hit");

        send_signal(pid, start, libc::SIGTERM).expect("signal the listed process");
        let status = child.wait().unwrap();
        assert!(!status.success());

        // Reaped: the pid no longer exists at all.
        assert!(send_signal(pid, start, libc::SIGTERM).is_err());
        assert!(send_signal(1, 0, libc::SIGTERM).is_err());
    }

    #[test]
    fn display_name_unwraps_nix_wrappers() {
        let wm = "/run/current-system/sw/bin/vexel-wm --scale 1.75";
        assert_eq!(display_name(".vexel-wm-wrapp", Some(wm)), "vexel-wm");
        let tm = "/nix/store/x-vexel-de/bin/vexel-taskmgr";
        assert_eq!(display_name(".vexel-taskmgr-", Some(tm)), "vexel-taskmgr");
        // argv[0] of an interpreter does not match the hidden comm: keep it
        let py = "/nix/store/y-python3/bin/python3.12 /nix/store/z/udiskie";
        assert_eq!(display_name(".udiskie-wrappe", Some(py)), ".udiskie-wrappe");
        assert_eq!(display_name("kworker/3:2", None), "kworker/3:2");
        assert_eq!(
            display_name("vexel-shell", Some("vexel-shell")),
            "vexel-shell"
        );
    }

    #[test]
    fn parses_cpu_ticks_and_samples_system() {
        let a = parse_cpu_line("cpu  100 0 50 850 0 0 0 0").unwrap();
        let b = parse_cpu_line("cpu  150 0 75 900 0 0 0 0").unwrap();
        let pct = calc_cpu_pct(&a, &b);
        assert!(pct > 55.0 && pct < 65.0);

        let mut sampler = MetricsSampler::new();
        let snap = sampler.sample(ProcSortCol::Mem, false, true);
        assert!(snap.mem_total_kib > 0);
        assert!(!snap.processes.is_empty());
        assert!(!snap.per_core_pct.is_empty());
    }

    #[test]
    fn a_failed_refresh_is_not_an_empty_service_list() {
        use std::os::unix::process::ExitStatusExt;
        let result = |code, stderr: &str| {
            service_list_result(Some(std::process::Output {
                status: std::process::ExitStatus::from_raw(code << 8),
                stdout: Vec::new(),
                stderr: stderr.as_bytes().to_vec(),
            }))
        };
        assert!(service_list_result(None).is_err());
        assert!(result(1, "").is_err());
        assert_eq!(result(1, "Unavailable\n").unwrap_err(), "Unavailable");
        assert!(result(0, "").unwrap().is_empty());
    }

    #[test]
    fn process_filter_matches_umlauts_and_partial_pids() {
        let process = ProcEntry {
            pid: 12345,
            starttime: 1,
            name: "Übung".into(),
            cmdline: "test Äpfel".into(),
            state: 'R',
            cpu_pct: 0.0,
            rss_kib: 0,
            pss_kib: None,
            threads: 1,
        };
        assert!(process.matches_filter("übung"));
        assert!(process.matches_filter("äpf"));
        assert!(process.matches_filter("234"));
        assert!(!process.matches_filter("23x"));
    }

    #[test]
    fn parses_systemctl_user_service_units() {
        let sample = "\
  pipewire.service          loaded active running PipeWire Multimedia Service
● broken.service            loaded failed failed  Broken Example Daemon
  xdg-desktop-portal.service loaded inactive dead  Portal Service
";
        let svcs = parse_systemctl_units(sample);
        assert_eq!(svcs.len(), 3);
        // Sorted failed -> active -> inactive
        assert_eq!(svcs[0].unit, "broken.service");
        assert_eq!(svcs[0].active, "failed");
        assert_eq!(svcs[1].unit, "pipewire.service");
        assert_eq!(svcs[1].sub, "running");
        assert_eq!(svcs[1].description, "PipeWire Multimedia Service");
        assert_eq!(svcs[2].unit, "xdg-desktop-portal.service");
    }
}
