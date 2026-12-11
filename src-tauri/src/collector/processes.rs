use crate::models::ProcessInfo;
use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System, UpdateKind};

const PROCESS_REFRESH_INTERVAL: Duration = Duration::from_secs(2);

#[inline]
pub(crate) fn proc_refresh_kind() -> ProcessRefreshKind {
    // Only refresh CPU, memory, and user (cached once per PID) — skips expensive
    // cmd/exe/cwd/environ/disk_usage kernel reads for every process.
    ProcessRefreshKind::nothing()
        .with_cpu()
        .with_memory()
        .with_user(UpdateKind::OnlyIfNotSet)
}

#[inline]
fn cmp_proc_desc(a_cpu: f32, a_mem: u64, b_cpu: f32, b_mem: u64) -> Ordering {
    b_cpu
        .total_cmp(&a_cpu)
        .then_with(|| b_mem.cmp(&a_mem))
}

/// Selects the top `limit` processes by CPU usage (descending), tie-breaking by memory.
/// Uses O(N + K log K) partial selection with zero String allocations for non-top processes.
pub fn collect_top_processes(sys: &System, limit: usize) -> Vec<ProcessInfo> {
    if limit == 0 {
        return Vec::new();
    }

    let procs_map = sys.processes();
    let mut entries: Vec<(u32, f32, u64, &sysinfo::Process)> =
        Vec::with_capacity(procs_map.len());

    for (pid, proc_info) in procs_map {
        let cpu = proc_info.cpu_usage();
        let cpu_clean = if cpu.is_finite() { cpu } else { 0.0 };
        entries.push((pid.as_u32(), cpu_clean, proc_info.memory(), proc_info));
    }

    if entries.len() > limit {
        entries.select_nth_unstable_by(limit, |a, b| cmp_proc_desc(a.1, a.2, b.1, b.2));
        entries.truncate(limit);
    }

    entries.sort_unstable_by(|a, b| cmp_proc_desc(a.1, a.2, b.1, b.2));

    entries
        .into_iter()
        .map(|(pid, cpu_usage, memory_bytes, proc_info)| ProcessInfo {
            pid,
            name: proc_info.name().to_string_lossy().into_owned(),
            cpu_usage,
            memory_bytes,
            user: proc_info.user_id().map(|u| u.to_string()),
        })
        .collect()
}

/// Lazy, non-blocking on-demand process collector.
///
/// Spawns zero threads and allocates zero process tables while the app sits idle
/// in the menubar. Once `collect()` is called (when a window is visible), refreshes
/// OS process tables asynchronously on a worker thread at most once every 2 seconds.
pub struct AsyncProcessCollector {
    limit: usize,
    worker_started: bool,
    latest: Arc<Mutex<Vec<ProcessInfo>>>,
    trigger: Arc<(Mutex<bool>, Condvar)>,
    stop: Arc<AtomicBool>,
    last_trigger: Option<Instant>,
}

impl Drop for AsyncProcessCollector {
    fn drop(&mut self) {
        if self.worker_started {
            self.stop.store(true, AtomicOrdering::Relaxed);
            let (lock, cv) = &*self.trigger;
            if let Ok(mut pending) = lock.lock() {
                *pending = true;
                cv.notify_one();
            }
        }
    }
}

impl AsyncProcessCollector {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            worker_started: false,
            latest: Arc::new(Mutex::new(Vec::new())),
            trigger: Arc::new((Mutex::new(false), Condvar::new())),
            stop: Arc::new(AtomicBool::new(false)),
            last_trigger: None,
        }
    }

    fn ensure_started(&mut self) {
        if self.worker_started {
            return;
        }
        self.worker_started = true;

        let limit = self.limit;
        let latest_bg = Arc::clone(&self.latest);
        let trigger_bg = Arc::clone(&self.trigger);
        let stop_bg = Arc::clone(&self.stop);

        let _ = std::thread::Builder::new()
            .name("moniqa-procs".to_string())
            .spawn(move || {
                let refresh = RefreshKind::nothing().with_processes(proc_refresh_kind());
                let mut sys = System::new_with_specifics(refresh)
                    .or_else(|_| System::new())
                    .unwrap();

                loop {
                    {
                        let (lock, cv) = &*trigger_bg;
                        let Ok(mut pending) = lock.lock() else {
                            break;
                        };
                        while !*pending && !stop_bg.load(AtomicOrdering::Relaxed) {
                            pending = match cv.wait(pending) {
                                Ok(g) => g,
                                Err(_) => return,
                            };
                        }
                        if stop_bg.load(AtomicOrdering::Relaxed) {
                            break;
                        }
                        *pending = false;
                    }

                    sys.refresh_processes_specifics(
                        ProcessesToUpdate::All,
                        true,
                        proc_refresh_kind(),
                    );
                    let top = collect_top_processes(&sys, limit);
                    if let Ok(mut guard) = latest_bg.lock() {
                        *guard = top;
                    }
                }
            });
    }

    pub fn collect(&mut self) -> Vec<ProcessInfo> {
        self.ensure_started();

        let stale = self
            .last_trigger
            .map_or(true, |t| t.elapsed() >= PROCESS_REFRESH_INTERVAL);

        if stale {
            let (lock, cv) = &*self.trigger;
            if let Ok(mut pending) = lock.lock() {
                if !*pending {
                    *pending = true;
                    cv.notify_one();
                }
            }
            self.last_trigger = Some(Instant::now());
        }

        self.latest
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn select_top_k_reference(mut items: Vec<(u32, f32, u64)>, limit: usize) -> Vec<(u32, f32, u64)> {
        items.sort_by(|a, b| cmp_proc_desc(a.1, a.2, b.1, b.2).then_with(|| a.0.cmp(&b.0)));
        items.truncate(limit);
        items
    }

    fn select_top_k_fast(mut items: Vec<(u32, f32, u64)>, limit: usize) -> Vec<(u32, f32, u64)> {
        if limit == 0 {
            return Vec::new();
        }
        if items.len() > limit {
            items.select_nth_unstable_by(limit, |a, b| {
                cmp_proc_desc(a.1, a.2, b.1, b.2).then_with(|| a.0.cmp(&b.0))
            });
            items.truncate(limit);
        }
        items.sort_unstable_by(|a, b| {
            cmp_proc_desc(a.1, a.2, b.1, b.2).then_with(|| a.0.cmp(&b.0))
        });
        items
    }

    #[test]
    fn prop_top_k_matches_full_sort() {
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next_u64 = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            seed
        };

        for &n in &[0usize, 1, 5, 15, 16, 100, 600] {
            for &limit in &[0usize, 1, 5, 15, 50] {
                let items: Vec<(u32, f32, u64)> = (0..n)
                    .map(|i| {
                        let cpu = ((next_u64() % 200) as f32) * 0.5;
                        let mem = (next_u64() % 1000) * 4096;
                        (i as u32, cpu, mem)
                    })
                    .collect();

                let expected = select_top_k_reference(items.clone(), limit);
                let actual = select_top_k_fast(items, limit);
                assert_eq!(actual, expected, "mismatch for n={n}, limit={limit}");
            }
        }
    }
}
