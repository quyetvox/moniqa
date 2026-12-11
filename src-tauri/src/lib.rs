pub mod collector;
pub mod models;

use collector::CollectorHub;
use models::SystemSnapshot;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tauri::{
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager, State, WindowEvent,
};

const DEFAULT_POLL_INTERVAL_MS: u64 = 1000;
const MIN_POLL_INTERVAL_MS: u64 = 250;
const MAX_POLL_INTERVAL_MS: u64 = 5000;
const IDLE_TRAY_POLL_MS: u64 = 3000;

struct TelemetryState {
    latest_snapshot: Mutex<Option<SystemSnapshot>>,
    poll_interval_ms: AtomicU64,
    wake_lock: Mutex<bool>,
    wake_cv: Condvar,
}

impl TelemetryState {
    fn new() -> Self {
        Self {
            latest_snapshot: Mutex::new(None),
            poll_interval_ms: AtomicU64::new(DEFAULT_POLL_INTERVAL_MS),
            wake_lock: Mutex::new(false),
            wake_cv: Condvar::new(),
        }
    }

    fn wake(&self) {
        if let Ok(mut pending) = self.wake_lock.lock() {
            *pending = true;
            self.wake_cv.notify_one();
        }
    }

    fn sleep_interruptible(&self, duration: Duration) {
        if let Ok(mut pending) = self.wake_lock.lock() {
            if *pending {
                *pending = false;
                return;
            }
            let (mut guard, _) = self
                .wake_cv
                .wait_timeout(pending, duration)
                .unwrap_or_else(|e| e.into_inner());
            *guard = false;
        } else {
            std::thread::sleep(duration);
        }
    }
}

#[tauri::command]
fn get_latest_snapshot(state: State<'_, Arc<TelemetryState>>) -> Option<SystemSnapshot> {
    state.latest_snapshot.lock().ok().and_then(|g| g.clone())
}

#[tauri::command]
fn set_poll_interval(interval_ms: u64, state: State<'_, Arc<TelemetryState>>) {
    let clamped = interval_ms.clamp(MIN_POLL_INTERVAL_MS, MAX_POLL_INTERVAL_MS);
    state.poll_interval_ms.store(clamped, Ordering::Relaxed);
    state.wake();
}

#[tauri::command]
fn open_dashboard_window(app: tauri::AppHandle) {
    if let Some(dashboard_win) = app.get_webview_window("dashboard") {
        let _ = dashboard_win.show();
        let _ = dashboard_win.set_focus();
    } else {
        let _ = tauri::WebviewWindowBuilder::new(
            &app,
            "dashboard",
            tauri::WebviewUrl::App("/dashboard".into()),
        )
        .title("MoniQA — System Monitor")
        .inner_size(1040.0, 680.0)
        .min_inner_size(760.0, 520.0)
        .decorations(true)
        .resizable(true)
        .build();
    }
    if let Some(state) = app.try_state::<Arc<TelemetryState>>() {
        state.wake();
    }
}

