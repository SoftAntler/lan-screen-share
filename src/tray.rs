use std::ptr;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use tao::event_loop::EventLoopProxy;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT,
    TranslateMessage,
};

use crate::audio::{AudioHub, spawn_audio_loop};
use crate::capture::{ScreenCapturer, SourceKind};
use crate::server::StreamServerHandle;
use crate::state::{FrameHub, ShareStore};
use crate::win_util;

#[derive(Debug)]
pub enum AppEvent {
    Ipc(String),
    RefreshUi,
    ExitApp,
}

pub fn spawn_background_services(
    store: Arc<Mutex<ShareStore>>,
    hub: Arc<FrameHub>,
    audio_hub: Arc<AudioHub>,
    proxy: EventLoopProxy<AppEvent>,
    icon_rgba: Vec<u8>,
    icon_w: u32,
    icon_h: u32,
) {
    spawn_capture_loop(Arc::clone(&store), Arc::clone(&hub));
    spawn_audio_loop(Arc::clone(&store), Arc::clone(&audio_hub));

    let fw_store = Arc::clone(&store);
    let fw_proxy = proxy.clone();
    thread::spawn(move || {
        let port = fw_store.lock().map(|g| g.settings.port).unwrap_or(8088);
        let ok = win_util::check_firewall_rule(port);
        if let Ok(mut g) = fw_store.lock() {
            g.firewall_ok = ok;
        }
        let _ = fw_proxy.send_event(AppEvent::RefreshUi);
    });

    thread::spawn(move || {
        let initial_lang = store
            .lock()
            .map(|s| s.lang.clone())
            .unwrap_or_else(|_| String::from("en"));

        let (lbl_show, lbl_stream, lbl_pause, lbl_exit) = tray_labels(&initial_lang, false, false);
        let initial_status = if initial_lang == "pl" {
            String::from("Gotowy")
        } else {
            String::from("Ready")
        };

        let status_item = MenuItem::new(&initial_status, false, None);
        let show_item = MenuItem::new(lbl_show, true, None);
        let stream_item = MenuItem::new(lbl_stream, true, None);
        let pause_item = MenuItem::new(lbl_pause, true, None);
        let exit_item = MenuItem::new(lbl_exit, true, None);

        let menu = Menu::new();
        let _ = menu.append(&status_item);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&show_item);
        let _ = menu.append(&stream_item);
        let _ = menu.append(&pause_item);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&exit_item);

        let show_id = show_item.id().clone();
        let stream_id = stream_item.id().clone();
        let pause_id = pause_item.id().clone();
        let exit_id = exit_item.id().clone();

        let tray_icon = Icon::from_rgba(icon_rgba, icon_w, icon_h).ok().and_then(|icon| {
            TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("LAN Screen Share")
                .with_icon(icon)
                .build()
                .ok()
        });

        let mut server_handle: Option<StreamServerHandle> = None;
        let mut last_lang = initial_lang;
        let mut last_streaming = false;
        let mut last_paused = false;
        let mut last_status = initial_status;
        let mut last_tooltip = String::from("LAN Screen Share");
        let mut last_ui_push = Instant::now();

        let tray_rx = TrayIconEvent::receiver();
        let menu_rx = MenuEvent::receiver();

        loop {
            unsafe {
                MsgWaitForMultipleObjects(0, ptr::null(), 0, 140, QS_ALLINPUT);
                let mut msg: MSG = std::mem::zeroed();
                while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }

            while let Ok(event) = tray_rx.try_recv() {
                let open = matches!(
                    event,
                    TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } | TrayIconEvent::DoubleClick {
                        button: MouseButton::Left,
                        ..
                    }
                );
                if open {
                    if let Ok(mut guard) = store.lock() {
                        guard.window_hidden = false;
                        let hwnd = guard.hwnd;
                        drop(guard);
                        win_util::show_and_focus_window(hwnd);
                        let _ = proxy.send_event(AppEvent::RefreshUi);
                    }
                }
            }

            while let Ok(event) = menu_rx.try_recv() {
                if event.id == show_id {
                    if let Ok(mut guard) = store.lock() {
                        guard.window_hidden = false;
                        let hwnd = guard.hwnd;
                        drop(guard);
                        win_util::show_and_focus_window(hwnd);
                        let _ = proxy.send_event(AppEvent::RefreshUi);
                    }
                } else if event.id == stream_id {
                    if let Ok(mut guard) = store.lock() {
                        guard.streaming = !guard.streaming;
                        if !guard.streaming {
                            guard.paused = false;
                            guard.blanked = false;
                            guard.actual_fps = 0.0;
                            guard.bitrate_mbps = 0.0;
                        }
                        drop(guard);
                        let _ = proxy.send_event(AppEvent::RefreshUi);
                    }
                } else if event.id == pause_id {
                    if let Ok(mut guard) = store.lock() {
                        if guard.streaming {
                            guard.paused = !guard.paused;
                        }
                        drop(guard);
                        let _ = proxy.send_event(AppEvent::RefreshUi);
                    }
                } else if event.id == exit_id {
                    if let Ok(mut guard) = store.lock() {
                        guard.exiting = true;
                        guard.streaming = false;
                        guard.save_settings();
                        let hwnd = guard.hwnd;
                        drop(guard);
                        win_util::post_close_window(hwnd);
                        let _ = proxy.send_event(AppEvent::ExitApp);
                    }
                }
            }

            reconcile_server(&store, &hub, &audio_hub, &mut server_handle);

            let (exiting, lang, streaming, paused, status_text, tooltip_text, window_hidden) = {
                let Ok(guard) = store.lock() else {
                    break;
                };
                if guard.exiting {
                    (true, String::new(), false, false, String::new(), String::new(), true)
                } else {
                    let v_count = guard.viewers.len();
                    let status = if !guard.streaming {
                        if guard.lang == "pl" {
                            String::from("Gotowy")
                        } else {
                            String::from("Ready")
                        }
                    } else if guard.blanked {
                        if guard.lang == "pl" {
                            format!("Ekran ukryty • {} widz.", v_count)
                        } else {
                            format!("Blanked • {} viewer(s)", v_count)
                        }
                    } else if guard.paused {
                        if guard.lang == "pl" {
                            format!("Pauza • {} widz.", v_count)
                        } else {
                            format!("Paused • {} viewer(s)", v_count)
                        }
                    } else if guard.lang == "pl" {
                        format!(
                            "LIVE • {:.0} FPS ({}) • {} widz.",
                            guard.actual_fps, guard.capture_engine, v_count
                        )
                    } else {
                        format!(
                            "LIVE • {:.0} FPS ({}) • {} viewer(s)",
                            guard.actual_fps, guard.capture_engine, v_count
                        )
                    };
                    let tip = format!("LAN Screen Share • {}", status);
                    (
                        false,
                        guard.lang.clone(),
                        guard.streaming,
                        guard.paused,
                        status,
                        tip,
                        guard.window_hidden,
                    )
                }
            };

            if exiting {
                hub.mark_stopped();
                audio_hub.mark_stopped();
                if let Some(h) = server_handle.take() {
                    h.stop();
                }
                drop(tray_icon);
                break;
            }

            if lang != last_lang || streaming != last_streaming || paused != last_paused {
                let (s_lbl, st_lbl, p_lbl, e_lbl) = tray_labels(&lang, streaming, paused);
                show_item.set_text(s_lbl);
                stream_item.set_text(st_lbl);
                pause_item.set_text(p_lbl);
                exit_item.set_text(e_lbl);
                last_lang = lang;
                last_streaming = streaming;
                last_paused = paused;
            }

            if status_text != last_status {
                status_item.set_text(&status_text);
                last_status = status_text;
            }

            if tooltip_text != last_tooltip {
                if let Some(ref tray) = tray_icon {
                    let _ = tray.set_tooltip(Some(&tooltip_text));
                }
                last_tooltip = tooltip_text;
            }

            let ui_interval = if streaming {
                Duration::from_millis(500)
            } else {
                Duration::from_millis(1200)
            };
            if !window_hidden && last_ui_push.elapsed() >= ui_interval {
                last_ui_push = Instant::now();
                let _ = proxy.send_event(AppEvent::RefreshUi);
            }
        }
    });
}

