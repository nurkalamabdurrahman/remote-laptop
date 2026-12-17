# Product Requirements Document (PRD): Remote Laptop

| Atribut | Detail |
| :--- | :--- |
| **Nama Produk** | Remote Laptop (`remote-laptop`) |
| **Versi Dokumen** | 1.0 |
| **Status** | Siap Implementasi (MVP) |
| **Platform Host** | Windows 10 / Windows 11 (x64) |
| **Platform Client** | Mobile Web Browser (Android Chrome / iOS Safari) |
| **Arsitektur Utama** | Hybrid Native Daemon (Rust) + Static Web Client (TypeScript/Vite) + P2P Mesh (Tailscale) |

---

## 1. Ringkasan Eksekutif & Tujuan Produk

### 1.1 Latar Belakang Masalah
Mengendalikan laptop Windows dari jarak jauh melalui ponsel pintar (*smartphone*) membutuhkan keseimbangan antara latensi rendah, efisiensi baterai/kuota data, dan keamanan jaringan. Pendekatan berbasis otomasi browser atau Node.js murni mengalami hambatan performa (*bottleneck*) saat menangkap layar secara *real-time*, sementara mengekspos port lokal ke internet publik melalui *tunnel* pihak ketiga (seperti Cloudflare Quick Tunnel) membuka permukaan serangan keamanan dan menambah jeda jaringan (*network hop*).

### 1.2 Solusi yang Diusulkan
Membangun aplikasi *remote control* mandiri dalam satu berkas eksekusi (*single-binary*) berbasis **Rust** di sisi host Windows yang melayani antarmuka web **TypeScript/Vite**. Koneksi antara ponsel dan laptop dijalankan secara privat melalui jaringan mesh terenkripsi **Tailscale (WireGuard P2P)** tanpa membuka port ke internet publik.

### 1.3 Target Metrik Keberhasilan (KPI)
* **Latensi Input (Mouse/Keyboard):** $< 30\text{ ms}$ pada jaringan lokal (LAN) dan $< 60\text{ ms}$ melalui jaringan seluler (4G/5G via Tailscale P2P).
* **Frame Rate Layar:** Stabil pada $24\text{–}30\text{ FPS}$ saat layar aktif bergerak, dan $0\text{ FPS}$ (hemat bandwidth) saat layar statis.
* **Jejak Memori Host:** Penggunaan RAM aplikasi host $< 60\text{ MB}$ saat idle dan $< 150\text{ MB}$ saat streaming aktif.
* **Ukuran Distribusi:** 1 berkas eksekusi (`remote-laptop.exe`) berukuran $< 20\text{ MB}$ tanpa dependensi runtime eksternal.

---

## 2. Ruang Lingkup Produk (Scope)

### 2.1 Fitur dalam Ruang Lingkup (In-Scope MVP)
1. **Live Screen Mirroring Adaptif:** Penangkapan layar Windows via DXGI Desktop Duplication dengan pengiriman *frame* berbasis perubahan layar (*frame diffing*) dan penyesuaian kualitas kompresi otomatis.
2. **Trackpad Multi-Touch Layar Penuh:** Permukaan layar ponsel berfungsi sebagai trackpad relatif dengan dukungan gestur ketuk (*tap-to-click*), klik kanan dua jari, gulir (*scroll*) dua jari, serta *drag-and-drop*.
3. **Keyboard Virtual & Tombol Modifier:** Dukungan penuh untuk input teks keyboard bawaan ponsel serta tombol kombinasi sistem Windows (`Ctrl`, `Alt`, `Win`, `Esc`, `Tab`, `Backspace`, `Enter`).
4. **Koneksi Privat Terenkripsi (Opsi B):** Akses jarak jauh melewati CGNAT seluler menggunakan Tailscale P2P dan dukungan sertifikat HTTPS lokal (`tailscale cert`).
5. **Autentikasi Token Sesi:** Validasi token kriptografis sebelum koneksi WebSocket diizinkan mengirim perintah atau menerima aliran layar.