#[inline]
fn format_tray_title(cpu_usage: f32, cpu_temp_c: f32) -> String {
    if cpu_temp_c > 0.0 {
        format!("{:.0}% {:.0}°C", cpu_usage, cpu_temp_c)
    } else {
        format!("{:.0}%", cpu_usage)
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let telemetry_state = Arc::new(TelemetryState::new());

    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(Arc::clone(&telemetry_state))
        .invoke_handler(tauri::generate_handler![
            open_dashboard_window,
            get_latest_snapshot,
            set_poll_interval
        ])
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let handle = app.handle().clone();

            // 1. Build Menu for Tray Icon (Right-click menu)
            let open_dash =
                MenuItem::with_id(app, "open_dash", "Open Dashboard", true, None::<&str>)?;
            let separator = MenuItem::with_id(app, "sep", "---", false, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit MoniQA", true, None::<&str>)?;
            let tray_menu = Menu::with_items(app, &[&open_dash, &separator, &quit_item])?;

            // 2. Build Tray Icon
            let icon = app.default_window_icon().cloned().unwrap();
            let tray_wake = Arc::clone(&telemetry_state);
            let tray = TrayIconBuilder::new()
                .icon(icon)
                .menu(&tray_menu)
                .show_menu_on_left_click(false)
                .title("MoniQA")
                .on_tray_icon_event(move |tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        if let Some(window) = app.get_webview_window("main") {
                            if window.is_visible().unwrap_or(false) {
                                let _ = window.hide();
                            } else {
                                let _ = window.show();
                                let _ = window.set_focus();
                                tray_wake.wake();
                            }
                        }
                    }
                })
                .on_menu_event(|app, event| match event.id().as_ref() {
                    "open_dash" => {
                        open_dashboard_window(app.clone());
                    }
                    "quit" => {
                        app.exit(0);
                    }
                    _ => {}
                })
                .build(app)?;

            let tray_ref = Arc::new(Mutex::new(tray));

            // 3. Auto-hide Popover Window on Focus Loss
            if let Some(main_window) = app.get_webview_window("main") {
                let win_clone = main_window.clone();
                main_window.on_window_event(move |event| {
                    if let WindowEvent::Focused(false) = event {
                        let _ = win_clone.hide();
                    }
                });
            }

            // 4. Hide dashboard window instead of destroying on close
            if let Some(dashboard_win) = app.get_webview_window("dashboard") {
                let dash_clone = dashboard_win.clone();
                dashboard_win.on_window_event(move |event| {
                    if let WindowEvent::CloseRequested { api, .. } = event {
                        api.prevent_close();
                        let _ = dash_clone.hide();
                    }
                });
            }

            // 5. Window-aware Background Hardware Telemetry Loop
            let emit_handle = handle.clone();
            let tray_for_telemetry = tray_ref.clone();
            let bg_state = Arc::clone(&telemetry_state);

            std::thread::Builder::new()
                .name("moniqa-telemetry".to_string())
                .spawn(move || {
                    let mut hub = CollectorHub::new();

                    // Start ultra-lightweight: only read CPU% + temp for the menubar tray.
                    // Full snapshot & process worker initialize lazily on first window open.
                    let (init_cpu, init_temp) = hub.collect_tray_metrics();
                    let init_title = format_tray_title(init_cpu, init_temp);
                    if let Ok(tray_lock) = tray_for_telemetry.lock() {
                        let _ = tray_lock.set_title(Some(&init_title));
                    }
                    let mut last_tray_title = init_title;

                    loop {
                        let windows = emit_handle.webview_windows();
                        let visible_labels: Vec<String> = windows
                            .iter()
                            .filter(|(_, w)| w.is_visible().unwrap_or(false))
                            .map(|(label, _)| label.clone())
                            .collect();

                        let is_active = !visible_labels.is_empty();
                        hub.set_ui_active(is_active);

                        let (tray_title, sleep_ms) = if !is_active {
                            // Fast path: all windows hidden -> only read CPU% + temp (< 5 us),
                            // zero process enumeration, zero disk/net scan, zero JSON IPC emit.
                            let (cpu_usage, cpu_temp) = hub.collect_tray_metrics();
                            (format_tray_title(cpu_usage, cpu_temp), IDLE_TRAY_POLL_MS)
                        } else {
                            let snapshot = hub.collect_snapshot();
                            let title = format_tray_title(
                                snapshot.cpu.global_usage,
                                snapshot.thermal.cpu_temp_c,
                            );

                            // Emit only to currently visible windows.
                            for label in &visible_labels {
                                let _ = emit_handle.emit_to(label, "system-stats", &snapshot);
                            }

                            if let Ok(mut guard) = bg_state.latest_snapshot.lock() {
                                *guard = Some(snapshot);
                            }

                            let interval = bg_state.poll_interval_ms.load(Ordering::Relaxed);
                            (title, interval)
                        };

                        if tray_title != last_tray_title {
                            if let Ok(tray_lock) = tray_for_telemetry.lock() {
                                let _ = tray_lock.set_title(Some(&tray_title));
                            }
                            last_tray_title = tray_title;
                        }

                        bg_state.sleep_interruptible(Duration::from_millis(sleep_ms));
                    }
                })
                .expect("failed to spawn telemetry thread");

            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_collector_hub_snapshot() {
        let mut hub = CollectorHub::new();
        let snapshot = hub.collect_snapshot();

        assert!(snapshot.cpu.core_count > 0, "CPU core count should be > 0");
        assert!(snapshot.memory.total_bytes > 0, "Memory total should be > 0");
        assert!(
            !snapshot.system_info.os_name.is_empty(),
            "OS name should not be empty"
        );
        println!(
            "[Test Verified] MoniQA snapshot collected: CPU {} cores, RAM {} GB, Chip: {}",
            snapshot.cpu.core_count,
            snapshot.memory.total_bytes / (1024 * 1024 * 1024),
            snapshot.system_info.chip_name
        );
    }

    #[test]
    fn test_collector_hub_tray_fast_path() {
        let mut hub = CollectorHub::new();
        let (cpu_usage, cpu_temp) = hub.collect_tray_metrics();
        assert!(cpu_usage.is_finite() && cpu_usage >= 0.0);
        assert!(cpu_temp.is_finite() && cpu_temp >= 0.0);
    }
}
