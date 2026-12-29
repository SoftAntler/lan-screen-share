use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::Local;
use serde::{Deserialize, Serialize};

use crate::capture::{
    DisplayInfo, ResolutionPreset, SourceKind, WindowInfo, enumerate_displays, enumerate_windows,
    make_privacy_frame_jpeg,
};
use crate::qr;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct ShareSettings {
    pub port: u16,
    pub source_kind: SourceKind,
    pub display_id: String,
    pub resolution: ResolutionPreset,
    pub target_fps: u32,
    pub jpeg_quality: u8,
    pub include_cursor: bool,
    pub share_audio: bool,
    pub notify_new_viewer: bool,
    pub pin_enabled: bool,
    pub pin_code: String,
    pub close_to_tray: bool,
    pub auto_start_stream: bool,
    pub language: Option<String>,
    pub width: u32,
    pub height: u32,
}

impl Default for ShareSettings {
    fn default() -> Self {
        Self {
            port: 8088,
            source_kind: SourceKind::Monitor,
            display_id: String::from("display-1"),
            resolution: ResolutionPreset::P1080,
            target_fps: 30,
            jpeg_quality: 72,
            include_cursor: true,
            share_audio: true,
            notify_new_viewer: true,
            pin_enabled: false,
            pin_code: generate_pin(),
            close_to_tray: true,
            auto_start_stream: false,
            language: None,
            width: 1120,
            height: 760,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewerSession {
    pub id: u64,
    pub ip: String,
    pub mode: String,
    pub connected_at: String,
}

pub struct ViewerEntry {
    pub session: ViewerSession,
    pub kicked: Arc<AtomicBool>,
}

#[derive(Clone, Debug)]
pub struct FrameSlot {
    pub seq: u64,
    pub jpeg: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub active: bool,
}

pub struct FrameHub {
    state: Mutex<FrameSlot>,
    cv: Condvar,
    privacy_jpeg: Arc<Vec<u8>>,
}

impl FrameHub {
    pub fn new() -> Self {
        let privacy = Arc::new(make_privacy_frame_jpeg(640, 360));
        Self {
            state: Mutex::new(FrameSlot {
                seq: 0,
                jpeg: Arc::clone(&privacy),
                width: 640,
                height: 360,
                active: false,
            }),
            cv: Condvar::new(),
            privacy_jpeg: privacy,
        }
    }

    pub fn publish_frame(&self, jpeg: Vec<u8>, width: u32, height: u32) {
        if let Ok(mut guard) = self.state.lock() {
            guard.seq = guard.seq.wrapping_add(1);
            guard.jpeg = Arc::new(jpeg);
            guard.width = width;
            guard.height = height;
            guard.active = true;
            self.cv.notify_all();
        }
    }

    pub fn publish_privacy(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.seq = guard.seq.wrapping_add(1);
            guard.jpeg = Arc::clone(&self.privacy_jpeg);
            guard.width = 640;
            guard.height = 360;
            guard.active = true;
            self.cv.notify_all();
        }
    }

    pub fn mark_stopped(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.active = false;
            guard.seq = guard.seq.wrapping_add(1);
            guard.jpeg = Arc::clone(&self.privacy_jpeg);
            self.cv.notify_all();
        }
    }

    pub fn notify_all(&self) {
        self.cv.notify_all();
    }

    pub fn latest_frame(&self) -> (u64, Arc<Vec<u8>>, u32, u32, bool) {
        if let Ok(guard) = self.state.lock() {
            (
                guard.seq,
                Arc::clone(&guard.jpeg),
                guard.width,
                guard.height,
                guard.active,
            )
        } else {
            (0, Arc::clone(&self.privacy_jpeg), 640, 360, false)
        }
    }

    pub fn wait_next_frame(&self, last_seq: u64, timeout: Duration) -> Option<(u64, Arc<Vec<u8>>)> {
        let Ok(mut guard) = self.state.lock() else {
            return None;
        };
        if guard.active && guard.seq != last_seq {
            return Some((guard.seq, Arc::clone(&guard.jpeg)));
        }
        let Ok((next, _)) = self.cv.wait_timeout(guard, timeout) else {
            return None;
        };
        guard = next;
        if !guard.active {
            return None;
        }
        Some((guard.seq, Arc::clone(&guard.jpeg)))
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiSnapshot {
    pub lang: String,
    pub autostart: bool,
    pub firewall_ok: bool,
    pub local_ip: String,
    pub host_name: String,
    pub streaming: bool,
    pub paused: bool,
    pub blanked: bool,
    pub server_error: Option<String>,
    pub share_url: String,
    pub tv_url: String,
    pub qr_svg: String,
    pub actual_fps: f32,
    pub frame_kb: f32,
    pub bitrate_mbps: f32,
    pub out_width: u32,
    pub out_height: u32,
    pub capture_engine: String,
    pub displays: Vec<DisplayInfo>,
    pub windows: Vec<WindowInfo>,
    pub target_window_hwnd: isize,
    pub viewers: Vec<ViewerSession>,
    pub blocked_ips: Vec<String>,
    pub preview_data_url: Option<String>,
    pub toast: Option<String>,
    pub settings: ShareSettings,
}

pub struct ShareStore {
    pub data_dir: PathBuf,
    pub settings: ShareSettings,
    pub lang: String,
    pub local_ip: String,
    pub host_name: String,
    pub window_hidden: bool,
    pub exiting: bool,
    pub hwnd: isize,
    pub streaming: bool,
    pub paused: bool,
    pub blanked: bool,
    pub server_error: Option<String>,
    pub actual_fps: f32,
    pub frame_kb: f32,
    pub bitrate_mbps: f32,
    pub out_width: u32,
    pub out_height: u32,
    pub capture_engine: String,
    pub displays: Vec<DisplayInfo>,
    pub windows: Vec<WindowInfo>,
    pub target_window_hwnd: isize,
    pub viewers: BTreeMap<u64, ViewerEntry>,
    pub blocked_ips: BTreeSet<String>,
    pub firewall_ok: bool,
    pub toast: Option<String>,
    next_viewer_id: u64,
    last_notified_ip: HashMap<String, Instant>,
}

impl ShareStore {
    pub fn load(data_dir: PathBuf, default_lang: &str, local_ip: String) -> Self {
        let _ = fs::create_dir_all(&data_dir);
        let mut settings = load_settings(&data_dir);
        if settings.pin_code.trim().is_empty() {
            settings.pin_code = generate_pin();
        }
        let lang = settings
            .language
            .clone()
            .unwrap_or_else(|| default_lang.to_string());
        let displays = enumerate_displays();
        if !displays.iter().any(|d| d.id == settings.display_id) {
            if let Some(first) = displays.first() {
                settings.display_id = first.id.clone();
            }
        }
        let windows = enumerate_windows(0);
        let target_window_hwnd = windows.first().map(|w| w.hwnd).unwrap_or(0);
        if settings.source_kind == SourceKind::Window && target_window_hwnd == 0 {
            settings.source_kind = SourceKind::Monitor;
        }
        let host_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| String::from("Windows-PC"));
        let auto_start = settings.auto_start_stream;

        Self {
            data_dir,
            settings,
            lang,
            local_ip,
            host_name,
            window_hidden: false,
            exiting: false,
            hwnd: 0,
            streaming: auto_start,
            paused: false,
            blanked: false,
            server_error: None,
            actual_fps: 0.0,
            frame_kb: 0.0,
            bitrate_mbps: 0.0,
            out_width: 0,
            out_height: 0,
            capture_engine: String::from("DXGI"),
            displays,
            windows,
            target_window_hwnd,
            viewers: BTreeMap::new(),
            blocked_ips: BTreeSet::new(),
            firewall_ok: false,
            toast: None,
            next_viewer_id: 1,
            last_notified_ip: HashMap::new(),
        }
    }

    pub fn save_settings(&self) {
        let _ = fs::create_dir_all(&self.data_dir);
        let path = self.data_dir.join("settings.json");
        if let Ok(json) = serde_json::to_string_pretty(&self.settings) {
            let _ = atomic_write(&path, json.as_bytes());
        }
    }

    pub fn refresh_sources(&mut self) {
        self.displays = enumerate_displays();
        if !self.displays.iter().any(|d| d.id == self.settings.display_id) {
            if let Some(first) = self.displays.first() {
                self.settings.display_id = first.id.clone();
            }
        }
        self.windows = enumerate_windows(self.hwnd);
        if self.target_window_hwnd == 0
            || !self.windows.iter().any(|w| w.hwnd == self.target_window_hwnd)
        {
            self.target_window_hwnd = self.windows.first().map(|w| w.hwnd).unwrap_or(0);
        }
    }

    pub fn active_display(&self) -> DisplayInfo {
        self.displays
            .iter()
            .find(|d| d.id == self.settings.display_id)
            .or_else(|| self.displays.first())
            .cloned()
            .unwrap_or(DisplayInfo {
                id: String::from("display-1"),
                label: String::from("Monitor 1"),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                is_primary: true,
            })
    }

    pub fn is_ip_blocked(&self, ip: &str) -> bool {
        self.blocked_ips.contains(ip)
    }

    pub fn register_viewer(&mut self, ip: String, mode: &str) -> (u64, Arc<AtomicBool>, bool) {
        let id = self.next_viewer_id;
        self.next_viewer_id += 1;
        let kicked = Arc::new(AtomicBool::new(false));
        let should_notify = self.settings.notify_new_viewer
            && ip != "127.0.0.1"
            && ip != "::1"
            && match self.last_notified_ip.get(&ip) {
                Some(prev) => prev.elapsed() >= Duration::from_secs(15),
                None => true,
            };
        if should_notify {
            self.last_notified_ip.insert(ip.clone(), Instant::now());
        }
        self.viewers.insert(
            id,
            ViewerEntry {
                session: ViewerSession {
                    id,
                    ip,
                    mode: mode.to_string(),
                    connected_at: Local::now().format("%H:%M:%S").to_string(),
                },
                kicked: Arc::clone(&kicked),
            },
        );
        (id, kicked, should_notify)
    }

    pub fn unregister_viewer(&mut self, id: u64) {
        self.viewers.remove(&id);
    }

    pub fn kick_viewer(&mut self, id: u64, block_ip: bool) -> Option<String> {
        let entry = self.viewers.get(&id)?;
        let ip = entry.session.ip.clone();
        entry.kicked.store(true, Ordering::Relaxed);
        if block_ip {
            self.blocked_ips.insert(ip.clone());
            for v in self.viewers.values() {
                if v.session.ip == ip {
                    v.kicked.store(true, Ordering::Relaxed);
                }
            }
        }
        Some(ip)
    }

    pub fn unblock_ip(&mut self, ip: &str) {
        self.blocked_ips.remove(ip);
    }

    pub fn share_urls(&self) -> (String, String, String) {
        let base = format!("http://{}:{}", self.local_ip, self.settings.port);
        if self.settings.pin_enabled && !self.settings.pin_code.trim().is_empty() {
            let pin = self.settings.pin_code.trim();
            (
                base.clone(),
                format!("{}/?pin={}", base, pin),
                format!("{}/tv?pin={}", base, pin),
            )
        } else {
            (base.clone(), base.clone(), format!("{}/tv", base))
        }
    }

    pub fn build_ui_snapshot(&self, autostart: bool, preview_data_url: Option<String>) -> UiSnapshot {
        let (share_url, qr_url, tv_url) = self.share_urls();
        let qr_svg = qr::render_qr_svg(&qr_url);
        UiSnapshot {
            lang: self.lang.clone(),
            autostart,
            firewall_ok: self.firewall_ok,
            local_ip: self.local_ip.clone(),
            host_name: self.host_name.clone(),
            streaming: self.streaming,
            paused: self.paused,
            blanked: self.blanked,
            server_error: self.server_error.clone(),
            share_url,
            tv_url,
            qr_svg,
            actual_fps: self.actual_fps,
            frame_kb: self.frame_kb,
            bitrate_mbps: self.bitrate_mbps,
            out_width: self.out_width,
            out_height: self.out_height,
            capture_engine: self.capture_engine.clone(),
            displays: self.displays.clone(),
            windows: self.windows.clone(),
            target_window_hwnd: self.target_window_hwnd,
            viewers: self.viewers.values().map(|e| e.session.clone()).collect(),
            blocked_ips: self.blocked_ips.iter().cloned().collect(),
            preview_data_url,
            toast: self.toast.clone(),
            settings: self.settings.clone(),
        }
    }
}

pub fn generate_pin() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64 ^ d.as_secs())
        .unwrap_or(4829);
    let code = 1000 + (nanos % 9000);
    format!("{:04}", code)
}

