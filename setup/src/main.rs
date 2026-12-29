//! Installer per pengguna, tanpa hak admin.  /S = senyap, /update = senyap dari auto update, /uninstall = hapus.
#![windows_subsystem = "windows"]
use std::{env, fs, os::windows::process::CommandExt, path::{Path, PathBuf}, process::Command, thread, time::Duration};
use windows::core::{w, Interface, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::Globalization::{GetUserDefaultUILanguage, GetUserPreferredUILanguages};
use windows::Win32::System::{Com::*, Registry::*};
use windows::Win32::UI::{Shell::*, WindowsAndMessaging::*};

use tao::{
    dpi::LogicalSize,
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    platform::windows::{IconExtWindows, WindowBuilderExtWindows},
    window::{Icon, WindowBuilder},
};
use wry::{WebContext, WebViewBuilder, WebViewBuilderExtWindows};

static APP: &[u8] = include_bytes!("../../dist/MadNotch.exe");
const RUN: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
#[cfg(not(feature = "devport"))]
mod target {
    use super::*;
    pub const KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\MadNotch");
    pub const NAME: PCWSTR = w!("MadNotch");
    pub const SETTINGS: PCWSTR = w!("Software\\MadNotch");
    pub const CLASS: PCWSTR = w!("MadNotchWindow");
    pub const DIR: &str = "MadNotch";
}
#[cfg(feature = "devport")]
mod target {
    use super::*;
    pub const KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\MadNotchTest");
    pub const NAME: PCWSTR = w!("MadNotchTest");
    pub const SETTINGS: PCWSTR = w!("Software\\MadNotchTest");
    pub const CLASS: PCWSTR = w!("MadNotchTestWindow");
    pub const DIR: &str = "MadNotchTest";
}
use target::*;

enum Msg {
    Ipc(String),
    Js(String),
}
type Progress<'a> = &'a dyn Fn(u32, &str);

fn ask(t: &str, f: MESSAGEBOX_STYLE) -> bool {
    unsafe { MessageBoxW(None, &HSTRING::from(t), w!("MadNotch"), f) == IDYES }
}

fn close_app() {
    for _ in 0..30 {
        match unsafe { FindWindowW(CLASS, PCWSTR::null()) } {
            Ok(h) => unsafe {
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            Err(_) => break,
        }
        thread::sleep(Duration::from_millis(150));
    }
    thread::sleep(Duration::from_millis(400));
}

fn links() -> Vec<PathBuf> {
    [FOLDERID_Programs, FOLDERID_Desktop]
        .iter()
        .filter_map(|id| unsafe {
            let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
            let s = p.to_string().ok();
            CoTaskMemFree(Some(p.0 as _));
            Some(PathBuf::from(s?).join(format!("{DIR}.lnk")))
        })
        .collect()
}

fn shortcut(exe: &Path, lnk: &Path) -> Result<()> {
    unsafe {
        let s: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        s.SetPath(&HSTRING::from(exe))?;
        s.cast::<IPersistFile>()?.Save(&HSTRING::from(lnk), true)
    }
}

fn reg(key: PCWSTR, name: PCWSTR, v: &str) {
    let v = HSTRING::from(v);
    unsafe {
        let _ = RegSetKeyValueW(HKEY_CURRENT_USER, key, name, REG_SZ.0, Some(v.as_ptr() as _), (v.len() as u32 + 1) * 2);
    }
}

/// File exe bisa masih terkunci sesaat setelah aplikasinya ditutup.
fn swap(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut left = 20;
    loop {
        match fs::rename(from, to) {
            Err(_) if left > 0 => left -= 1,
            r => return r,
        }
        thread::sleep(Duration::from_millis(150));
    }
}

fn install(dir: &Path, desktop: bool, auto: bool, prog: Progress) -> std::io::Result<PathBuf> {
    prog(10, "Copying the app");
    fs::create_dir_all(dir)?;
    let (exe, un) = (dir.join("MadNotch.exe"), dir.join("Uninstall.exe"));
    let (exe_new, un_new) = (dir.join("MadNotch.new"), dir.join("Uninstall.new"));
    // Tulis lengkap dulu baru ditukar, supaya versi lama tetap utuh bila disk penuh.
    let copied = fs::write(&exe_new, APP).and_then(|_| fs::copy(env::current_exe()?, &un_new)).and_then(|_| {
        prog(35, "Closing MadNotch");
        close_app();
        swap(&exe_new, &exe)?;
        swap(&un_new, &un)
    });
    if let Err(e) = copied {
        let _ = fs::remove_file(&exe_new);
        let _ = fs::remove_file(&un_new);
        return Err(e);
    }
    prog(65, "Creating shortcuts");
    // links(): Start Menu lalu Desktop.
    for l in links().iter().take(if desktop { 2 } else { 1 }) {
        shortcut(&exe, l).map_err(std::io::Error::other)?;
    }
    prog(85, "Registering the app");
    reg(KEY, w!("DisplayName"), "MadNotch");
    reg(KEY, w!("DisplayVersion"), env!("CARGO_PKG_VERSION"));
    reg(KEY, w!("Publisher"), "MadNotch");
    reg(KEY, w!("DisplayIcon"), &exe.display().to_string());
    reg(KEY, w!("InstallLocation"), &dir.display().to_string());
    reg(KEY, w!("UninstallString"), &format!("\"{}\" /uninstall", un.display()));
    if auto {
        reg(RUN, NAME, &format!("\"{}\"", exe.display()));
    } else {
        unsafe {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME);
        }
    }
    prog(100, "Done");
    Ok(exe)
}

fn uninstall(dir: &Path, prog: Progress) -> std::io::Result<()> {
    prog(15, "Closing MadNotch");
    close_app();
    prog(50, "Removing the app");
    let exe = dir.join("MadNotch.exe");
    if exe.exists() {
        fs::remove_file(exe)?;
    }
    prog(80, "Removing shortcuts");
    for l in links() {
        let _ = fs::remove_file(l);
    }
    unsafe {
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, KEY);
        let _ = RegDeleteTreeW(HKEY_CURRENT_USER, SETTINGS);
        let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME);
    }
    prog(100, "Done");
    Ok(())
}

