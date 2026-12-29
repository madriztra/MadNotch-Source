#![windows_subsystem = "windows"]
mod media;
mod system_monitor;
mod tray;
mod update;

use serde_json::Value;
use std::borrow::Cow;
use std::sync::atomic::Ordering::Relaxed;
use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    platform::windows::{WindowBuilderExtWindows, WindowExtWindows},
    window::WindowBuilder,
};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::System::{Registry::*, Threading::CreateMutexW};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use wry::{http::Response, PermissionKind, PermissionResponse, WebContext, WebViewBuilder, WebViewBuilderExtWindows};

pub enum Msg {
    Ipc(String),
    Js(String),
    Tray(u32),
    Update(std::path::PathBuf, String),
    SystemMonitor(Value),
}

const RUN: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

/// Versi tes memakai identitas sendiri supaya bisa jalan di samping yang terpasang.
pub const ID: &str = if cfg!(feature = "devport") { "MadNotchTest" } else { "MadNotch" };

/// Bahasa disimpan di registry supaya installer dan aplikasi memakai pilihan yang sama.
fn settings_key() -> HSTRING {
    HSTRING::from(format!("Software\\{ID}"))
}

fn language() -> usize {
    let (mut b, mut n) = ([0u16; 8], 16u32);
    let ok = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, &settings_key(), w!("Lang"), RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as _), Some(&mut n)).is_ok()
    };
    if !ok {
        return 0;
    }
    let code = String::from_utf16_lossy(&b[..2]);
    tray::LANGS.iter().position(|l| *l == code).unwrap_or(0)
}

fn set_language(code: &str) {
    let i = tray::LANGS.iter().position(|l| *l == code).unwrap_or(0);
    let v = HSTRING::from(tray::LANGS[i]);
    unsafe {
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, &settings_key(), w!("Lang"), REG_SZ.0, Some(v.as_ptr() as _), 6);
    }
    tray::LANG.store(i, Relaxed);
}

/// Menekan tombol volume Windows, jadi berlaku untuk semua pemutar.
fn volume(steps: i32) {
    let key = if steps > 0 { VK_VOLUME_UP } else { VK_VOLUME_DOWN };
    for _ in 0..steps.unsigned_abs().min(10) {
        unsafe {
            keybd_event(key.0 as u8, 0, KEYBD_EVENT_FLAGS(0), 0);
            keybd_event(key.0 as u8, 0, KEYEVENTF_KEYUP, 0);
        }
    }
}

fn autostart() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, w!("MadNotch"), RRF_RT_REG_SZ, None, None, None).is_ok() }
}

fn set_autostart(on: bool) {
    unsafe {
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            let v = HSTRING::from(format!("\"{}\"", exe.display()));
            let _ = RegSetKeyValueW(HKEY_CURRENT_USER, RUN, w!("MadNotch"), REG_SZ.0,
                Some(v.as_ptr() as _), (v.len() as u32 + 1) * 2);
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, w!("MadNotch"));
        }
    }
}

fn reveal(hwnd: HWND, on: bool) {
    tray::HIDDEN.store(!on, Relaxed);
    unsafe {
        let _ = ShowWindow(hwnd, if on { SW_SHOWNOACTIVATE } else { SW_HIDE });
    }
}