pub fn default_data_dir() -> PathBuf {
    let base = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    base.join("SoftAntler").join("LanScreenShare")
}

fn load_settings(data_dir: &Path) -> ShareSettings {
    let path = data_dir.join("settings.json");
    let Ok(raw) = fs::read_to_string(&path) else {
        return ShareSettings::default();
    };
    let clean = raw.trim_start_matches('\u{feff}');
    serde_json::from_str::<ShareSettings>(clean).unwrap_or_default()
}

fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manages_viewers_kick_block_and_pin_urls() {
        let dir = std::env::temp_dir().join(format!("lss_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut store = ShareStore::load(dir.clone(), "en", "192.168.1.40".into());
        store.settings.port = 8088;
        store.settings.pin_enabled = true;
        store.settings.pin_code = String::from("7391");

        let (base, qr_url, tv_url) = store.share_urls();
        assert_eq!(base, "http://192.168.1.40:8088");
        assert_eq!(qr_url, "http://192.168.1.40:8088/?pin=7391");
        assert_eq!(tv_url, "http://192.168.1.40:8088/tv?pin=7391");

        let (vid, kicked, notify) = store.register_viewer("192.168.1.99".into(), "TV");
        assert_eq!(store.viewers.len(), 1);
        assert!(notify);
        assert!(!kicked.load(Ordering::Relaxed));

        let kicked_ip = store.kick_viewer(vid, true);
        assert_eq!(kicked_ip.as_deref(), Some("192.168.1.99"));
        assert!(kicked.load(Ordering::Relaxed));
        assert!(store.is_ip_blocked("192.168.1.99"));

        store.unblock_ip("192.168.1.99");
        assert!(!store.is_ip_blocked("192.168.1.99"));
        store.unregister_viewer(vid);
        assert!(store.viewers.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