fn spawn_capture_loop(store: Arc<Mutex<ShareStore>>, hub: Arc<FrameHub>) {
    thread::spawn(move || {
        let mut capturer = ScreenCapturer::new();
        let mut frames_in_window = 0u32;
        let mut bytes_in_window = 0u64;
        let mut stat_window_start = Instant::now();
        let mut was_blanked = false;

        loop {
            let (
                exiting,
                streaming,
                paused,
                blanked,
                source_kind,
                display,
                target_hwnd,
                res,
                fps,
                quality,
                cursor,
            ) = {
                let Ok(guard) = store.lock() else {
                    break;
                };
                (
                    guard.exiting,
                    guard.streaming,
                    guard.paused,
                    guard.blanked,
                    guard.settings.source_kind,
                    guard.active_display(),
                    guard.target_window_hwnd,
                    guard.settings.resolution,
                    guard.settings.target_fps.clamp(1, 60),
                    guard.settings.jpeg_quality.clamp(25, 95),
                    guard.settings.include_cursor,
                )
            };

            if exiting {
                break;
            }

            if !streaming {
                was_blanked = false;
                frames_in_window = 0;
                bytes_in_window = 0;
                stat_window_start = Instant::now();
                thread::sleep(Duration::from_millis(80));
                continue;
            }

            if blanked {
                if !was_blanked {
                    hub.publish_privacy();
                    was_blanked = true;
                }
                thread::sleep(Duration::from_millis(120));
                continue;
            }
            was_blanked = false;

            if paused {
                thread::sleep(Duration::from_millis(100));
                continue;
            }

            let frame_start = Instant::now();
            let frame_opt = match source_kind {
                SourceKind::Monitor => capturer.capture_monitor_jpeg(&display, res, quality, cursor),
                SourceKind::Window => capturer.capture_window_jpeg(target_hwnd, res, quality, cursor),
            };

            if let Some((jpeg, out_w, out_h, engine)) = frame_opt {
                let byte_len = jpeg.len() as u64;
                hub.publish_frame(jpeg, out_w, out_h);
                frames_in_window += 1;
                bytes_in_window += byte_len;

                let elapsed = stat_window_start.elapsed().as_secs_f64();
                if elapsed >= 0.85 {
                    let actual_fps = (frames_in_window as f64 / elapsed) as f32;
                    let avg_kb =
                        (bytes_in_window as f64 / frames_in_window.max(1) as f64 / 1024.0) as f32;
                    let mbps = ((bytes_in_window as f64 * 8.0) / elapsed / 1_000_000.0) as f32;
                    if let Ok(mut guard) = store.lock() {
                        guard.actual_fps = (actual_fps * 10.0).round() / 10.0;
                        guard.frame_kb = (avg_kb * 10.0).round() / 10.0;
                        guard.bitrate_mbps = (mbps * 100.0).round() / 100.0;
                        guard.out_width = out_w;
                        guard.out_height = out_h;
                        guard.capture_engine = engine.to_string();
                    }
                    frames_in_window = 0;
                    bytes_in_window = 0;
                    stat_window_start = Instant::now();
                }
            } else if source_kind == SourceKind::Window {
                hub.publish_privacy();
                thread::sleep(Duration::from_millis(150));
            }

            let target_dur = Duration::from_secs_f64(1.0 / fps as f64);
            let spent = frame_start.elapsed();
            if spent < target_dur {
                thread::sleep(target_dur - spent);
            }
        }
    });
}

