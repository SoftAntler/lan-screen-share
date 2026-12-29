<div align="center">
  <img src="assets/icon.png" width="96" height="96" alt="LAN Screen Share Icon" />
  <h1>LAN Screen Share</h1>
  <p><strong>Lightweight, zero-dependency Windows LAN screen &amp; audio sharing app written in Rust.</strong></p>
  <p>Hardware-accelerated DXGI Desktop Duplication up to 60 FPS, specific window capture, WASAPI system audio streaming, legacy Smart TV mode, QR code, PIN lock, viewer kick/block controls, and 1-click Windows Firewall setup — all in a single tiny <code>.exe</code>.</p>

  <p>
    <a href="https://softantler.github.io/lan-screen-share/"><img src="https://img.shields.io/badge/website-GitHub%20Pages-38bdf8?style=flat-square" alt="Website" /></a>
    <a href="https://github.com/SoftAntler/lan-screen-share/releases"><img src="https://img.shields.io/github/v/release/SoftAntler/lan-screen-share?style=flat-square&color=0ea5e9" alt="Release" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-10b981?style=flat-square" alt="MIT License" /></a>
    <img src="https://img.shields.io/badge/platform-Windows%2010%2F11-1e293b?style=flat-square" alt="Windows" />
    <img src="https://img.shields.io/badge/language-Rust-f97316?style=flat-square" alt="Rust" />
  </p>

  <br />
  <img src="assets/preview.png" width="760" alt="LAN Screen Share UI Preview" />
</div>

---

## Features / Funkcje

- **Hardware-Accelerated DXGI Desktop Duplication (up to 60 FPS)**:
  - Uses native Windows DXGI 1.2 Desktop Duplication with seamless automatic fallback to GDI for low CPU usage and smooth 30–60 FPS streaming over local HTTP (zero browser HTTPS headaches).
  - **Multi-Monitor & Specific Window Capture**: Switch live between any monitor, **All Monitors**, or a single application window (`PrintWindow`) without disconnecting viewers.
- **WASAPI Loopback System Audio (`/audio.pcm` & `/audio.wav`)**:
  - Stream live PC audio alongside video to any phone or laptop browser with a single click (`Audio: ON` powered by low-latency Web Audio API), or open `/audio.wav` directly in VLC.
- **Universal Compatibility (Phones, Laptops & Legacy Smart TVs)**:
  - **Modern Web Viewer (`/`)**: Low-latency MJPEG stream with live Audio toggle, Fullscreen, Fit / Fill zoom, one-click Snapshot download, and live resolution/FPS/engine HUD.
  - **Legacy Smart TV Mode (`/tv`)**: Pure CSS2 + ES5 viewer built for older Samsung/LG/Android TV browsers, with instant fallback to **Snapshot Polling** if a TV browser doesn't support multipart MJPEG.
- **Security, Viewer Control & Windows Firewall**:
  - Instant scannable **QR Code** + optional 4–8 character **PIN Protection** (auto-embedded in QR).
  - **Connected Viewers** table with instant **Disconnect** and **Block / Unblock IP** controls plus optional Windows tray notifications whenever a new device connects.
  - **1-Click Windows Firewall Rule** in Settings (adds or removes the inbound TCP port rule cleanly via UAC).
- **Live Controls & System Tray**:
  - Adjust Resolution (`Native`, `1080p`, `720p`, `540p`), FPS (`10`–`60`), JPEG Quality (`50%`, `72%`, `85%`), Cursor overlay, and System Audio on the fly, plus Freeze (Pause), Blank Screen (Privacy), Autostart (`--minimized`), and **PL / EN** interface.

## Download / Pobieranie

Download the latest `lan-screen-share.exe` and `SHA256SUMS.txt` from the [Releases](https://github.com/SoftAntler/lan-screen-share/releases) page.

Verify the checksum in PowerShell:

```powershell
Get-FileHash .\lan-screen-share.exe -Algorithm SHA256
```

## Build from Source / Budowanie ze źródeł

Requirements: [Rust](https://rustup.rs/) (`stable-x86_64-pc-windows-msvc`).

```powershell
cargo test --locked
cargo build --release --locked
```

## Code Signing / Podpisywanie certyfikatem

```powershell
.\scripts\sign.ps1
```

For automated trusted signing in GitHub Actions, configure repository secrets `SIGNING_CERT_BASE64` and `SIGNING_CERT_PASSWORD`.

## License

Released under the [MIT License](LICENSE).