### 2.2 Di Luar Ruang Lingkup (Out-of-Scope v1.0)
* Penerusan audio sistem (*audio streaming*) dari laptop ke ponsel.
* Transfer berkas (*file transfer*) dua arah secara langsung.
* Dukungan sistem operasi host selain Windows (macOS/Linux).
* Akses publik tanpa klien VPN/Mesh di perangkat pengontrol.

---

## 3. Arsitektur Sistem & Infrastruktur Jaringan

### 3.1 Topologi Koneksi (Tailscale Mesh P2P)
```text
[Browser HP (TypeScript/Vite)]
       │
       ▼  (WSS / WebSocket Biner over WireGuard UDP Tunnel)
[Tailscale Client di HP] <═══ P2P Terenkripsi (Menembus CGNAT) ═══> [Tailscale Service di Windows]
                                                                          │
                                                                          ▼  (100.x.y.z:8080)
                                                              [Rust Host Agent (remote-laptop.exe)]
                                                                 ├── Axum Web/WS Server + Auth
                                                                 ├── DXGI Screen Capture Worker
                                                                 └── Win32 SendInput Controller
```

### 3.2 Struktur Direktori Repositori
```text
remote-laptop/
├── .gitignore                   # Mengecualikan target/, node_modules/, dist/, .env, *.pem
├── PRD_remote_laptop.md         # Dokumen spesifikasi produk ini
├── host-agent/                  # Proyek Rust (Backend & Embedded Frontend)
│   ├── Cargo.toml
│   ├── build.rs                 # Otomatisasi validasi aset statis saat kompilasi
│   └── src/
│       ├── main.rs              # Inisialisasi server Axum, TLS/HTTP, dan routing
│       ├── config.rs            # Pembacaan port, token autentikasi, dan parameter FPS
│       ├── auth.rs              # Middleware validasi token handshake WebSocket
│       ├── protocol.rs          # Serialisasi & deserialisasi paket biner
│       ├── screen.rs            # Thread penangkap layar DXGI & kompresi JPEG/WebP
│       └── input.rs             # Wrapper Win32 SendInput untuk mouse & keyboard
└── web-client/                  # Proyek Vite + TypeScript (Frontend)
    ├── package.json
    ├── tsconfig.json
    ├── vite.config.ts           # Konfigurasi output build ke ../host-agent/dist/
    ├── index.html
    └── src/
        ├── main.ts              # Siklus hidup koneksi WebSocket & manajemen state UI
        ├── protocol.ts          # Encoder/Decoder DataView biner (client-side)
        ├── renderer.ts          # Rendering frame gambar ke HTML5 <canvas>
        ├── touchpad.ts          # State machine gestur sentuh multi-jari
        └── keyboard.ts          # Pengelola hidden input & tombol modifier sticky
```

---

## 4. Spesifikasi Fungsional Mendetail

### 4.1 Modul 1: Live Screen Mirroring (`screen.rs` & `renderer.ts`)
* **Mekanisme Penangkapan:** Menggunakan Windows DXGI Desktop Duplication API (`windows-capture` atau `scrap`) yang berjalan pada *thread* terpisah (*dedicated OS thread*) agar tidak memblokir *async runtime* Tokio.
* **Deteksi Perubahan Layar (Frame Diffing):** Setiap *frame* mentah dihitung nilai hash cepatnya (misalnya `xxhash` / perbandingan blok piksel). Jika tidak ada perubahan piksel signifikan dibanding *frame* sebelumnya, proses kompresi dan pengiriman dilewati.
* **Kompresi Adaptif:**
  * Mode Normal (layar bergerak cepat): Skala resolusi $75\%$ atau $100\%$ dengan kualitas JPEG $55\%$.
  * Mode Tajam (layar diam selama $> 500\text{ ms}$): Mengirim 1 *frame* resolusi penuh ($100\%$) dengan kualitas JPEG $85\%$ agar teks kecil terbaca jelas.
* **Rendering Client:** Browser menerima `ArrayBuffer`, membuat `Blob` / `createImageBitmap()`, dan menggambarnya langsung ke `<canvas>` menggunakan `requestAnimationFrame`.

