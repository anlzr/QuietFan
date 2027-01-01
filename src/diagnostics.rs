//! Read-only, bounded diagnostics. Reuses sensor readings collected by the UI worker.
use std::{
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

const MAX_SAMPLES: usize = 7_200;
const RETENTION: Duration = Duration::from_secs(3_600);
// Sensor polling in the tray is throttled. Do not mark its normal 15s cadence stale.
const STALE: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, Debug)]
pub enum Metric {
    Temperature,
    Rpm,
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    at: Instant,
    rpm: i32,
    temp: i32,
}
impl Sample {
    fn value(self, kind: Metric) -> Option<i32> {
        let v = match kind {
            Metric::Temperature => self.temp,
            Metric::Rpm => self.rpm,
        };
        let valid = match kind {
            Metric::Temperature => (1..=115).contains(&v),
            Metric::Rpm => (0..=12_000).contains(&v),
        };
        valid.then_some(v)
    }
}

/// Vertical range of the actual readings in a pixel bucket. `gap` means
/// break the line from the previous bucket (missing/invalid sensor samples).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bucket {
    pub x: usize,
    pub min: i32,
    pub max: i32,
    pub gap: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Summary {
    pub current: Option<i32>,
    pub min: i32,
    pub max: i32,
    pub average: f64,
}

#[derive(Default)]
pub struct History {
    samples: VecDeque<Sample>,
}
impl History {
    pub fn push(&mut self, rpm: i32, temp: i32) {
        self.push_at(Instant::now(), rpm, temp);
    }
    fn push_at(&mut self, at: Instant, rpm: i32, temp: i32) {
        // Defensive handling if the clock/source ever goes backwards.
        if self.samples.back().is_some_and(|s| s.at > at) {
            self.samples.clear();
        }
        while self.samples.front().is_some_and(|s| {
            at.saturating_duration_since(s.at) > RETENTION || self.samples.len() >= MAX_SAMPLES
        }) {
            self.samples.pop_front();
        }
        self.samples.push_back(Sample { at, rpm, temp });
    }
    pub fn series(&self, minutes: u64, width: usize, kind: Metric) -> Vec<Bucket> {
        self.series_at(Instant::now(), minutes, width, kind)
    }
    fn series_at(&self, now: Instant, minutes: u64, width: usize, kind: Metric) -> Vec<Bucket> {
        if width == 0 {
            return Vec::new();
        }
        let window = Duration::from_secs(minutes.clamp(1, 60) * 60);
        let mut out: Vec<Bucket> = Vec::new();
        let mut last_valid: Option<Instant> = None;
        let mut gap = true;
        for &sample in &self.samples {
            let age = now.saturating_duration_since(sample.at);
            if age > window || sample.at > now {
                continue;
            }
            let Some(v) = sample.value(kind) else {
                gap = true;
                continue;
            };
            if let Some(last) = last_valid {
                gap |= sample.at.saturating_duration_since(last) > STALE;
            }
            let x = (((window - age).as_secs_f64() / window.as_secs_f64())
                * width.saturating_sub(1) as f64)
                .round() as usize;
            if let Some(previous) = out.last_mut().filter(|b| b.x == x) {
                previous.min = previous.min.min(v);
                previous.max = previous.max.max(v);
                previous.gap |= gap;
            } else {
                out.push(Bucket {
                    x,
                    min: v,
                    max: v,
                    gap,
                });
            }
            last_valid = Some(sample.at);
            gap = false;
        }
        out
    }
    pub fn summary(&self, minutes: u64, kind: Metric) -> Option<Summary> {
        self.summary_at(Instant::now(), minutes, kind)
    }
    fn summary_at(&self, now: Instant, minutes: u64, kind: Metric) -> Option<Summary> {
        let window = Duration::from_secs(minutes.clamp(1, 60) * 60);
        let current = self.samples.back().and_then(|s| {
            (s.at <= now && now.saturating_duration_since(s.at) <= STALE)
                .then(|| s.value(kind))
                .flatten()
        });
        let mut min = i32::MAX;
        let mut max = i32::MIN;
        let mut sum = 0i64;
        let mut count = 0;
        for val in self.samples.iter().filter_map(|s| {
            (s.at <= now && now.saturating_duration_since(s.at) <= window)
                .then(|| s.value(kind))
                .flatten()
        }) {
            min = min.min(val);
            max = max.max(val);
            sum += i64::from(val);
            count += 1;
        }
        (count > 0).then(|| Summary {
            current,
            min,
            max,
            average: sum as f64 / count as f64,
        })
    }
}

