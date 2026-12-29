#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod capture;
mod qr;
mod server;
mod state;
mod tray;
mod win_util;

use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::platform::windows::WindowExtWindows;
use tao::window::{Icon, Window, WindowBuilder};
use wry::{WebContext, WebView, WebViewBuilder};

use crate::audio::AudioHub;
use crate::capture::{ResolutionPreset, SourceKind};
use crate::state::{FrameHub, ShareStore, default_data_dir, generate_pin};
use crate::tray::{AppEvent, spawn_background_services};

const WINDOW_TITLE: &str = "LAN Screen Share";
const INSTANCE_MUTEX: &str = "Local\\SoftAntler.LanScreenShare.SingleInstance";
const APP_ICON_PNG: &[u8] = include_bytes!("../assets/icon.png");
const TRAY_ICON_PNG: &[u8] = include_bytes!("../assets/tray_icon.png");
const DASHBOARD_HTML: &str = include_str!("dashboard.html");

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum UiCommand {
    Ready,
    ToggleStream,
    TogglePause,
    ToggleBlank,
    SetSourceKind { kind: SourceKind },
    SetDisplay { display_id: String },
    SetWindow { hwnd: isize },
    RefreshSources,
    SetResolution { resolution: ResolutionPreset },
    SetFps { fps: u32 },
    SetQuality { quality: u8 },
    SetCursor { enabled: bool },
    SetAudio { enabled: bool },
    SetNotifyViewer { enabled: bool },
    KickViewer { id: u64, block: bool },
    UnblockIp { ip: String },
    ApplyFirewall,
    RemoveFirewall,
    RefreshFirewall,
    SetPort { port: u16 },
    SetPin { enabled: bool, pin: String },
    RegeneratePin,
    SetAutostart { enabled: bool },
    SetCloseToTray { enabled: bool },
    SetAutoStartStream { enabled: bool },
    SetLang { lang: String },
    CopyUrl { url: String },
    OpenBrowser { url: String },
    MinimizeToTray,
    DismissToast,
}

fn main() {
    win_util::enable_per_monitor_dpi();

    let _instance_guard = match win_util::SingleInstanceGuard::acquire(INSTANCE_MUTEX, WINDOW_TITLE)
    {
        Some(guard) => guard,
        None => return,
    };

    let start_minimized = std::env::args().any(|a| a == "--minimized" || a == "--tray");
    let system_lang = win_util::detect_system_language();
    let data_dir = default_data_dir();
    let local_ip = win_util::detect_local_ip();

    let mut store_inner = ShareStore::load(data_dir.clone(), system_lang, local_ip);
    store_inner.window_hidden = start_minimized;

    let init_w = store_inner.settings.width.clamp(960, 3840) as f64;
    let init_h = store_inner.settings.height.clamp(640, 2160) as f64;

    let store = Arc::new(Mutex::new(store_inner));
    let hub = Arc::new(FrameHub::new());
    let audio_hub = Arc::new(AudioHub::new());
    let event_loop = EventLoopBuilder::<AppEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let decoded_app_icon = win_util::decode_png_rgba(APP_ICON_PNG);
    let decoded_tray_icon = win_util::decode_png_rgba(TRAY_ICON_PNG);

    let mut win_builder = WindowBuilder::new()
        .with_title(WINDOW_TITLE)
        .with_inner_size(LogicalSize::new(init_w, init_h))
        .with_min_inner_size(LogicalSize::new(960.0, 640.0))
        .with_visible(!start_minimized);

    if let Some((ref rgba, w, h)) = decoded_app_icon {
        if let Ok(icon) = Icon::from_rgba(rgba.clone(), w, h) {
            win_builder = win_builder.with_window_icon(Some(icon));
        }
    }

    let window = win_builder.build(&event_loop).expect("failed to create window");
    let hwnd = window.hwnd();
    win_util::enable_dark_titlebar(hwnd);

    if let Ok(mut guard) = store.lock() {
        guard.hwnd = hwnd;
        guard.refresh_sources();
    }

    if let Some((rgba, w, h)) = decoded_tray_icon.or_else(|| decoded_app_icon.clone()) {
        spawn_background_services(
            Arc::clone(&store),
            Arc::clone(&hub),
            Arc::clone(&audio_hub),
            proxy.clone(),
            rgba,
            w,
            h,
        );
    }

    let ui_data_dir = data_dir.join("ui_data");
    let _ = std::fs::create_dir_all(&ui_data_dir);
    let mut web_ctx = WebContext::new(Some(ui_data_dir));

    let ipc_proxy = proxy.clone();
    let webview = WebViewBuilder::with_web_context(&mut web_ctx)
        .with_background_color((15, 18, 24, 255))
        .with_html(DASHBOARD_HTML)
        .with_ipc_handler(move |req| {
            let _ = ipc_proxy.send_event(AppEvent::Ipc(req.body().clone()));
        })
        .build(&window)
        .expect("failed to build dashboard webview");

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::WindowEvent { event, .. } => match event {
                WindowEvent::CloseRequested => {
                    let hide_instead = store
                        .lock()
                        .map(|s| !s.exiting && s.settings.close_to_tray)
                        .unwrap_or(false);
                    if hide_instead {
                        if let Ok(mut guard) = store.lock() {
                            guard.window_hidden = true;
                        }
                        win_util::hide_window(hwnd);
                    } else {
                        if let Ok(mut guard) = store.lock() {
                            persist_window_size(&window, &mut guard);
                            guard.exiting = true;
                            guard.streaming = false;
                            guard.save_settings();
                        }
                        hub.mark_stopped();
                        audio_hub.mark_stopped();
                        *control_flow = ControlFlow::Exit;
                    }
                }
                _ => {}
            },
            Event::UserEvent(app_event) => match app_event {
                AppEvent::RefreshUi => {
                    push_snapshot(&webview, &store, &hub);
                }
                AppEvent::ExitApp => {
                    if let Ok(mut guard) = store.lock() {
                        persist_window_size(&window, &mut guard);
                        guard.exiting = true;
                        guard.streaming = false;
                        guard.save_settings();
                    }
                    hub.mark_stopped();
                    audio_hub.mark_stopped();
                    *control_flow = ControlFlow::Exit;
                }
                AppEvent::Ipc(raw) => {
                    if let Ok(cmd) = serde_json::from_str::<UiCommand>(&raw) {
                        handle_ui_command(cmd, hwnd, &webview, &store, &hub, &audio_hub, &proxy);
                    }
                }
            },
            _ => {}
        }
    });
}