### 4.2 Modul 2: Trackpad & Kontrol Kursor (`touchpad.ts` & `input.rs`)
* **Mode Trackpad Relatif (Default):** Menggeser jari di mana saja pada layar ponsel akan menggerakkan kursor laptop secara relatif ($\Delta x, \Delta y$) dikalikan faktor akselerasi (*pointer acceleration curve*).
* **Pemetaan Gestur Sentuh:**
  * **1 Jari Geser:** Gerak kursor (`Move`).
  * **1 Jari Ketuk Singkat ($< 180\text{ ms}$):** Klik kiri (`Left Down` + `Left Up`).
  * **1 Jari Ketuk Ganda & Tahan:** Mode *drag-and-drop* (`Left Down` ditahan hingga jari diangkat).
  * **2 Jari Ketuk Singkat:** Klik kanan (`Right Down` + `Right Up`).
  * **2 Jari Geser Vertikal/Horizontal:** Gulir layar (`Mouse Wheel Vertical / Horizontal`).
  * **Cubit 2 Jari (Pinch-to-Zoom):** Memperbesar tampilan `<canvas>` secara lokal di layar ponsel (CSS/Canvas transform) tanpa mengubah resolusi laptop.

### 4.3 Modul 3: Keyboard & Shortcut Sistem (`keyboard.ts` & `input.rs`)
* **Input Teks Alfanumerik:** Mengaktifkan elemen `<input>` tersembunyi untuk memanggil keyboard native Android/iOS. Karakter yang diketik dikirim sebagai paket teks UTF-8 (`0x05`) yang diterjemahkan host menjadi urutan event `KEYEVENTF_UNICODE` pada Win32 `SendInput`.
* **Tombol Khusus & Navigasi:** `Backspace`, `Enter`, `Tab`, `Esc`, `Arrow Up/Down/Left/Right`, `Delete`.
* **Bilah Modifier Sticky:** Tombol `Ctrl`, `Alt`, dan `Win` pada bilah kontrol melayang (*floating bar*). Jika ditekan sekali, statusnya aktif (*highlighted*) untuk kombinasi tombol berikutnya (misal: ketuk `Win` lalu ketuk tombol `D` pada keyboard $\rightarrow$ menampilkan Desktop), lalu otomatis dilepas.

---

## 5. Spesifikasi Protokol Komunikasi Biner

Seluruh komunikasi *real-time* menggunakan **WebSocket Binary Frames** untuk menghindari *overhead* parsing teks JSON. Semua nilai integer multi-byte menggunakan urutan **Little-Endian**.

| Arah | Opcode (1 Byte) | Struktur Payload | Total Ukuran | Deskripsi |
| :--- | :--- | :--- | :--- | :--- |
| **Client $\rightarrow$ Host** | `0x01` | `dx: i16`, `dy: i16` | 5 byte | Pergerakan kursor relatif |
| **Client $\rightarrow$ Host** | `0x02` | `button: u8` (1=L, 2=R, 3=M), `action: u8` (1=Down, 0=Up) | 3 byte | Aksi tombol mouse |
| **Client $\rightarrow$ Host** | `0x03` | `scroll_x: i16`, `scroll_y: i16` | 5 byte | Gulir roda mouse (*wheel*) |
| **Client $\rightarrow$ Host** | `0x04` | `vk_code: u16`, `action: u8` (1=Down, 0=Up) | 4 byte | Penekanan tombol Virtual-Key Windows |
| **Client $\rightarrow$ Host** | `0x05` | `length: u16`, `utf8_data: [u8; length]` | $3 + N$ byte | Injeksi string karakter Unicode |
| **Client $\rightarrow$ Host** | `0x06` | `quality: u8` (30–95), `max_fps: u8` (5–60) | 3 byte | Pengaturan kualitas stream dari client |
| **Host $\rightarrow$ Client** | `0x10` | `width: u16`, `height: u16`, `jpeg_data: [u8]` | $5 + M$ byte | Paket *frame* gambar layar penuh |
| **Host $\rightarrow$ Client** | `0x11` | `cursor_x: u16`, `cursor_y: u16` | 5 byte | Sinkronisasi posisi kursor aktual |

---

## 6. Spesifikasi Non-Fungsional & Keamanan