#[derive(Clone, Debug)]
pub struct ProcessLoad {
    pub name: String,
    pub pid: u32,
    /// Total-machine normalized CPU utilization. A proxy for workload,
    /// not actual per-process temperature or power.
    pub cpu_percent: f64,
}

struct ProcessSample {
    name: String,
    pid: u32,
    creation: u64,
    cpu_ticks: u64,
    at: Instant,
}
struct Snapshot {
    processes: HashMap<u32, ProcessSample>,
    logical_cpus: u32,
}

fn compare(before: &Snapshot, after: &Snapshot) -> Vec<ProcessLoad> {
    let mut rows: Vec<ProcessLoad> = after
        .processes
        .values()
        .filter_map(|p| {
            let old = before.processes.get(&p.pid)?;
            if p.creation != old.creation || after.logical_cpus != before.logical_cpus {
                return None;
            }
            let elapsed = p.at.checked_duration_since(old.at)?;
            if elapsed.is_zero() || elapsed > Duration::from_secs(12) {
                return None;
            }
            let ticks = p.cpu_ticks.checked_sub(old.cpu_ticks)?;
            let cpu_percent = (ticks as f64 * 1e-7
                / elapsed.as_secs_f64()
                / f64::from(after.logical_cpus.max(1))
                * 100.0)
                .clamp(0.0, 100.0);
            Some(ProcessLoad {
                name: p.name.clone(),
                pid: p.pid,
                cpu_percent,
            })
        })
        .collect();
    rows.sort_by(|a, b| {
        b.cpu_percent
            .total_cmp(&a.cpu_percent)
            .then(a.pid.cmp(&b.pid))
    });
    rows.truncate(10);
    rows
}

#[cfg(windows)]
fn collect_snapshot() -> Option<Snapshot> {
    use windows_sys::Win32::{
        Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                GetActiveProcessorCount, GetProcessTimes, OpenProcess,
                PROCESS_QUERY_LIMITED_INFORMATION,
            },
        },
    };
    fn ticks(t: FILETIME) -> u64 {
        (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
    }
    let mut processes = HashMap::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut next = Process32FirstW(snap, &mut entry);
        if next == 0 {
            CloseHandle(snap);
            return None;
        }
        while next != 0 {
            let pid = entry.th32ProcessID;
            // PID 0 is Idle, not an actual load contributor.
            if pid != 0 {
                let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if !h.is_null() {
                    let (mut creation, mut exit, mut kernel, mut user) = (
                        std::mem::zeroed(),
                        std::mem::zeroed(),
                        std::mem::zeroed(),
                        std::mem::zeroed(),
                    );
                    if GetProcessTimes(h, &mut creation, &mut exit, &mut kernel, &mut user) != 0 {
                        let end = entry
                            .szExeFile
                            .iter()
                            .position(|&v| v == 0)
                            .unwrap_or(entry.szExeFile.len());
                        processes.insert(
                            pid,
                            ProcessSample {
                                name: String::from_utf16_lossy(&entry.szExeFile[..end]),
                                pid,
                                creation: ticks(creation),
                                cpu_ticks: ticks(kernel).saturating_add(ticks(user)),
                                at: Instant::now(),
                            },
                        );
                    }
                    CloseHandle(h);
                }
            }
            next = Process32NextW(snap, &mut entry);
        }
        CloseHandle(snap);
        // ALL_PROCESSOR_GROUPS is 0xffff; avoid limiting a >64-core host to group 0.
        let logical_cpus = GetActiveProcessorCount(0xffff).max(1);
        Some(Snapshot {
            processes,
            logical_cpus,
        })
    }
}

#[cfg(not(windows))]
fn collect_snapshot() -> Option<Snapshot> {
    None
}

