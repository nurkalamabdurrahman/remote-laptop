# REMOTE.LAPTOP (v1.8.4)

Aplikasi kendali jarak jauh laptop Windows dari browser HP tanpa perlu instal aplikasi mobile. Dikemas sebagai satu binary Rust ringan (`~6.1 MB`) dengan antarmuka web TypeScript tertanam (`rust-embed`).

---

## Fitur Utama

- **Video Low-Latency:** Zero-copy DXGI + Media Foundation H.264 melalui WebRTC (`str0m`) dengan fallback WebSocket otomatis, 4 preset kualitas (`Ultra Eco`, `Hemat`, `Normal`, `HD`), dan filter ketajaman WebGL2.
- **Audio 2-Arah & Background Play:** Streaming suara laptop (WASAPI Loopback → Opus 48 kHz) ke browser HP, pilihan perangkat output speaker laptop, serta opsi bisukan speaker laptop.
- **Kontrol Lengkap:** Mode `Split` (layar + trackpad), `Pad` (trackpad penuh hemat data), dan `Layar Penuh` (Direct Touch ala HP atau kursor, pinch-to-zoom & pan, tombol shortcut media/tab).
- **Produktivitas:** Keyboard virtual (dukungan Gboard & tombol modifikasi `Ctrl`/`Alt`/`Win`), Clipboard 2 arah, dan **File Drop** streaming hingga 100 MB (`%USERPROFILE%\Downloads\RemoteLaptop`).
- **Jaringan & Keamanan:** Pure LAN/Hotspot lokal (TCP `8080`/`8443` + UDP `8081`), **USB Kabel (`<1 ms`)** via USB Tethering/RNDIS, serta akses internet via Tailscale VPN. Dilengkapi PIN 6 digit persisten, kunci sesi tunggal (1 HP aktif di semua endpoint), persetujuan Auto/Manual Gate ketat, proteksi CSRF admin localhost (`X-Host-Csrf` + validasi `Origin`), cookie sesi `HttpOnly`, security headers (`nosniff`, `DENY`, `no-referrer`), anti-spoofing `device_id`, dan rate-limit brute-force PIN.

---

## Cara Pakai (Quick Start)

### Opsi 1 — Installer Windows (Direkomendasikan)
1. Jalankan **`RemoteLaptop-Setup-1.8.4.exe`** (hasil dari `build-installer.bat` atau GitHub Releases) → *Next → Finish*.
   - Installer otomatis memasang aplikasi ke `Program Files\RemoteLaptop`, membuat shortcut **Start Menu / Desktop**, dan mengatur **Windows Firewall (TCP 8080/8443 + UDP 8081)** sekali saja saat instalasi.
   - Data konfigurasi, perangkat tersimpan, dan log disimpan di `%LOCALAPPDATA%\RemoteLaptop` (tambahkan file `.portable` di sebelah `.exe` jika ingin mode portabel).
2. Buka **REMOTE.LAPTOP** dari Start Menu atau Desktop — aplikasi berjalan halus di **System Tray** tanpa jendela CMD hitam, dan **Host Console** terbuka otomatis di `http://127.0.0.1:8080/host`.

### Opsi 2 — Menjalankan dari Source Repo
- Klik dua kali `start-remote.bat`, lalu klik **Yes** pada UAC (mengizinkan Firewall LAN & menjalankan agen di System Tray).

### Menghubungkan & Mengoperasikan HP
1. **Hubungkan dari HP**
   - **Wi-Fi / Hotspot Lokal (LAN):** Pastikan HP dan laptop di jaringan yang sama → pilih tab **Wi-Fi Lokal** di Host Console → scan **QR Code** (atau buka URL & masukkan PIN 6 digit).
   - **USB Kabel (`<1 ms`):** Sambungkan HP ke laptop via kabel USB → aktifkan **Penambatan USB / USB Tethering** di HP → pilih tab **USB Kabel** di Host Console → scan **QR Code** atau buka URL.
   - **Beda Jaringan / Internet (Tailscale):** Aktifkan **Tailscale** di laptop (bisa langsung dari panel Host Console) dan di HP → pilih tab **Tailscale** → scan **QR Code** atau buka tautan.
2. **Operasikan dari Browser HP**
   - **Mode Tampilan:** Pilih `Split`, `Pad`, atau `Layar Penuh` (putar lanskap / tekan Layar Penuh untuk kontrol sentuh langsung).
   - **Kualitas & Suara:** Atur preset kualitas (`Ultra Eco` / `Hemat` / `Normal` / `HD`) di menu **Pengaturan**, dan arahkan suara ke HP lewat tombol **Suara**.
   - **Keyboard, Clipboard & File Drop:** Gunakan bilah bawah / menu cepat untuk mengetik, menyalin teks 2 arah, atau mengirim/mengunduh file.
3. **Menutup Aplikasi**
   - Klik kanan ikon **REMOTE.LAPTOP** di **System Tray** Windows → **Quit REMOTE.LAPTOP**.
   - Opsional: aktifkan **Start with Windows** dari System Tray atau Host Console agar berjalan diam-diam saat login.

---

## Struktur Proyek

| Path | Deskripsi |
| --- | --- |
| `host-agent/` | Server Rust (DXGI, H.264 MFT, WASAPI/Opus, WebRTC `str0m`, Axum, System Tray) |
| `web-client/` | Antarmuka web TypeScript + Vite (tertanam ke `host-agent/dist/`) |
| `installer/` | Skrip Inno Setup (`remote-laptop.iss`) untuk membuat `RemoteLaptop-Setup-1.8.4.exe` |
| `build-installer.bat` | Build rilis lengkap & paketkan menjadi installer Windows |
| `start-remote.bat` | Launcher dev/repo Host Server + setup Firewall LAN |
| `build-release.bat` | Script build frontend & binary rilis Rust |
| `tests/run-all-tests.ps1` | Rangkaian pengujian otomatis lengkap (TS + Rust unit + integrasi end-to-end) |

---

## Build & Pengujian (Developer)

Prasyarat: **Node.js 20+** dan **Rust toolchain** (target Windows GNU atau MSVC). Untuk membuat installer `.exe`, instal juga **Inno Setup 6** (`winget install JRSoftware.InnoSetup`).

Pada hasil `git clone` baru, `build-release.bat` otomatis menginstal dependensi `web-client` (`npm ci` / `npm install`) sebelum membangun frontend dan binary rilis Rust.

```powershell
# Build frontend & binary rilis (PowerShell / CMD)
.\build-release.bat

# Build installer Windows (menghasilkan dist\RemoteLaptop-Setup-1.8.4.exe)
.\build-installer.bat

# Atau dari Git Bash
./build-release.bat
# (alternatif: cmd //c build-release.bat)

# Jalankan semua rangkaian pengujian
powershell -ExecutionPolicy Bypass -File tests\run-all-tests.ps1
```

---

## Troubleshooting Singkat

- **HP tidak bisa membuka alamat LAN:** Pastikan `start-remote.bat` dijalankan dengan izin Administrator (**Yes** pada UAC) dan kedua perangkat berada di jaringan Wi-Fi/Hotspot yang sama. Periksa status Firewall di Host Console.
- **Video patah-patah di LAN:** Pastikan port **UDP 8081** terbuka di Windows Firewall agar koneksi memakai **WebRTC** (bukan mode cadangan WebSocket).
- **Suara tidak keluar di HP:** Ketuk layar sekali setelah mengaktifkan audio untuk membuka kebijakan autoplay browser mobile.