const LANGS: [&str; 6] = ["en", "id", "fa", "tr", "az", "ru"];

fn language_from_tag(tag: &str) -> Option<&'static str> {
    let primary = tag.split(['-', '_']).next()?.to_ascii_lowercase();
    LANGS.iter().copied().find(|language| *language == primary)
}

fn language_from_primary_lcid(lcid: u16) -> &'static str {
    match lcid & 0x03ff {
        0x0009 => "en",
        0x0021 => "id",
        0x0029 => "fa",
        0x001f | 0x004f => "tr",
        0x002c => "az",
        0x0019 => "ru",
        _ => "en",
    }
}

fn language() -> &'static str {
    let (mut b, mut n) = ([0u16; 8], 16u32);
    let ok = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, SETTINGS, w!("Lang"), RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as _), Some(&mut n)).is_ok()
    };
    let code = String::from_utf16_lossy(&b[..2]);
    LANGS.into_iter().find(|l| ok && *l == code).unwrap_or("en")
}

fn detect_system_language() -> &'static str {
    let mut count = 0u32;
    let mut chars = 0u32;
    // MUI_LANGUAGE_NAME = 0x8. The result is a MULTI_SZ list of language tags.
    let _ = unsafe { GetUserPreferredUILanguages(0x8, &mut count, None, &mut chars) };
    if chars > 1 {
        let mut buffer = vec![0u16; chars as usize];
        if unsafe {
            GetUserPreferredUILanguages(
                0x8,
                &mut count,
                Some(windows::core::PWSTR(buffer.as_mut_ptr())),
                &mut chars,
            )
        }
        .is_ok()
        {
            for tag in buffer.split(|ch| *ch == 0).filter(|tag| !tag.is_empty()) {
                let tag = String::from_utf16_lossy(tag);
                if let Some(language) = language_from_tag(&tag) {
                    return language;
                }
            }
        }
    }
    language_from_primary_lcid(unsafe { GetUserDefaultUILanguage() })
}