fn handle_ui_command(
    cmd: UiCommand,
    hwnd: isize,
    webview: &WebView,
    store: &Arc<Mutex<ShareStore>>,
    hub: &Arc<FrameHub>,
    audio_hub: &Arc<AudioHub>,
    proxy: &EventLoopProxy<AppEvent>,
) {
    match cmd {
        UiCommand::Ready => {
            push_snapshot(webview, store, hub);
        }
        UiCommand::ToggleStream => {
            if let Ok(mut guard) = store.lock() {
                guard.streaming = !guard.streaming;
                if !guard.streaming {
                    guard.paused = false;
                    guard.blanked = false;
                    guard.actual_fps = 0.0;
                    guard.bitrate_mbps = 0.0;
                }
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::TogglePause => {
            if let Ok(mut guard) = store.lock() {
                if guard.streaming {
                    guard.paused = !guard.paused;
                    if guard.paused {
                        guard.blanked = false;
                    }
                }
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::ToggleBlank => {
            if let Ok(mut guard) = store.lock() {
                if guard.streaming {
                    guard.blanked = !guard.blanked;
                    if guard.blanked {
                        guard.paused = false;
                    }
                }
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::SetSourceKind { kind } => {
            if let Ok(mut guard) = store.lock() {
                guard.settings.source_kind = kind;
                if kind == SourceKind::Window {
                    guard.refresh_sources();
                }
                guard.save_settings();
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::SetDisplay { display_id } => {
            if let Ok(mut guard) = store.lock() {
                guard.settings.source_kind = SourceKind::Monitor;
                guard.settings.display_id = display_id;
                guard.save_settings();
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::SetWindow { hwnd: target } => {
            if let Ok(mut guard) = store.lock() {
                guard.settings.source_kind = SourceKind::Window;
                guard.target_window_hwnd = target;
                guard.save_settings();
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::RefreshSources => {
            if let Ok(mut guard) = store.lock() {
                guard.refresh_sources();
                guard.toast = Some(if guard.lang == "pl" {
                    String::from("Odświeżono listę ekranów i okien.")
                } else {
                    String::from("Display and window list refreshed.")
                });
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::SetResolution { resolution } => {
            if let Ok(mut guard) = store.lock() {
                guard.settings.resolution = resolution;
                guard.save_settings();
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::SetFps { fps } => {
            if let Ok(mut guard) = store.lock() {
                guard.settings.target_fps = fps.clamp(1, 60);
                guard.save_settings();
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::SetQuality { quality } => {
            if let Ok(mut guard) = store.lock() {
                guard.settings.jpeg_quality = quality.clamp(25, 95);
                guard.save_settings();
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::SetCursor { enabled } => {
            if let Ok(mut guard) = store.lock() {
                guard.settings.include_cursor = enabled;
                guard.save_settings();
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::SetAudio { enabled } => {
            if let Ok(mut guard) = store.lock() {
                guard.settings.share_audio = enabled;
                guard.save_settings();
            }
            if !enabled {
                audio_hub.mark_stopped();
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::SetNotifyViewer { enabled } => {
            if let Ok(mut guard) = store.lock() {
                guard.settings.notify_new_viewer = enabled;
                guard.save_settings();
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::KickViewer { id, block } => {
            if let Ok(mut guard) = store.lock() {
                if let Some(ip) = guard.kick_viewer(id, block) {
                    guard.toast = Some(if guard.lang == "pl" {
                        if block {
                            format!("Rozłączono i zablokowano adres {}.", ip)
                        } else {
                            format!("Rozłączono widza {}.", ip)
                        }
                    } else if block {
                        format!("Disconnected and blocked {}.", ip)
                    } else {
                        format!("Disconnected viewer {}.", ip)
                    });
                }
            }
            hub.notify_all();
            push_snapshot(webview, store, hub);
        }
        UiCommand::UnblockIp { ip } => {
            if let Ok(mut guard) = store.lock() {
                guard.unblock_ip(&ip);
                guard.toast = Some(if guard.lang == "pl" {
                    format!("Odblokowano adres {}.", ip)
                } else {
                    format!("Unblocked {}.", ip)
                });
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::ApplyFirewall => {
            let port = store.lock().map(|g| g.settings.port).unwrap_or(8088);
            let res = win_util::apply_firewall_rule_uac(port);
            if let Ok(mut guard) = store.lock() {
                guard.toast = Some(match res {
                    Ok(()) => {
                        if guard.lang == "pl" {
                            format!("Zatwierdź okno UAC, aby dodać regułę zapory dla portu {}.", port)
                        } else {
                            format!("Confirm the UAC prompt to allow port {} in Windows Firewall.", port)
                        }
                    }
                    Err(e) => e,
                });
            }
            schedule_firewall_recheck(Arc::clone(store), proxy.clone(), port);
            push_snapshot(webview, store, hub);
        }
        UiCommand::RemoveFirewall => {
            let port = store.lock().map(|g| g.settings.port).unwrap_or(8088);
            let res = win_util::remove_firewall_rule_uac();
            if let Ok(mut guard) = store.lock() {
                guard.toast = Some(match res {
                    Ok(()) => {
                        if guard.lang == "pl" {
                            String::from("Zatwierdź okno UAC, aby usunąć regułę zapory.")
                        } else {
                            String::from("Confirm the UAC prompt to remove the firewall rule.")
                        }
                    }
                    Err(e) => e,
                });
            }
            schedule_firewall_recheck(Arc::clone(store), proxy.clone(), port);
            push_snapshot(webview, store, hub);
        }
        UiCommand::RefreshFirewall => {
            let port = store.lock().map(|g| g.settings.port).unwrap_or(8088);
            let st = Arc::clone(store);
            let pr = proxy.clone();
            thread::spawn(move || {
                let ok = win_util::check_firewall_rule(port);
                if let Ok(mut g) = st.lock() {
                    g.firewall_ok = ok;
                }
                let _ = pr.send_event(AppEvent::RefreshUi);
            });
        }
        UiCommand::SetPort { port } => {
            let clamped = port.max(1024);
            if let Ok(mut guard) = store.lock() {
                guard.settings.port = clamped;
                guard.save_settings();
                guard.toast = Some(if guard.lang == "pl" {
                    format!("Zapisano port {}.", clamped)
                } else {
                    format!("Saved port {}.", clamped)
                });
            }
            let st = Arc::clone(store);
            let pr = proxy.clone();
            thread::spawn(move || {
                let ok = win_util::check_firewall_rule(clamped);
                if let Ok(mut g) = st.lock() {
                    g.firewall_ok = ok;
                }
                let _ = pr.send_event(AppEvent::RefreshUi);
            });
            push_snapshot(webview, store, hub);
        }
        UiCommand::SetPin { enabled, pin } => {
            if let Ok(mut guard) = store.lock() {
                let clean: String = pin
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .take(8)
                    .collect();
                guard.settings.pin_enabled = enabled;
                if !clean.is_empty() {
                    guard.settings.pin_code = clean;
                }
                guard.save_settings();
                guard.toast = Some(if guard.lang == "pl" {
                    String::from("Zapisano ustawienia ochrony PIN.")
                } else {
                    String::from("PIN protection settings saved.")
                });
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::RegeneratePin => {
            if let Ok(mut guard) = store.lock() {
                guard.settings.pin_code = generate_pin();
                guard.save_settings();
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::SetAutostart { enabled } => {
            let _ = win_util::set_autostart(enabled);
            push_snapshot(webview, store, hub);
        }
        UiCommand::SetCloseToTray { enabled } => {
            if let Ok(mut guard) = store.lock() {
                guard.settings.close_to_tray = enabled;
                guard.save_settings();
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::SetAutoStartStream { enabled } => {
            if let Ok(mut guard) = store.lock() {
                guard.settings.auto_start_stream = enabled;
                guard.save_settings();
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::SetLang { lang } => {
            if lang == "pl" || lang == "en" {
                if let Ok(mut guard) = store.lock() {
                    guard.lang = lang.clone();
                    guard.settings.language = Some(lang);
                    guard.save_settings();
                }
                push_snapshot(webview, store, hub);
            }
        }
        UiCommand::CopyUrl { url } => {
            let res = win_util::copy_text_to_clipboard(&url);
            if let Ok(mut guard) = store.lock() {
                guard.toast = Some(match res {
                    Ok(()) => {
                        if guard.lang == "pl" {
                            format!("Skopiowano adres: {}", url)
                        } else {
                            format!("Copied URL: {}", url)
                        }
                    }
                    Err(e) => e,
                });
            }
            push_snapshot(webview, store, hub);
        }
        UiCommand::OpenBrowser { url } => {
            let _ = Command::new("cmd").args(["/C", "start", "", &url]).spawn();
        }
        UiCommand::MinimizeToTray => {
            if let Ok(mut guard) = store.lock() {
                guard.window_hidden = true;
            }
            win_util::hide_window(hwnd);
        }
        UiCommand::DismissToast => {
            if let Ok(mut guard) = store.lock() {
                guard.toast = None;
            }
            push_snapshot(webview, store, hub);
        }
    }
}

fn schedule_firewall_recheck(
    store: Arc<Mutex<ShareStore>>,
    proxy: EventLoopProxy<AppEvent>,
    port: u16,
) {
    thread::spawn(move || {
        for wait_ms in [1400u64, 2400u64] {
            thread::sleep(Duration::from_millis(wait_ms));
            let ok = win_util::check_firewall_rule(port);
            if let Ok(mut g) = store.lock() {
                g.firewall_ok = ok;
            }
            let _ = proxy.send_event(AppEvent::RefreshUi);
        }
    });
}

fn push_snapshot(webview: &WebView, store: &Arc<Mutex<ShareStore>>, hub: &Arc<FrameHub>) {
    let autostart = win_util::is_autostart_enabled();
    let preview_data_url = {
        let (_, jpeg, _, _, active) = hub.latest_frame();
        if active && !jpeg.is_empty() && jpeg.len() <= 550 * 1024 {
            Some(format!("data:image/jpeg;base64,{}", win_util::encode_base64(&jpeg)))
        } else {
            None
        }
    };
    let json = {
        let Ok(guard) = store.lock() else {
            return;
        };
        if guard.window_hidden {
            return;
        }
        let snap = guard.build_ui_snapshot(autostart, preview_data_url);
        serde_json::to_string(&snap).ok()
    };
    if let Some(payload) = json {
        let script = format!("window.__renderSnapshot && window.__renderSnapshot({});", payload);
        let _ = webview.evaluate_script(&script);
    }
}

fn persist_window_size(window: &Window, store: &mut ShareStore) {
    if !window.is_minimized() {
        let scale = window.scale_factor();
        let phys = window.inner_size();
        let w = (phys.width as f64 / scale).round() as u32;
        let h = (phys.height as f64 / scale).round() as u32;
        if w >= 960 && h >= 640 {
            store.settings.width = w;
            store.settings.height = h;
        }
    }
}