fn reconcile_server(
    store: &Arc<Mutex<ShareStore>>,
    hub: &Arc<FrameHub>,
    audio_hub: &Arc<AudioHub>,
    handle: &mut Option<StreamServerHandle>,
) {
    let (want_stream, want_port) = match store.lock() {
        Ok(guard) => (guard.streaming, guard.settings.port),
        Err(_) => return,
    };

    if !want_stream {
        if let Some(h) = handle.take() {
            hub.mark_stopped();
            audio_hub.mark_stopped();
            h.stop();
        }
        if let Ok(mut guard) = store.lock() {
            guard.viewers.clear();
            guard.server_error = None;
        }
        return;
    }

    let need_restart = match handle {
        Some(h) => h.port != want_port,
        None => true,
    };

    if need_restart {
        if let Some(h) = handle.take() {
            hub.mark_stopped();
            audio_hub.mark_stopped();
            h.stop();
            thread::sleep(Duration::from_millis(80));
        }
        match StreamServerHandle::start(
            want_port,
            Arc::clone(store),
            Arc::clone(hub),
            Arc::clone(audio_hub),
        ) {
            Ok(new_h) => {
                *handle = Some(new_h);
                if let Ok(mut guard) = store.lock() {
                    guard.server_error = None;
                }
            }
            Err(err) => {
                if let Ok(mut guard) = store.lock() {
                    guard.streaming = false;
                    guard.server_error = Some(err);
                }
            }
        }
    }
}

fn tray_labels(
    lang: &str,
    streaming: bool,
    paused: bool,
) -> (&'static str, &'static str, &'static str, &'static str) {
    if lang == "pl" {
        (
            "Pokaż okno",
            if streaming {
                "Zatrzymaj udostępnianie"
            } else {
                "Rozpocznij udostępnianie"
            },
            if paused {
                "Wznów klatki"
            } else {
                "Zamroź ekran (Pauza)"
            },
            "Zakończ",
        )
    } else {
        (
            "Show window",
            if streaming {
                "Stop sharing"
            } else {
                "Start sharing"
            },
            if paused {
                "Resume frames"
            } else {
                "Freeze screen (Pause)"
            },
            "Exit",
        )
    }
}
