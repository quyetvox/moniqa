#[cfg(target_os = "macos")]
use crate::collector::iokit;
#[cfg(target_os = "windows")]
use crate::collector::windows::WindowsPdhDisk;
use crate::models::{DiskPartitionInfo, DiskStats, NetworkInterfaceInfo, NetworkStats};
use std::time::Instant;
use sysinfo::{Disks, Networks};

pub struct DiskNetCollector {
    networks: Networks,
    disks: Disks,
    #[cfg(target_os = "macos")]
    prev_disk_read: u64,
    #[cfg(target_os = "macos")]
    prev_disk_write: u64,
    #[cfg(target_os = "macos")]
    prev_disk_time: Option<Instant>,
    #[cfg(target_os = "windows")]
    pdh_disk: Option<WindowsPdhDisk>,
}

impl DiskNetCollector {
    pub fn new() -> Self {
        #[cfg(target_os = "macos")]
        let (read_bytes, write_bytes) = iokit::read_total_disk_io_bytes();
        Self {
            networks: Networks::new_with_refreshed_list()
                .or_else(|_| Networks::new())
                .unwrap(),
            disks: Disks::new_with_refreshed_list()
                .or_else(|_| Disks::new())
                .unwrap(),
            #[cfg(target_os = "macos")]
            prev_disk_read: read_bytes,
            #[cfg(target_os = "macos")]
            prev_disk_write: write_bytes,
            #[cfg(target_os = "macos")]
            prev_disk_time: Some(Instant::now()),
            #[cfg(target_os = "windows")]
            pdh_disk: WindowsPdhDisk::new(),
        }
    }

    pub fn collect(&mut self) -> (DiskStats, NetworkStats) {
        // Refresh networks
        self.networks.refresh(true);

        let mut total_rx = 0u64;
        let mut total_tx = 0u64;
        let mut iface_list = Vec::new();

        for (name, data) in &self.networks {
            let name_str = name.to_string_lossy().to_string();
            let rx = data.received();
            let tx = data.transmitted();
            total_rx += rx;
            total_tx += tx;

            if rx > 0 || tx > 0 || name_str.starts_with("en") || name_str.starts_with("eth") {
                iface_list.push(NetworkInterfaceInfo {
                    name: name_str,
                    rx_bytes_per_sec: rx,
                    tx_bytes_per_sec: tx,
                });
            }
        }

        // Refresh disks
        self.disks.refresh(true);
        let mut disk_list = Vec::new();
        for disk in &self.disks {
            let total = disk.total_space();
            let available = disk.available_space();
            disk_list.push(DiskPartitionInfo {
                name: disk.name().to_string_lossy().to_string(),
                mount_point: disk.mount_point().to_string_lossy().to_string(),
                total_bytes: total,
                available_bytes: available,
                used_bytes: total.saturating_sub(available),
            });
        }

        #[cfg(target_os = "macos")]
        let (read_bytes_per_sec, write_bytes_per_sec) = {
            let (curr_read, curr_write) = iokit::read_total_disk_io_bytes();
            let now = Instant::now();
            let rates = if let Some(prev_t) = self.prev_disk_time {
                let elapsed = now.duration_since(prev_t).as_secs_f64();
                if elapsed > 0.05 {
                    let r_rate = (curr_read.saturating_sub(self.prev_disk_read) as f64 / elapsed) as u64;
                    let w_rate = (curr_write.saturating_sub(self.prev_disk_write) as f64 / elapsed) as u64;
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

        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let (read_bytes_per_sec, write_bytes_per_sec) = (0, 0);

        let disk_stats = DiskStats {
            read_bytes_per_sec,
            write_bytes_per_sec,
            disks: disk_list,
        };

        let net_stats = NetworkStats {
            total_received_bytes_per_sec: total_rx,
            total_transmitted_bytes_per_sec: total_tx,
            interfaces: iface_list,
        };

        (disk_stats, net_stats)
    }
}
