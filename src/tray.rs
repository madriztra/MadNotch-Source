//! Ikon di system tray: buka panel, tampil/sembunyi, atur UI, bahasa, dan keluar.
use crate::{Msg, ID};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use tao::event_loop::EventLoopProxy;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::{Shell::*, WindowsAndMessaging::*};

pub const OPEN: u32 = 1;
pub const TOGGLE: u32 = 2;
pub const CUSTOMIZE: u32 = 3;
pub const QUIT: u32 = 6;
/// ID menu bahasa = LANG_BASE + indeks di LANGS.
pub const LANG_BASE: u32 = 100;
pub const LANGS: [&str; 5] = ["en", "id", "fa", "tr", "az"];
const NAMES: [&str; 5] = ["English", "Bahasa Indonesia", "فارسی", "Türkçe", "Azərbaycanca"];

pub static LANG: AtomicUsize = AtomicUsize::new(0);
pub static HIDDEN: AtomicBool = AtomicBool::new(false);
static HWND_TRAY: AtomicIsize = AtomicIsize::new(0);
static PROXY: OnceLock<Mutex<EventLoopProxy<Msg>>> = OnceLock::new();
static TASKBAR: OnceLock<u32> = OnceLock::new();
const CALLBACK: u32 = WM_APP + 1;

fn data(h: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: h, uID: 1, ..Default::default() }
}

unsafe fn add(h: HWND) {
    let mut d = data(h);
    d.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
    d.uCallbackMessage = CALLBACK;
    if let Ok(m) = GetModuleHandleW(None) {
        d.hIcon = LoadIconW(Some(m.into()), PCWSTR(1 as _)).unwrap_or_default();
    }
    for (a, b) in d.szTip.iter_mut().zip("MadNotch".encode_utf16()) {
        *a = b;
    }
    let _ = Shell_NotifyIconW(NIM_ADD, &d);
}

fn send(id: u32) {
    if let Some(p) = PROXY.get() {
        let _ = p.lock().unwrap().send_event(Msg::Tray(id));
    }
}

unsafe fn menu(h: HWND) {
    let cur = LANG.load(Relaxed).min(LANGS.len() - 1);
    // Urutan teks: en, id, fa, tr, az.
    let t = |s: [&str; 5]| HSTRING::from(s[cur]);
    let (Ok(m), Ok(lang)) = (CreatePopupMenu(), CreatePopupMenu()) else { return };
    let check = |on: bool| if on { MF_STRING | MF_CHECKED } else { MF_STRING };
    for (i, name) in NAMES.iter().enumerate() {
        let _ = AppendMenuW(lang, check(i == cur), LANG_BASE as usize + i, &HSTRING::from(*name));
    }
    let _ = AppendMenuW(m, MF_STRING, OPEN as usize, &t(["Open panel", "Buka panel", "باز کردن پنل", "Paneli aç", "Paneli aç"]));
    let toggle = if HIDDEN.load(Relaxed) {
        t(["Show notch", "Tampilkan notch", "نمایش ناچ", "Çentiği göster", "Çentiyi göstər"])
    } else {
        t(["Hide notch", "Sembunyikan notch", "پنهان کردن ناچ", "Çentiği gizle", "Çentiyi gizlət"])
    };
    let _ = AppendMenuW(m, MF_STRING, TOGGLE as usize, &toggle);
    let _ = AppendMenuW(m, MF_STRING, CUSTOMIZE as usize, &t(["Customize", "Atur UI", "تنظیمات", "Ayarlar", "Ayarlar"]));
    let _ = AppendMenuW(m, MF_POPUP, lang.0 as usize, &t(["Language", "Bahasa", "زبان", "Dil", "Dil"]));
    let _ = AppendMenuW(m, MF_SEPARATOR, 0, None);
    let _ = AppendMenuW(m, MF_STRING, QUIT as usize, &t(["Quit MadNotch", "Matikan MadNotch", "خروج از MadNotch", "MadNotch'tan çık", "MadNotch-dan çıx"]));
    let mut p = POINT::default();
    let _ = GetCursorPos(&mut p);
    // Tanpa ini menu tidak menutup saat pengguna klik di luar.
    let _ = SetForegroundWindow(h);
    let c = TrackPopupMenu(m, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, p.x, p.y, None, h, None);
    let _ = DestroyMenu(m);
    if c.0 > 0 {
        send(c.0 as u32);
    }
}

unsafe extern "system" fn wndproc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        CALLBACK => {
            match lp.0 as u32 {
                WM_LBUTTONUP => send(OPEN),
                WM_RBUTTONUP => menu(h),
                _ => {}
            }
            LRESULT(0)
        }
        // Explorer dimulai ulang: pasang ikon lagi.
        m if Some(&m) == TASKBAR.get() => {
            add(h);
            LRESULT(0)
        }
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

pub fn start(proxy: EventLoopProxy<Msg>) {
    let _ = PROXY.set(Mutex::new(proxy));
    std::thread::spawn(|| unsafe {
        let _ = TASKBAR.set(RegisterWindowMessageW(w!("TaskbarCreated")));
        let class = HSTRING::from(format!("{ID}Tray"));
        let inst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst.into(), lpszClassName: PCWSTR(class.as_ptr()), ..Default::default() };
        RegisterClassW(&wc);
        let Ok(h) = CreateWindowExW(WS_EX_TOOLWINDOW, &class, w!("MadNotch"), WS_POPUP, 0, 0, 0, 0, None, None, Some(inst.into()), None) else { return };
        HWND_TRAY.store(h.0 as isize, Relaxed);
        add(h);
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    });
}

pub fn remove() {
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &data(HWND(HWND_TRAY.load(Relaxed) as _)));
    }
}