#[cfg(test)]
mod language_tests {
    use super::{language_from_primary_lcid, language_from_tag};

    #[test]
    fn maps_supported_windows_ui_languages() {
        assert_eq!(language_from_tag("ru-RU"), Some("ru"));
        assert_eq!(language_from_tag("en-US"), Some("en"));
        assert_eq!(language_from_tag("az-Latn-AZ"), Some("az"));
        assert_eq!(language_from_primary_lcid(0x0419), "ru");
        assert_eq!(language_from_primary_lcid(0x0409), "en");
    }

    #[test]
    fn unsupported_language_falls_back_to_english_not_russian() {
        assert_eq!(language_from_tag("de-DE"), None);
        assert_eq!(language_from_primary_lcid(0x0407), "en");
    }
}

fn autostart() -> bool {
    unsafe { RegGetValueW(HKEY_CURRENT_USER, RUN, NAME, RRF_RT_REG_SZ, None, None, None).is_ok() }
}

/// Uninstall.exe sedang berjalan, jadi dihapus sesaat setelah keluar; rmdir hanya menghapus folder kosong.
fn remove_self(dir: &Path) {
    let d = dir.display();
    let _ = Command::new("cmd")
        .raw_arg(format!("/c ping -n 3 127.0.0.1 >nul & del /q \"{d}\\Uninstall.exe\" & rmdir \"{d}\""))
        .current_dir(env::temp_dir())
        .creation_flags(0x0800_0000)
        .spawn();
}

fn main() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let args: Vec<String> = env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a.eq_ignore_ascii_case(f));
    let Some(base) = env::var_os("LOCALAPPDATA") else { return };
    let dir = PathBuf::from(base).join("Programs").join(DIR);
    let un = has("/uninstall");
    if !has("/S") {
        return ui(dir, un);
    }
    let ok = if un {
        let r = uninstall(&dir, &|_, _| {}).is_ok();
        remove_self(&dir);
        r
    } else {
        // Pembaruan mempertahankan pilihan lama: shortcut Desktop yang sudah dihapus tidak dibuat lagi.
        let update = has("/update");
        let desktop = !update || links().get(1).is_some_and(|l| l.exists());
        let ok = install(&dir, desktop, autostart(), &|_, _| {}).is_ok();
        if update {
            let _ = Command::new(dir.join("MadNotch.exe")).arg("--retry=0").current_dir(&dir).spawn();
        }
        ok
    };
    std::process::exit(!ok as i32);
}