/// Called from the visible diagnostics page. Snapshot collection takes place on
/// a worker; no process enumeration, blocking join, or hardware query on the UI.
#[derive(Default)]
pub struct ProcessMonitor {
    previous: Option<Snapshot>,
    rows: Vec<ProcessLoad>,
    pending: Option<std::thread::JoinHandle<Option<Snapshot>>>,
    ignore_pending: bool,
    last_start: Option<Instant>,
    ready: bool,
}
impl ProcessMonitor {
    pub fn poll(&mut self) {
        if self.pending.as_ref().is_some_and(|h| h.is_finished()) {
            let done = self.pending.take().and_then(|h| h.join().ok()).flatten();
            if !self.ignore_pending {
                if let Some(s) = done {
                    self.ready = self.previous.is_some();
                    self.rows = self
                        .previous
                        .as_ref()
                        .map(|b| compare(b, &s))
                        .unwrap_or_default();
                    self.previous = Some(s);
                } else {
                    self.previous = None;
                    self.rows.clear();
                    self.ready = false;
                }
            }
            self.ignore_pending = false;
        }
        if self.pending.is_some() {
            return;
        }
        let now = Instant::now();
        if self
            .last_start
            .is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(2))
        {
            return;
        }
        self.last_start = Some(now);
        self.pending = std::thread::Builder::new()
            .name("quietfan-process-monitor".into())
            .spawn(collect_snapshot)
            .ok();
        if self.pending.is_none() {
            self.previous = None;
            self.rows.clear();
            self.ready = false;
        }
    }
    pub fn pause(&mut self) {
        self.previous = None;
        self.rows.clear();
        self.ready = false;
        self.last_start = None;
        self.ignore_pending = self.pending.is_some();
    }
    pub fn rows(&self) -> &[ProcessLoad] {
        &self.rows
    }
    pub fn ready(&self) -> bool {
        self.ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_preserves_spike_and_distinguishes_zero_from_unavailable() {
        let now = Instant::now();
        let mut h = History::default();
        let base = now - Duration::from_secs(20);
        h.push_at(base, 0, 48);
        h.push_at(base + Duration::from_secs(1), 4200, 95);
        h.push_at(base + Duration::from_secs(2), -1, -1);
        let buckets = h.series_at(now, 5, 1, Metric::Rpm);
        assert_eq!(
            buckets,
            vec![Bucket {
                x: 0,
                min: 0,
                max: 4200,
                gap: true
            }]
        );
        let summary = h.summary_at(now, 5, Metric::Temperature).unwrap();
        assert_eq!(
            (summary.current, summary.min, summary.max, summary.average),
            (None, 48, 95, 71.5)
        );
    }
    #[test]
    fn gaps_and_expiry() {
        let now = Instant::now();
        let mut h = History::default();
        h.push_at(now - Duration::from_secs(3700), 3000, 60);
        h.push_at(now - Duration::from_secs(50), 3000, 50);
        h.push_at(now - Duration::from_secs(40), -1, -1);
        h.push_at(now - Duration::from_secs(30), 0, 40);
        assert_eq!(h.samples.len(), 3);
        let b = h.series_at(now, 5, 300, Metric::Rpm);
        assert_eq!(b.len(), 2);
        assert!(b[1].gap);
        assert_eq!(h.summary_at(now, 5, Metric::Rpm).unwrap().current, None);
    }
    #[test]
    fn history_capacity_and_clock_reset() {
        let now = Instant::now();
        let mut h = History::default();
        for _ in 0..MAX_SAMPLES + 8 {
            h.push_at(now, 3000, 50);
        }
        assert_eq!(h.samples.len(), MAX_SAMPLES);
        h.push_at(now - Duration::from_secs(1), 0, 30);
        assert_eq!(h.samples.len(), 1);
    }
    fn snapshot(at: Instant, creation: u64, cpu_ticks: u64) -> Snapshot {
        Snapshot {
            logical_cpus: 4,
            processes: HashMap::from([(
                8,
                ProcessSample {
                    name: "exe".into(),
                    pid: 8,
                    creation,
                    cpu_ticks,
                    at,
                },
            )]),
        }
    }
    #[test]
    fn cpu_percent_normalized_and_reused_pid_skipped() {
        let now = Instant::now();
        let a = snapshot(now, 1, 10_000_000);
        let b = snapshot(now + Duration::from_secs(1), 1, 20_000_000);
        assert_eq!(compare(&a, &b)[0].cpu_percent, 25.0);
        let reused = snapshot(now + Duration::from_secs(1), 2, 20_000_000);
        assert!(compare(&a, &reused).is_empty());
        let resume = snapshot(now + Duration::from_secs(20), 1, 20_000_000);
        assert!(compare(&a, &resume).is_empty());
    }
}
