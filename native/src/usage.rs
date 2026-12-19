//! What the app uses: CPU as a share of the whole processor (like Task Manager) and private
//! memory, as the Chromium version's menu shows them.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

/// Readings are at least this far apart: CPU use over less than that jumps around.
pub const EVERY: Duration = Duration::from_secs(1);
/// Readings kept for the graphs.
pub const KEPT: usize = 60;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Usage {
    /// Percent of the whole processor.
    pub cpu: f32,
    pub memory_mb: f32,
}

impl Usage {
    pub fn cpu_text(self) -> String {
        if self.cpu < 0.05 { "0%".into() } else { format!("{:.1}%", self.cpu) }
    }

    pub fn memory_text(self) -> String {
        format!("{:.0} MB", self.memory_mb)
    }

    /// One line, as the tray menu shows it.
    pub fn line(self) -> String {
        format!("Using {} CPU and {} of memory", self.cpu_text(), self.memory_text())
    }
}

/// Reads the usage since the last reading.
pub struct Meter {
    at: Instant,
    cpu_time: Duration,
    cores: f32,
    pub history: VecDeque<Usage>,
}

impl Default for Meter {
    fn default() -> Meter {
        let cores = std::thread::available_parallelism().map_or(1.0, |n| n.get() as f32);
        Meter { at: Instant::now(), cpu_time: cpu_time(), cores, history: VecDeque::new() }
    }
}

impl Meter {
    /// Takes a reading if the last one is old enough.
    pub fn tick(&mut self) {
        let passed = self.at.elapsed();
        if passed < EVERY {
            return;
        }
        let cpu_time = cpu_time();
        let busy = cpu_time.saturating_sub(self.cpu_time);
        self.at = Instant::now();
        self.cpu_time = cpu_time;
        if self.history.len() == KEPT {
            self.history.pop_front();
        }
        self.history.push_back(Usage { cpu: percent(busy, passed, self.cores), memory_mb: private_mb() });
    }

    pub fn latest(&self) -> Option<Usage> {
        self.history.back().copied()
    }
}

fn percent(busy: Duration, passed: Duration, cores: f32) -> f32 {
    (busy.as_secs_f32() / passed.as_secs_f32().max(1e-3) / cores * 100.0).clamp(0.0, 100.0)
}

/// CPU time this process has used so far, in all its threads.
fn cpu_time() -> Duration {
    let (mut created, mut exited, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: the current process's pseudo handle, and four structs to fill.
    if unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) }.is_err() {
        return Duration::ZERO;
    }
    let ticks = |t: FILETIME| (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64;
    // 100 ns each.
    Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
}

fn private_mb() -> f32 {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: the extended struct starts with the plain one, and its real size is passed.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters as *mut _ as *mut PROCESS_MEMORY_COUNTERS, size) };
    if ok.as_bool() { counters.PrivateUsage as f32 / (1024.0 * 1024.0) } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_is_a_share_of_the_whole_processor() {
        let second = Duration::from_secs(1);
        assert_eq!(percent(second, second, 8.0), 12.5);
        assert_eq!(percent(Duration::ZERO, second, 8.0), 0.0);
        assert_eq!(percent(second * 9, second, 8.0), 100.0);
    }

    #[test]
    fn reads_as_in_the_chromium_version() {
        assert_eq!(Usage { cpu: 1.234, memory_mb: 99.6 }.line(), "Using 1.2% CPU and 100 MB of memory");
        assert_eq!(Usage { cpu: 0.04, memory_mb: 80.0 }.line(), "Using 0% CPU and 80 MB of memory");
    }

    #[test]
    fn sees_this_process_work() {
        let mut meter = Meter::default();
        meter.tick();
        assert!(meter.latest().is_none(), "too soon for a reading");
        let start = Instant::now();
        let mut x = 1u64;
        while start.elapsed() < EVERY + Duration::from_millis(20) {
            x = std::hint::black_box(x.wrapping_mul(31) + 1);
        }
        meter.tick();
        let usage = meter.latest().unwrap();
        assert!(usage.cpu > 0.5 && usage.memory_mb > 0.5, "{usage:?}");
    }
}