fn main() {
    // --retry=N: dibuka lagi setelah update atau setelah WebView2 gagal, jadi tunggu instance lama selesai.
    let retry = std::env::args().find_map(|a| a.strip_prefix("--retry=")?.parse::<u32>().ok());
    // Satu instance saja.
    let mut waits = if retry.is_some() { 50 } else { 0 };
    let _mutex = loop {
        let m = unsafe { CreateMutexW(None, true, &HSTRING::from(format!("{ID}.SingleInstance"))) };
        if unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
            break m;
        }
        if waits == 0 {
            return;
        }
        waits -= 1;
        if let Ok(h) = m {
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(h) };
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    };

    let event_loop = EventLoopBuilder::<Msg>::with_user_event().build();
    let window = WindowBuilder::new()
        .with_title("MadNotch")
        .with_window_classname(format!("{ID}Window"))
        .with_inner_size(LogicalSize::new(440.0, 62.0))
        .with_decorations(false)
        .with_transparent(true)
        .with_undecorated_shadow(false)
        .with_resizable(false)
        .with_always_on_top(true)
        .with_skip_taskbar(true)
        .with_focused(false)
        .with_visible(false)
        .build(&event_loop)
        .expect("window");
    let hwnd = HWND(window.hwnd() as _);
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_TOOLWINDOW.0 as isize);
    }

    tray::LANG.store(language(), Relaxed);
    tray::start(event_loop.create_proxy());
    let (art, cmd) = media::start(event_loop.create_proxy(), window.hwnd() as isize);
    let data = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(ID);
    update::start(event_loop.create_proxy(), data.join("update"));
    system_monitor::start(event_loop.create_proxy());
    let mut pending = None;
    let mut ctx = WebContext::new(Some(data));
    let proxy = event_loop.create_proxy();
    let builder = WebViewBuilder::new_with_web_context(&mut ctx);
    #[cfg(feature = "devport")]
    let builder = builder.with_additional_browser_args("--remote-debugging-port=9333 --autoplay-policy=no-user-gesture-required");
    let built = builder
        .with_transparent(true)
        .with_initialization_script(&format!("window.AUTO={};window.VER='{}';window.LANG0='{}'", autostart(), env!("CARGO_PKG_VERSION"), tray::LANGS[language()]))
        .with_https_scheme(true)
        .with_custom_protocol("madnotch".into(), move |_, req| {
            let (mime, body): (&str, Vec<u8>) = if req.uri().path().starts_with("/art") {
                ("image/png", art.lock().unwrap().clone())
            } else {
                ("text/html; charset=utf-8", include_bytes!("../ui/index.html").to_vec())
            };
            Response::builder()
                .header("Content-Type", mime)
                .header("Cache-Control", "no-store")
                .body(Cow::Owned(body))
                .unwrap()
        })
        .with_permission_handler(|k| match k {
            PermissionKind::Geolocation => PermissionResponse::Allow,
            _ => PermissionResponse::Default,
        })
        .with_ipc_handler(move |r| {
            let _ = proxy.send_event(Msg::Ipc(r.into_body()));
        })
        .with_url("madnotch://localhost/")
        .build(&window);
    let webview = match built {
        Ok(w) => w,
        // Proses WebView2 sebelumnya bisa masih menutup dan mengunci folder data.
        Err(e) => {
            let n = retry.unwrap_or(0);
            tray::remove();
            if n >= 10 {
                panic!("WebView2 is not available: {e:?}");
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe).arg(format!("--retry={}", n + 1)).spawn();
            }
            return;
        }
    };

    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        let _ = &ctx;
        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                tray::remove();
                *flow = ControlFlow::Exit;
            }
            Event::UserEvent(Msg::Tray(id)) => {
                let js = |s: &str| {
                    let _ = webview.evaluate_script(s);
                };
                match id {
                    tray::OPEN | tray::CUSTOMIZE => {
                        reveal(hwnd, true);
                        js(if id == tray::OPEN { "openFrom('play')" } else { "openFrom('set')" });
                    }
                    tray::TOGGLE => reveal(hwnd, tray::HIDDEN.load(Relaxed)),
                    tray::QUIT => {
                        tray::remove();
                        *flow = ControlFlow::Exit;
                    }
                    i if i >= tray::LANG_BASE && ((i - tray::LANG_BASE) as usize) < tray::LANGS.len() => {
                        js(&format!("setLang('{}')", tray::LANGS[(i - tray::LANG_BASE) as usize]));
                    }
                    _ => {}
                }
            }
            // UI yang menentukan saatnya: tidak saat panel dibuka, alarm bunyi, atau file lagu diputar.
            Event::UserEvent(Msg::Update(exe, tag)) => {
                pending = Some((exe, tag));
                let _ = webview.evaluate_script("window.updateReady&&updateReady()");
            }
            Event::UserEvent(Msg::SystemMonitor(snapshot)) => {
                let _ = webview.evaluate_script(&format!("window.systemMonitorUpdate&&window.systemMonitorUpdate({snapshot})"));
            }
            Event::UserEvent(Msg::Js(s)) => {
                let _ = webview.evaluate_script(&s);
            }
            Event::UserEvent(Msg::Ipc(s)) => {
                let Ok(v) = serde_json::from_str::<Value>(&s) else { return };
                let n = |k: &str| v[k].as_f64().unwrap_or(0.0);
                match v["c"].as_str().unwrap_or("") {
                    "rect" => {
                        let Some(m) = window.primary_monitor() else { return };
                        let (sf, p, sz) = (m.scale_factor(), m.position(), m.size());
                        let (w, h) = ((n("w") * sf).round() as i32, (n("h") * sf).round() as i32);
                        let max = (sz.width as i32 - w).max(0);
                        let x = ((sz.width as i32 - w) / 2 + (n("x") * sf) as i32).clamp(0, max);
                        let y = (n("y") * sf) as i32;
                        unsafe {
                            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), p.x + x, p.y + y, w, h,
                                if tray::HIDDEN.load(Relaxed) { SWP_NOACTIVATE } else { SWP_NOACTIVATE | SWP_SHOWWINDOW });
                        }
                    }
                    "auto" => set_autostart(v["on"].as_bool().unwrap_or(false)),
                    "lang" => set_language(v["v"].as_str().unwrap_or("en")),
                    "vol" => volume(n("t") as i32),
                    "updates" => update::ENABLED.store(v["on"].as_bool().unwrap_or(false), Relaxed),
                    "systemMonitor" => system_monitor::configure(
                        v["on"].as_bool().unwrap_or(false),
                        v["interval"].as_u64().unwrap_or(1000),
                    ),
                    "systemMonitorNetwork" => {
                        if let Some(selection) = v["selection"].as_str() {
                            system_monitor::select_network(selection);
                        }
                    }
                    "update" => {
                        if let Some((exe, tag)) = pending.take() {
                            update::install(&exe, &tag);
                        }
                    }
                    "show" => reveal(hwnd, true),
                    "quit" => {
                        tray::remove();
                        *flow = ControlFlow::Exit;
                    }
                    c => {
                        let _ = cmd.send((c.to_string(), n("t")));
                    }
                }
            }
            _ => {}
        }
    });
}