### 6.1 Keamanan & Kontrol Akses
1. **Isolasi Jaringan:** Server HTTP/WebSocket dikonfigurasi untuk *bind* hanya pada antarmuka jaringan Tailscale (`100.x.y.z`) dan `127.0.0.1`, bukan `0.0.0.0` (mencegah akses dari perangkat asing di Wi-Fi publik).
2. **Autentikasi Handshake:** Koneksi WebSocket ke `/ws` wajib menyertakan token rahasia (`?token=<TOKEN_32_KARAKTER>`) yang dicocokkan menggunakan perbandingan waktu konstan (*constant-time comparison*) sebelum upgrade koneksi diterima.
3. **Enkripsi Transport (HTTPS/WSS):** Menggunakan sertifikat TLS yang diterbitkan oleh Tailscale (`tailscale cert <machine-name>.<tailnet>.ts.net`) sehingga browser ponsel mengizinkan akses Fullscreen API, Wake Lock API (layar ponsel tidak mati otomatis saat mengontrol), dan Clipboard API.
4. **Single-Session Lock:** Secara default hanya mengizinkan 1 koneksi klien pengontrol aktif dalam satu waktu untuk mencegah konflik input kursor.

### 6.2 Kebersihan Repositori (Git Hygiene)
Berkas `.gitignore` wajib berisi aturan berikut sebelum commit pertama:
```gitignore
# Rust build artifacts
/host-agent/target/
**/*.rs.bk

# Node & Frontend build artifacts
/web-client/node_modules/
/web-client/dist/
/host-agent/dist/

# Secrets, Certificates & Local Profiles
.env
*.pem
*.key
.chrome-remote-profile/
```

---

## 7. Rencana Eksekusi & Milestone Pengembangan

| Fase | Target Deliverable | Kriteria Selesai (Definition of Done) |
| :--- | :--- | :--- |
| **Fase 1: Infrastruktur & Hygiene** | Bersihnya repo Git & aktifnya jaringan Tailscale P2P. | Tailscale terpasang di Windows & HP; `ping` antar perangkat via jaringan seluler berhasil tanpa port forwarding; `.gitignore` aktif. |
| **Fase 2: Core Input & Server Rust** | Server `axum` + protokol biner input mouse & keyboard. | Kursor Windows bergerak dan mengetik sesuai paket biner yang dikirim dari skrip uji lokal; validasi token menolak koneksi tanpa izin. |
| **Fase 3: Screen Capture DXGI** | Worker DXGI desktop duplication + kompresi JPEG adaptif. | Layar laptop tampil di browser HP dengan latensi $< 60\text{ ms}$ dan penggunaan CPU $< 15\%$ saat layar statis. |
| **Fase 4: Mobile Touchpad UX** | Antarmuka TS/Vite dengan gestur multi-touch & keyboard. | Seluruh gestur (tap, klik kanan 2 jari, scroll, drag, tombol sticky `Win`/`Ctrl`) berfungsi mulus dalam mode layar penuh HP. |
| **Fase 5: Packaging Single-Binary** | Embed aset frontend ke Rust (`rust-embed`) & auto-start. | Dihasilkan 1 berkas `remote-laptop.exe` mandiri yang berjalan otomatis saat Windows login melalui Task Scheduler. |

---

## 8. Analisis Risiko & Mitigasi

| Risiko | Dampak | Strategi Mitigasi |
| :--- | :--- | :--- |
| **Layar hitam saat membuka aplikasi UAC / Admin di Windows** | Kursor tidak dapat berinteraksi dengan dialog izin administrator Windows. | Jalankan `remote-laptop.exe` melalui **Windows Task Scheduler** dengan opsi *"Run with highest privileges"* agar memiliki akses ke *Secure Desktop*. |
| **Koneksi P2P Tailscale jatuh ke relay DERP (latensi naik)** | FPS menurun dan gerakan kursor terasa tertinggal saat sinyal seluler lemah. | Otomatis turunkan skala resolusi pengiriman frame ke $50\%$ dan kualitas JPEG ke $40\%$ ketika *round-trip time* (RTT) WebSocket melebihi $120\text{ ms}$. |
| **Layar laptop mati/sleep saat ditinggal** | DXGI berhenti menangkap frame atau koneksi terputus. | Gunakan API Windows `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)` selama sesi klien aktif terhubung. |
