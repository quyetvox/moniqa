#[cfg(target_os = "macos")]
use crate::collector::iokit::DiskIoReader;
#[cfg(target_os = "linux")]
use crate::collector::linux;
#[cfg(target_os = "windows")]
use crate::collector::windows::WindowsPdhDisk;
use crate::models::{DiskPartitionInfo, DiskStats, NetworkInterfaceInfo, NetworkStats};
use std::time::{Duration, Instant};
use sysinfo::{Disks, Networks};

const DISK_SPACE_REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const DISK_LIST_REFRESH_INTERVAL: Duration = Duration::from_secs(15);
const NET_LIST_REFRESH_INTERVAL: Duration = Duration::from_secs(10);

pub struct DiskNetCollector {
    networks: Networks,
    disks: Disks,
    cached_disks: Vec<DiskPartitionInfo>,
    last_disk_space_refresh: Option<Instant>,
    last_disk_list_refresh: Option<Instant>,
    last_net_list_refresh: Instant,
    last_net_sample: Instant,
    #[cfg(target_os = "macos")]
    disk_io_reader: DiskIoReader,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    prev_disk_read: u64,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    prev_disk_write: u64,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    prev_disk_time: Option<Instant>,
    #[cfg(target_os = "windows")]
    pdh_disk: Option<WindowsPdhDisk>,
}

impl DiskNetCollector {
    pub fn new() -> Self {
        let now = Instant::now();
        #[cfg(target_os = "macos")]
        let (disk_io_reader, read_bytes, write_bytes) = {
            let mut reader = DiskIoReader::new();
            let (r, w) = reader.read_total_bytes();
            (reader, r, w)
        };
        #[cfg(target_os = "linux")]
        let (read_bytes, write_bytes) = linux::read_total_disk_io_bytes();

        let disks = Disks::new_with_refreshed_list()
            .or_else(|_| Disks::new())
            .unwrap();
        let cached_disks = Self::snapshot_disks(&disks);

        Self {
            networks: Networks::new_with_refreshed_list()
                .or_else(|_| Networks::new())
                .unwrap(),
            disks,
            cached_disks,
            last_disk_space_refresh: Some(now),
            last_disk_list_refresh: Some(now),
            last_net_list_refresh: now,
            last_net_sample: now,
            #[cfg(target_os = "macos")]
            disk_io_reader,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            prev_disk_read: read_bytes,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            prev_disk_write: write_bytes,
            #[cfg(any(target_os = "macos", target_os = "linux"))]
            prev_disk_time: Some(now),
            #[cfg(target_os = "windows")]
            pdh_disk: WindowsPdhDisk::new(),
        }
    }

    fn snapshot_disks(disks: &Disks) -> Vec<DiskPartitionInfo> {
        let mut disk_list = Vec::with_capacity(disks.len());
        for disk in disks {
            let total = disk.total_space();
            let available = disk.available_space();
            disk_list.push(DiskPartitionInfo {
                name: disk.name().to_string_lossy().into_owned(),
                mount_point: disk.mount_point().to_string_lossy().into_owned(),
                total_bytes: total,
                available_bytes: available,
                used_bytes: total.saturating_sub(available),
            });
        }
        disk_list
    }

    pub fn collect(&mut self) -> (DiskStats, NetworkStats) {
        let now = Instant::now();

        // Refresh networks: fast counter-only refresh on most ticks, full interface rescan periodically.
        let rescan_net = now.duration_since(self.last_net_list_refresh) >= NET_LIST_REFRESH_INTERVAL;
        self.networks.refresh(rescan_net);
        if rescan_net {
            self.last_net_list_refresh = now;
        }

        let net_elapsed = now.duration_since(self.last_net_sample).as_secs_f64();
        self.last_net_sample = now;
        let inv_elapsed = if net_elapsed > 0.05 {
            1.0 / net_elapsed
        } else {
            1.0
        };

        let mut total_rx = 0u64;
        let mut total_tx = 0u64;
        let mut iface_list = Vec::with_capacity(8);

        for (name, data) in &self.networks {
            let rx = (data.received() as f64 * inv_elapsed) as u64;
            let tx = (data.transmitted() as f64 * inv_elapsed) as u64;
            total_rx = total_rx.saturating_add(rx);
            total_tx = total_tx.saturating_add(tx);

            let name_cow = name.to_string_lossy();
            if rx > 0 || tx > 0 || name_cow.starts_with("en") || name_cow.starts_with("eth") {
                iface_list.push(NetworkInterfaceInfo {
                    name: name_cow.into_owned(),
                    rx_bytes_per_sec: rx,
                    tx_bytes_per_sec: tx,
                });
            }
        }

        // Refresh disk partitions periodically (partition capacities don't need 1Hz statfs/DADisk).
        let need_list = self
            .last_disk_list_refresh
            .map_or(true, |t| now.duration_since(t) >= DISK_LIST_REFRESH_INTERVAL);
        let need_space = need_list
            || self
                .last_disk_space_refresh
                .map_or(true, |t| now.duration_since(t) >= DISK_SPACE_REFRESH_INTERVAL);

        if need_space {
            self.disks.refresh(need_list);
            self.cached_disks = Self::snapshot_disks(&self.disks);
            self.last_disk_space_refresh = Some(now);
            if need_list {
                self.last_disk_list_refresh = Some(now);
            }
        }

        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let (read_bytes_per_sec, write_bytes_per_sec) = {
            #[cfg(target_os = "macos")]
            let (curr_read, curr_write) = self.disk_io_reader.read_total_bytes();
            #[cfg(target_os = "linux")]
            let (curr_read, curr_write) = linux::read_total_disk_io_bytes();
            let rates = if let Some(prev_t) = self.prev_disk_time {
                let elapsed = now.duration_since(prev_t).as_secs_f64();
                if elapsed > 0.05 {
                    let r_rate =
                        (curr_read.saturating_sub(self.prev_disk_read) as f64 / elapsed) as u64;
                    let w_rate =
                        (curr_write.saturating_sub(self.prev_disk_write) as f64 / elapsed) as u64;
                    (r_rate, w_rate)
                } else {
                    (0, 0)
                }
            } else {
                (0, 0)
            };
            self.prev_disk_read = curr_read;
            self.prev_disk_write = curr_write;
            self.prev_disk_time = Some(now);
            rates
        };

        #[cfg(target_os = "windows")]
        let (read_bytes_per_sec, write_bytes_per_sec) = self
            .pdh_disk
            .as_ref()
            .map(|p| p.collect())
            .unwrap_or((0, 0));

        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        let (read_bytes_per_sec, write_bytes_per_sec) = (0, 0);

        let disk_stats = DiskStats {
            read_bytes_per_sec,
            write_bytes_per_sec,
            disks: self.cached_disks.clone(),
        };

        let net_stats = NetworkStats {
            total_received_bytes_per_sec: total_rx,
            total_transmitted_bytes_per_sec: total_tx,
            interfaces: iface_list,
        };

        (disk_stats, net_stats)
    }
}
