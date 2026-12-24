<div align="center">

# MadNotch

**موسیقی، متن آهنگ، زنگ و هوا در بالای صفحه‌ی ویندوز**

Müzik, sözler, alarm ve hava durumu ekranınızın üstünde

[![Download](https://img.shields.io/badge/دانلود_برای_ویندوز-Download-6c5ce7?style=for-the-badge&logo=windows)](https://github.com/Vahid2585/MadNotch-Source-Persian/releases/latest/download/MadNotch-Setup.exe)

Windows 10/11 (64-bit) | فارسی | Türkçe | Azərbaycanca

<img src="images/screenshots/fa-player.png" width="600" alt="پخش‌کننده به فارسی">

| هوا | تنظیمات |
|:---:|:---:|
| <img src="images/screenshots/fa-weather.png" width="400"> | <img src="images/screenshots/fa-settings.png" width="400"> |

## Türkçe

<img src="images/screenshots/tr-player.png" width="600" alt="Türkçe oynatıcı">

| Hava | Ayarlar |
|:---:|:---:|
| <img src="images/screenshots/tr-weather.png" width="400"> | <img src="images/screenshots/tr-settings.png" width="400"> |

</div>

---

<h1 align="center">MadNotch</h1>

<p align="center"><b>Source code of MadNotch — an iPhone-style notch for Windows 10 and 11, built in Rust.</b></p>

<p align="center">
  <a href="https://github.com/madriztra/MadNotch/releases/latest"><b>Download</b></a>
  &nbsp;·&nbsp; <a href="https://github.com/madriztra/MadNotch">Releases &amp; issues</a>
  &nbsp;·&nbsp; <a href="#contributing">Contributing</a>
</p>

MadNotch is a free, floating notch that sits at the top of your screen, like the one on an iPhone. It shows what's playing (with synced lyrics and music controls), alarms, a clock, and the weather. The app is native Rust; the notch itself is drawn with WebView2 (via [wry](https://github.com/tauri-apps/wry)), which Windows 10 and 11 already include.

This repository holds the full source. Releases, the download, and the issue tracker live in the [madriztra/MadNotch](https://github.com/madriztra/MadNotch) repository.

## Build

You need [Rust](https://rustup.rs/) with the MSVC toolchain on 64-bit Windows.

```powershell
.\build.ps1
```

This writes `MadNotch.exe` and `MadNotch-Setup.exe` to `dist\`. To build just the app binary:

```powershell
cargo build --release -p madnotch
```

## Project layout

| Path | What it is |
| --- | --- |
| `src/main.rs` | The notch window, panels, and app logic |
| `src/media.rs` | Now playing — reads and controls the current song through the Windows media session (Spotify, browser players, and more) |
| `src/tray.rs` | The system-tray icon: open the panel, show/hide, settings, language, quit |
| `ui/index.html` | The notch interface (HTML/CSS/JS rendered in WebView2) |
| `setup/` | The installer and uninstaller (one self-drawn exe that embeds the app) |
| `assets/` | Icon and build helper |

The interface is available in Indonesian and English.

## Contributing

Contributions are welcome — bug fixes, features, translations, and documentation.

1. Open an [issue](https://github.com/madriztra/MadNotch/issues) first for anything larger than a small fix, so we can agree on the approach.
2. Fork, create a branch, and make your change. Keep it focused.
3. Build with `.\build.ps1` and make sure the app runs.
4. Open a pull request describing what changed and why.

Please keep the code style consistent with what is already there. By contributing you agree that your contribution is licensed under the project's MIT license.

## License

[MIT](LICENSE) © 2026 madriztra.

MadNotch draws its interface with Microsoft WebView2, which is made by Microsoft and governed by Microsoft's own terms.