fn ui(dir: PathBuf, un: bool) {
    let event_loop = EventLoopBuilder::<Msg>::with_user_event().build();
    let selected_language = if un {
        language()
    } else if dir.join("MadNotch.exe").exists() {
        language()
    } else {
        detect_system_language()
    };
    let size = LogicalSize::new(420.0, 330.0);
    let window = WindowBuilder::new()
        .with_title("MadNotch Setup")
        .with_inner_size(size)
        .with_decorations(false)
        .with_transparent(true)
        .with_undecorated_shadow(false)
        .with_resizable(false)
        .with_visible(false)
        .with_window_icon(Icon::from_resource(1, None).ok())
        .build(&event_loop)
        .expect("window");
    if let Some(m) = window.primary_monitor() {
        let (p, s, w) = (m.position(), m.size(), window.outer_size());
        window.set_outer_position(tao::dpi::PhysicalPosition::new(
            p.x + (s.width as i32 - w.width as i32) / 2,
            p.y + (s.height as i32 - w.height as i32) / 2,
        ));
    }
    let info = format!(
        "window.INFO={{un:{un},old:{},auto:{},lang:'{}',ver:'{}'}}",
        dir.join("MadNotch.exe").exists(), autostart(), selected_language, env!("CARGO_PKG_VERSION")
    );
    let tmp = env::temp_dir().join(format!("MadNotch-Setup-{}", std::process::id()));
    let mut ctx = WebContext::new(Some(tmp.clone()));
    let proxy = event_loop.create_proxy();
    let ipc = event_loop.create_proxy();
    let builder = WebViewBuilder::new_with_web_context(&mut ctx);
    #[cfg(feature = "devport")]
    let builder = builder.with_additional_browser_args("--remote-debugging-port=9334");
    let webview = builder
        .with_transparent(true)
        .with_initialization_script(&info)
        .with_html(include_str!("../ui.html"))
        .with_ipc_handler(move |r| {
            let _ = ipc.send_event(Msg::Ipc(r.into_body()));
        })
        .build(&window);
    let webview = match webview {
        Ok(w) => w,
        Err(_) => {
            ask("MadNotch needs the Microsoft Edge WebView2 Runtime. Install it from the Microsoft website, then try again.", MB_OK | MB_ICONERROR);
            return;
        }
    };

    let mut removed = false;
    event_loop.run(move |event, _, flow| {
        *flow = ControlFlow::Wait;
        let _ = &ctx;
        let mut quit = false;
        match event {
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => quit = true,
            Event::UserEvent(Msg::Js(s)) => {
                removed |= un && s == "done()";
                let _ = webview.evaluate_script(&s);
            }
            Event::UserEvent(Msg::Ipc(c)) => match c.as_str() {
                "ready" => {
                    window.set_visible(true);
                    window.set_focus();
                }
                "drag" => {
                    let _ = window.drag_window();
                }
                "quit" => quit = true,
                "open" => {
                    let _ = Command::new(dir.join("MadNotch.exe")).current_dir(&dir).spawn();
                    quit = true;
                }
                c if c.starts_with("go") => {
                    let lang = LANGS.into_iter().find(|l| c.ends_with(l)).unwrap_or("en");
                    let (desktop, auto) = (c.get(3..4) == Some("1"), c.get(5..6) == Some("1"));
                    let (dir, proxy) = (dir.clone(), proxy.clone());
                    thread::spawn(move || {
                        unsafe {
                            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                        }
                        let js = |s: String| {
                            let _ = proxy.send_event(Msg::Js(s));
                        };
                        let prog = |p: u32, t: &str| {
                            js(format!("prog({p},{t:?})"));
                            // Jeda singkat supaya tiap langkah terbaca.
                            thread::sleep(Duration::from_millis(280));
                        };
                        let res = if un {
                            uninstall(&dir, &prog)
                        } else {
                            install(&dir, desktop, auto, &prog).and_then(|exe| {
                                reg(SETTINGS, w!("Lang"), lang);
                                // Start the newly installed app immediately so the island
                                // is available as soon as the installer finishes.
                                Command::new(&exe)
                                    .current_dir(&dir)
                                    .spawn()
                                    .map(|_| ())
                            })
                        };
                        js(match res {
                            Ok(()) => "done()".into(),
                            Err(e) => format!("fail({:?})", e.to_string()),
                        });
                    });
                }
                _ => {}
            },
            _ => {}
        }
        if quit {
            if removed {
                remove_self(&dir);
            }
            // Hapus data sementara WebView2 milik installer ini setelah prosesnya tutup.
            let _ = Command::new("cmd")
                .raw_arg(format!("/c ping -n 4 127.0.0.1 >nul & rmdir /s /q \"{}\"", tmp.display()))
                .current_dir(env::temp_dir())
                .creation_flags(0x0800_0000)
                .spawn();
            *flow = ControlFlow::Exit;
        }
    });
}
