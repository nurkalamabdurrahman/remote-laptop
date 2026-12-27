import qrcode from 'qrcode-generator';

interface ConnectedClient {
  ip: string;
  device: string;
}

interface PendingRequest {
  id: string;
  ip: string;
  device: string;
}

interface TrustedDeviceInfo {
  id: string;
  device: string;
  ip: string;
}

interface HostInfo {
  version?: string;
  csrf_token?: string;
  autostart_enabled?: boolean;
  mode: 'local' | 'internet' | 'both';
  port: number;
  https_port?: number | null;
  tailscale_dns?: string | null;
  tls_kind?: string;
  scheme: 'http' | 'https';
  token: string;
  pin: string;
  policy: 'auto' | 'manual';
  permissions: {
    screen: boolean;
    mouse: boolean;
    keyboard: boolean;
    eco: boolean;
    awake: boolean;
  };
  trusted_count: number;
  trusted_devices: TrustedDeviceInfo[];
  firewall_ready: boolean;
  tailscale_installed: boolean;
  usb_ips?: string[];
  lan_ips: string[];
  tailscale_ips: string[];
  ipv6_ips?: string[];
  public_host?: string | null;
  ice_servers?: string[];
  active_session: boolean;
  connected: ConnectedClient | null;
  pending: PendingRequest[];
  bytes_sent: number;
  quality: number;
  max_fps: number;
}

type NetTab = 'local' | 'usb' | 'internet';

function renderQrSvg(text: string): string {
  const qr = qrcode(0, 'M');
  qr.addData(text);
  qr.make();
  return qr.createSvgTag(6, 2);
}

function formatData(bytes: number): string {
  const mb = bytes / (1024 * 1024);
  if (mb >= 100) return `${mb.toFixed(0)} MB`;
  if (mb >= 10) return `${mb.toFixed(1)} MB`;
  return `${mb.toFixed(2)} MB`;
}

function esc(s: string): string {
  return s
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}

export function bootHostConsole(app: HTMLElement): void {
  const params = new URLSearchParams(window.location.search);
  const rawTab = params.get('tab');
  let activeTab: NetTab =
    rawTab === 'internet' ? 'internet' : rawTab === 'usb' ? 'usb' : 'local';
  let tabInitializedFromMode = params.has('tab');
  let selectedLanIp = '';
  let selectedUsbIp = '';
  let selectedTsIp = '';
  let lastBytes = -1;
  let lastCheckTime = Date.now();
  let lastRenderedUrl = '';
  let currentCopyUrl = '';
  let hostCsrfToken = '';
  let latestInfo: HostInfo | null = null;

  app.innerHTML = `
    <div class="gate-shell">
      <div class="gate-frame">
        <header class="gate-header">
          <div style="display: flex; align-items: center; gap: 10px; flex-wrap: wrap;">
            <div class="mono gate-title" id="gate-title">REMOTE.LAPTOP · v1.8.4</div>
            <span class="pill" id="host-summary-pill">Siap dihubungkan</span>
          </div>
          <button class="btn gate-rotate-btn" id="btn-rotate" type="button">↻ Ganti PIN</button>
        </header>

        <div class="gate-grid">
          <!-- Left Column: Pairing & QR -->
          <section class="gate-col">
            <div class="gate-card">
              <div class="gate-card-title">1. Hubungkan HP lewat Browser</div>

              <div class="gate-tabs">
                <button class="btn gate-tab btn-invert" id="tab-local" type="button">Wi-Fi Lokal</button>
                <button class="btn gate-tab" id="tab-usb" type="button">USB Kabel</button>
                <button class="btn gate-tab" id="tab-internet" type="button">Tailscale</button>
              </div>

              <div class="gate-status-row">
                <span class="pill" id="host-net-pill">Memindai jaringan...</span>
                <span class="pill mono" id="host-data-pill">0 KB/s · 0.00 MB</span>
              </div>

              <div id="firewall-notice" class="gate-notice" style="display: none;">
                Windows Firewall memblokir koneksi LAN. Jalankan <strong>start-remote.bat</strong> (klik <strong>Yes</strong> pada UAC) atau tekan <strong>Aktifkan Firewall</strong> di panel kanan.
              </div>

              <div id="ip-chips" class="gate-chips"></div>

              <div class="gate-qr-wrap">
                <div class="qr-box" id="qr-box">Memuat QR...</div>
                <div class="url-box mono" id="pairing-url">--</div>
                <div class="url-note" id="pairing-note"></div>
                <div class="gate-mini-actions">
                  <button class="btn btn-xs btn-invert" id="btn-copy" type="button">Salin URL</button>
                  <button class="btn btn-xs" id="btn-open-client" type="button">Buka Preview</button>
                  <button class="btn btn-xs" id="btn-refresh" type="button">Refresh IP</button>
                </div>
              </div>

              <div class="gate-label">PIN Akses (tetap sama walau restart)</div>
              <div class="gate-pin-box mono" id="session-pin">------</div>
            </div>
          </section>

          <!-- Right Column: Devices, Permissions & Network Controls -->
          <section class="gate-col">
            <div class="gate-card">
              <div class="gate-phones-head">
                <span class="gate-card-title" style="margin: 0;">2. Perangkat Terhubung</span>
                <span class="pill" id="active-count">0 Aktif</span>
              </div>
              <div id="pending-list" class="gate-list"></div>
              <div id="connected-list" class="gate-list">
                <div class="gate-empty">Belum ada HP terhubung. Scan QR atau buka tautan di browser HP.</div>
              </div>
            </div>

            <div class="gate-card">
              <div class="gate-card-title">3. Kebijakan & Hak Akses</div>
              <div class="gate-two-grid">
                <button class="btn gate-choice btn-invert" id="pol-auto" type="button">Auto PIN</button>
                <button class="btn gate-choice" id="pol-manual" type="button">Persetujuan Manual</button>
              </div>
              <div class="gate-perm-grid">
                <button class="btn btn-xs gate-choice btn-invert" id="perm-screen" type="button">Layar: Aktif</button>
                <button class="btn btn-xs gate-choice btn-invert" id="perm-mouse" type="button">Mouse: Aktif</button>
                <button class="btn btn-xs gate-choice btn-invert" id="perm-kb" type="button">Keyboard: Aktif</button>
                <button class="btn btn-xs gate-choice" id="perm-eco" type="button">Mode Hemat: Auto</button>
                <button class="btn btn-xs gate-choice btn-invert" id="perm-awake" type="button" style="grid-column: span 2;">Tetap Menyala 24/7: Aktif</button>
              </div>
            </div>

            <div class="gate-card">
              <div class="gate-card-title">4. Jaringan & Sistem</div>

              <div class="gate-ctrl-head">
                <span class="gate-ctrl-name">Firewall LAN (TCP 8080 / UDP 8081)</span>
                <span class="pill" id="fw-state-pill">--</span>
              </div>
              <div class="gate-two-grid">
                <button class="btn btn-xs gate-choice" id="btn-fw-on" type="button">Aktifkan Firewall</button>
                <button class="btn btn-xs gate-choice" id="btn-fw-off" type="button">Tutup Firewall</button>
              </div>

              <div class="gate-ctrl-head">
                <span class="gate-ctrl-name">Tailscale VPN (Akses Internet)</span>
                <span class="pill" id="ts-state-pill">--</span>
              </div>
              <div class="gate-two-grid">
                <button class="btn btn-xs gate-choice" id="btn-ts-on" type="button">Aktifkan Tailscale</button>
                <button class="btn btn-xs gate-choice" id="btn-ts-off" type="button">Tutup Tailscale</button>
              </div>

              <div class="gate-ctrl-head">
                <span class="gate-ctrl-name">Jalankan Otomatis Saat Login Windows</span>
                <span class="pill" id="as-state-pill">--</span>
              </div>
              <div class="gate-two-grid">
                <button class="btn btn-xs gate-choice" id="btn-as-on" type="button">Aktifkan Auto-Start</button>
                <button class="btn btn-xs gate-choice" id="btn-as-off" type="button">Matikan Auto-Start</button>
              </div>

              <div id="net-ctrl-msg" class="gate-notice" style="display: none;"></div>
            </div>

            <div class="gate-card">
              <div class="gate-phones-head">
                <span class="gate-card-title" style="margin: 0;">Perangkat Tersimpan (<span id="trusted-count">0</span>)</span>
                <button class="btn btn-xs btn-accent" id="btn-revoke-all" type="button">Hapus Semua</button>
              </div>
              <div id="trusted-list" class="gate-list">
                <div class="gate-empty">Belum ada perangkat tersimpan.</div>
              </div>
            </div>
          </section>
        </div>
      </div>
    </div>
  `;

  const gateTitleEl = document.getElementById('gate-title')!;
  const summaryPill = document.getElementById('host-summary-pill')!;
  const netPill = document.getElementById('host-net-pill')!;
  const dataPill = document.getElementById('host-data-pill')!;
  const fwNotice = document.getElementById('firewall-notice')!;
  const tabLocal = document.getElementById('tab-local')!;
  const tabUsb = document.getElementById('tab-usb')!;
  const tabInternet = document.getElementById('tab-internet')!;
  const ipChips = document.getElementById('ip-chips')!;
  const qrBox = document.getElementById('qr-box')!;
  const pairingUrlEl = document.getElementById('pairing-url')!;
  const pairingNoteEl = document.getElementById('pairing-note')!;
  const sessionPinEl = document.getElementById('session-pin')!;
  const btnCopy = document.getElementById('btn-copy')!;
  const polAuto = document.getElementById('pol-auto')!;
  const polManual = document.getElementById('pol-manual')!;
  const permScreen = document.getElementById('perm-screen')!;
  const permMouse = document.getElementById('perm-mouse')!;
  const permKb = document.getElementById('perm-kb')!;
  const permEco = document.getElementById('perm-eco')!;
  const permAwake = document.getElementById('perm-awake')!;
  const fwStatePill = document.getElementById('fw-state-pill')!;
  const tsStatePill = document.getElementById('ts-state-pill')!;
  const asStatePill = document.getElementById('as-state-pill')!;
  const btnFwOn = document.getElementById('btn-fw-on') as HTMLButtonElement;
  const btnFwOff = document.getElementById('btn-fw-off') as HTMLButtonElement;
  const btnTsOn = document.getElementById('btn-ts-on') as HTMLButtonElement;
  const btnTsOff = document.getElementById('btn-ts-off') as HTMLButtonElement;
  const btnAsOn = document.getElementById('btn-as-on') as HTMLButtonElement;
  const btnAsOff = document.getElementById('btn-as-off') as HTMLButtonElement;
  const netCtrlMsg = document.getElementById('net-ctrl-msg')!;
  const activeCountEl = document.getElementById('active-count')!;
  const pendingListEl = document.getElementById('pending-list')!;
  const connectedListEl = document.getElementById('connected-list')!;
  const trustedCountEl = document.getElementById('trusted-count')!;
  const trustedListEl = document.getElementById('trusted-list')!;
  const btnRotate = document.getElementById('btn-rotate') as HTMLButtonElement;

  const syncTabs = () => {
    tabLocal.classList.toggle('btn-invert', activeTab === 'local');
    tabUsb.classList.toggle('btn-invert', activeTab === 'usb');
    tabInternet.classList.toggle('btn-invert', activeTab === 'internet');
  };

  let netCtrlBusy = false;
  const runAction = async (btn: HTMLButtonElement | null, url: string) => {
    if (btn?.disabled) return;
    if (btn) btn.disabled = true;
    try {
      if (!hostCsrfToken) await refreshInfo(false);
      const res = await fetch(url, {
        method: 'POST',
        headers: hostCsrfToken ? { 'X-Host-Csrf': hostCsrfToken } : {},
      });
      if (res.status === 403) {
        await refreshInfo(false);
        await fetch(url, {
          method: 'POST',
          headers: hostCsrfToken ? { 'X-Host-Csrf': hostCsrfToken } : {},
        });
      }
    } catch {}
    finally {
      await refreshInfo();
      if (btn) btn.disabled = btn === btnRotate ? Boolean(latestInfo?.active_session) : false;
    }
  };

  const renderState = (info: HostInfo) => {
    latestInfo = info;
    if (info.csrf_token) hostCsrfToken = info.csrf_token;
    if (!tabInitializedFromMode) {
      tabInitializedFromMode = true;
      if (info.mode === 'internet') activeTab = 'internet';
    }
    syncTabs();

    if (info.version) {
      gateTitleEl.textContent = `REMOTE.LAPTOP · v${info.version}`;
    }
    summaryPill.textContent = info.active_session && info.connected
      ? `Terhubung: ${info.connected.device}`
      : 'Siap dihubungkan';
    summaryPill.className = info.active_session ? 'pill live' : 'pill';

    const asOn = Boolean(info.autostart_enabled);
    asStatePill.textContent = asOn ? 'Aktif' : 'Mati';
    asStatePill.className = asOn ? 'pill live' : 'pill';
    btnAsOn.classList.toggle('btn-invert', asOn);
    btnAsOff.classList.toggle('btn-accent', !asOn);

    sessionPinEl.textContent = info.pin;
    polAuto.classList.toggle('btn-invert', info.policy === 'auto');
    polManual.classList.toggle('btn-invert', info.policy === 'manual');

    permScreen.classList.toggle('btn-invert', info.permissions.screen);
    permScreen.textContent = `Layar: ${info.permissions.screen ? 'Aktif' : 'Mati'}`;
    permMouse.classList.toggle('btn-invert', info.permissions.mouse);
    permMouse.textContent = `Mouse: ${info.permissions.mouse ? 'Aktif' : 'Mati'}`;
    permKb.classList.toggle('btn-invert', info.permissions.keyboard);
    permKb.textContent = `Keyboard: ${info.permissions.keyboard ? 'Aktif' : 'Mati'}`;
    permEco.classList.toggle('btn-active', info.permissions.eco);
    permEco.textContent = `Mode Hemat: ${info.permissions.eco ? 'Kunci' : 'Auto'}`;
    permAwake.classList.toggle('btn-invert', info.permissions.awake);
    permAwake.textContent = `Tetap Menyala 24/7: ${info.permissions.awake ? 'Aktif' : 'Mati'}`;

    const usbIps = info.usb_ips || [];
    tabUsb.textContent = usbIps.length > 0 ? 'USB Kabel ●' : 'USB Kabel';
    fwNotice.style.display =
      (activeTab === 'local' || activeTab === 'usb') && !info.firewall_ready ? 'block' : 'none';

    fwStatePill.textContent = info.firewall_ready ? 'Terbuka' : 'Tertutup';
    fwStatePill.className = info.firewall_ready ? 'pill live' : 'pill warn';
    btnFwOn.classList.toggle('btn-invert', info.firewall_ready);
    btnFwOff.classList.toggle('btn-accent', !info.firewall_ready);

    if (!info.tailscale_installed) {
      tsStatePill.textContent = 'Belum Terinstall';
      tsStatePill.className = 'pill warn';
      btnTsOn.disabled = true;
      btnTsOff.disabled = true;
      btnTsOn.classList.remove('btn-invert');
      btnTsOff.classList.remove('btn-accent');
    } else if (info.tailscale_ips.length > 0) {
      tsStatePill.textContent = `Aktif (${info.tailscale_ips[0]})`;
      tsStatePill.className = 'pill live';
      btnTsOn.disabled = netCtrlBusy;
      btnTsOff.disabled = netCtrlBusy;
      btnTsOn.classList.add('btn-invert');
      btnTsOff.classList.remove('btn-accent');
    } else {
      tsStatePill.textContent = 'Mati';
      tsStatePill.className = 'pill warn';
      btnTsOn.disabled = netCtrlBusy;
      btnTsOff.disabled = netCtrlBusy;
      btnTsOn.classList.remove('btn-invert');
      btnTsOff.classList.add('btn-accent');
    }

    const now = Date.now();
    if (lastBytes >= 0 && info.bytes_sent >= lastBytes) {
      const dtSec = Math.max(0.5, (now - lastCheckTime) / 1000);
      const kbps = Math.round((info.bytes_sent - lastBytes) / 1024 / dtSec);
      dataPill.textContent = `${kbps} KB/s · ${formatData(info.bytes_sent)}`;
    } else {
      dataPill.textContent = `0 KB/s · ${formatData(info.bytes_sent)}`;
    }
    lastBytes = info.bytes_sent;
    lastCheckTime = now;

    const internetTargets: { key: string; label: string; kind: 'ts' | 'direct' | 'ipv6'; host: string }[] = [];
    info.tailscale_ips.forEach((ts) => {
      internetTargets.push({ key: `ts:${ts}`, label: `Tailscale: ${ts}`, kind: 'ts', host: ts });
    });
    if (info.public_host) {
      internetTargets.push({ key: `direct:${info.public_host}`, label: `Direct: ${info.public_host}`, kind: 'direct', host: info.public_host });
    }
    (info.ipv6_ips || []).forEach((ip6) => {
      internetTargets.push({ key: `ipv6:${ip6}`, label: `IPv6`, kind: 'ipv6', host: `[${ip6}]` });
    });

    const ips =
      activeTab === 'local'
        ? info.lan_ips
        : activeTab === 'usb'
          ? usbIps
          : internetTargets.map((t) => t.key);
    let activeIp = '';
    let activeTarget: (typeof internetTargets)[number] | null = null;
    if (activeTab === 'local') {
      if (!ips.includes(selectedLanIp)) selectedLanIp = ips[0] || '';
      activeIp = selectedLanIp;
      netPill.textContent = activeIp ? `LAN Siap (${activeIp})` : 'Wi-Fi tidak terdeteksi';
      netPill.className = activeIp ? 'pill live' : 'pill warn';
    } else if (activeTab === 'usb') {
      if (!ips.includes(selectedUsbIp)) selectedUsbIp = ips[0] || '';
      activeIp = selectedUsbIp;
      netPill.textContent = activeIp
        ? `USB Siap (${activeIp} · <1 ms)`
        : 'USB Tethering belum aktif';
      netPill.className = activeIp ? 'pill live' : 'pill warn';
    } else {
      if (!ips.includes(selectedTsIp)) selectedTsIp = ips[0] || '';
      activeIp = selectedTsIp;
      activeTarget = internetTargets.find((t) => t.key === activeIp) || null;
      if (!activeTarget) {
        netPill.textContent = 'Internet belum aktif';
        netPill.className = 'pill warn';
      } else if (activeTarget.kind === 'direct') {
        netPill.textContent = `Direct: ${activeTarget.host}`;
        netPill.className = 'pill live';
      } else if (activeTarget.kind === 'ipv6') {
        netPill.textContent = 'Jalur IPv6 aktif';
        netPill.className = 'pill live';
      } else {
        netPill.textContent = `Tailscale aktif (${activeTarget.host})`;
        netPill.className = 'pill live';
      }
    }

    ipChips.innerHTML = '';
    if (activeTab === 'local' || activeTab === 'usb') {
      ips.forEach((ip) => {
        const chip = document.createElement('button');
        chip.type = 'button';
        chip.className = `btn btn-xs mono ${ip === activeIp ? 'btn-invert' : ''}`;
        chip.textContent = ip;
        chip.onclick = () => {
          if (activeTab === 'usb') selectedUsbIp = ip;
          else selectedLanIp = ip;
          renderState(info);
        };
        ipChips.appendChild(chip);
      });
    } else {
      internetTargets.forEach((t) => {
        const chip = document.createElement('button');
        chip.type = 'button';
        chip.className = `btn btn-xs mono ${t.key === activeIp ? 'btn-invert' : ''}`;
        chip.textContent = t.label;
        chip.onclick = () => {
          selectedTsIp = t.key;
          renderState(info);
        };
        ipChips.appendChild(chip);
      });
    }

    if (activeTab === 'local') {
      const targetHost = activeIp || '127.0.0.1';
      const url = `${info.scheme}://${targetHost}:${info.port}/?pin=${info.pin}`;
      currentCopyUrl = url;
      pairingUrlEl.textContent = url;
      pairingNoteEl.textContent = activeIp.startsWith('10.')
        ? 'Tips: Hotspot HP Android kadang memblokir IP 10.x. Jika tidak tersambung, gunakan tab USB Kabel atau Tailscale.'
        : 'Scan QR dengan kamera HP dan buka langsung di Chrome / browser HP. WebRTC UDP berjalan tanpa peringatan sertifikat.';
      if (url !== lastRenderedUrl) {
        lastRenderedUrl = url;
        qrBox.innerHTML = renderQrSvg(url);
      }
    } else if (activeTab === 'usb') {
      if (!activeIp) {
        lastRenderedUrl = '';
        currentCopyUrl = '';
        pairingUrlEl.textContent = 'USB Tethering belum terdeteksi.';
        pairingNoteEl.textContent = '';
        qrBox.innerHTML = `
          <div class="url-guide">
            <strong>Mode Kabel USB (&lt;1 ms, 0% jitter Wi-Fi):</strong><br/>
            1. Colok HP ke laptop menggunakan kabel USB data.<br/>
            2. Di HP, aktifkan <strong>Penambatan USB / USB Tethering</strong>.<br/>
            3. Klik <strong>Refresh IP</strong> di bawah — QR otomatis muncul.
          </div>
        `;
      } else {
        const url = `${info.scheme}://${activeIp}:${info.port}/?pin=${info.pin}`;
        currentCopyUrl = url;
        pairingUrlEl.textContent = url;
        pairingNoteEl.textContent = 'Kabel USB aktif — jalur langsung <1 ms tanpa jitter Wi-Fi atau internet.';
        if (url !== lastRenderedUrl) {
          lastRenderedUrl = url;
          qrBox.innerHTML = renderQrSvg(url);
        }
      }
    } else if (!activeTarget) {
      lastRenderedUrl = '';
      currentCopyUrl = '';
      pairingUrlEl.textContent = 'Belum ada jalur internet aktif.';
      pairingNoteEl.textContent = '';
      qrBox.innerHTML = `
        <div class="url-guide">
          <strong>Cara akses dari luar rumah / kampus:</strong><br/>
          1. Klik <strong>Aktifkan Tailscale</strong> di bagian Jaringan & Sistem (gratis & tembus NAT).<br/>
          2. Pastikan aplikasi Tailscale di HP juga login akun yang sama.<br/>
          3. QR Code akan otomatis muncul untuk dibuka di browser HP.
        </div>
      `;
    } else if (activeTarget.kind === 'ts') {
      const validCert = info.tls_kind === 'tailscale-letsencrypt' && Boolean(info.https_port && info.tailscale_dns);
      const url = validCert
        ? `https://${info.tailscale_dns}:${info.https_port}/?pin=${info.pin}`
        : `${info.scheme}://${activeTarget.host}:${info.port}/?pin=${info.pin}`;
      currentCopyUrl = url;
      pairingUrlEl.textContent = url;
      pairingNoteEl.textContent = validCert
        ? 'HTTPS valid aktif — buka tautan di browser HP.'
        : 'Pastikan HP terhubung ke Tailscale lalu scan QR di atas untuk membuka langsung di browser.';
      if (url !== lastRenderedUrl) {
        lastRenderedUrl = url;
        qrBox.innerHTML = renderQrSvg(url);
      }
    } else if (activeTarget.kind === 'ipv6') {
      const url = `${info.scheme}://${activeTarget.host}:${info.port}/?pin=${info.pin}`;
      currentCopyUrl = url;
      pairingUrlEl.textContent = url;
      pairingNoteEl.textContent = 'Catatan: firewall operator seluler sering memblokir IPv6 masuk. Jika timeout di HP, gunakan Tailscale.';
      if (url !== lastRenderedUrl) {
        lastRenderedUrl = url;
        qrBox.innerHTML = renderQrSvg(url);
      }
    } else {
      const url = info.https_port
        ? `https://${activeTarget.host}:${info.https_port}/?pin=${info.pin}`
        : `${info.scheme}://${activeTarget.host}:${info.port}/?pin=${info.pin}`;
      currentCopyUrl = url;
      pairingUrlEl.textContent = url;
      pairingNoteEl.textContent = 'Jalur Direct Internet aktif — buka tautan di browser HP.';
      if (url !== lastRenderedUrl) {
        lastRenderedUrl = url;
        qrBox.innerHTML = renderQrSvg(url);
      }
    }

    pendingListEl.innerHTML = '';
    info.pending.forEach((req) => {
      const card = document.createElement('div');
      card.className = 'gate-device-card';
      card.innerHTML = `
        <div>
          <div style="font-weight: 700; font-size: 12px;">Permintaan Masuk · ${esc(req.device)}</div>
          <div class="mono" style="font-size: 11px; color: var(--muted);">IP: ${esc(req.ip)}</div>
        </div>
        <div style="display: flex; gap: 6px;">
          <button class="btn btn-xs btn-active" data-approve="${esc(req.id)}" type="button">Izinkan</button>
          <button class="btn btn-xs btn-accent" data-deny="${esc(req.id)}" type="button">Tolak</button>
        </div>
      `;
      const approveBtn = card.querySelector('[data-approve]') as HTMLButtonElement | null;
      approveBtn?.addEventListener('click', () => {
        void runAction(approveBtn, `/api/approve?id=${encodeURIComponent(req.id)}`);
      });
      const denyBtn = card.querySelector('[data-deny]') as HTMLButtonElement | null;
      denyBtn?.addEventListener('click', () => {
        void runAction(denyBtn, `/api/deny?id=${encodeURIComponent(req.id)}`);
      });
      pendingListEl.appendChild(card);
    });

    activeCountEl.textContent = `${info.active_session ? 1 : 0} Aktif`;
    activeCountEl.className = info.active_session ? 'pill live' : 'pill';
    btnRotate.disabled = info.active_session;
    btnRotate.textContent = info.active_session ? '🔒 PIN Terkunci' : '↻ Ganti PIN';
    if (info.active_session && info.connected) {
      connectedListEl.innerHTML = '';
      const card = document.createElement('div');
      card.className = 'gate-device-card';
      card.innerHTML = `
        <div>
          <div style="font-weight: 700; font-size: 12px;">● ${esc(info.connected.device)}</div>
          <div class="mono" style="font-size: 11px; color: var(--muted);">IP: ${esc(info.connected.ip)} · ${formatData(info.bytes_sent)}</div>
        </div>
        <button class="btn btn-xs btn-accent" id="btn-kick-active" type="button">Putuskan</button>
      `;
      const kickBtn = card.querySelector('#btn-kick-active') as HTMLButtonElement | null;
      kickBtn?.addEventListener('click', () => {
        void runAction(kickBtn, '/api/disconnect');
      });
      connectedListEl.appendChild(card);
    } else {
      connectedListEl.innerHTML = `
        <div class="gate-empty">Belum ada HP terhubung. Scan QR atau buka tautan di browser HP.</div>
      `;
    }

    trustedCountEl.textContent = String(info.trusted_devices.length);
    if (info.trusted_devices.length === 0) {
      trustedListEl.innerHTML = `<div class="gate-empty">Belum ada perangkat tersimpan.</div>`;
    } else {
      trustedListEl.innerHTML = '';
      info.trusted_devices.forEach((dev) => {
        const card = document.createElement('div');
        card.className = 'gate-device-card';
        card.innerHTML = `
          <div>
            <div style="font-weight: 700; font-size: 12px;">${esc(dev.device)}</div>
            <div class="mono" style="font-size: 11px; color: var(--muted);">IP: ${esc(dev.ip || '--')}</div>
          </div>
          <button class="btn btn-xs btn-accent" data-revoke="${esc(dev.id)}" type="button">Hapus</button>
        `;
        const revokeBtn = card.querySelector('[data-revoke]') as HTMLButtonElement | null;
        revokeBtn?.addEventListener('click', () => {
          void runAction(revokeBtn, `/api/revoke-device?id=${encodeURIComponent(dev.id)}`);
        });
        trustedListEl.appendChild(card);
      });
    }
  };

  const refreshInfo = async (force = false) => {
    try {
      const res = await fetch(force ? '/api/host-info?refresh=1' : '/api/host-info');
      if (!res.ok) return;
      renderState((await res.json()) as HostInfo);
    } catch {}
  };

  tabLocal.addEventListener('click', () => {
    activeTab = 'local';
    if (latestInfo) renderState(latestInfo);
  });
  tabUsb.addEventListener('click', () => {
    activeTab = 'usb';
    if (latestInfo) renderState(latestInfo);
  });
  tabInternet.addEventListener('click', () => {
    activeTab = 'internet';
    if (latestInfo) renderState(latestInfo);
  });

  btnRotate.addEventListener('click', () => {
    void runAction(btnRotate, '/api/rotate-token');
  });

  const btnRevokeAll = document.getElementById('btn-revoke-all') as HTMLButtonElement | null;
  btnRevokeAll?.addEventListener('click', () => {
    void runAction(btnRevokeAll, '/api/revoke-all');
  });

  btnCopy.addEventListener('click', async () => {
    if (!currentCopyUrl) return;
    let copied = false;
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(currentCopyUrl);
        copied = true;
      }
    } catch {}
    if (!copied) {
      try {
        const ta = document.createElement('textarea');
        ta.value = currentCopyUrl;
        ta.setAttribute('readonly', '');
        ta.style.position = 'fixed';
        ta.style.left = '-9999px';
        ta.style.top = '-9999px';
        document.body.appendChild(ta);
        ta.select();
        copied = document.execCommand('copy');
        document.body.removeChild(ta);
      } catch {}
    }
    btnCopy.textContent = copied ? 'Tersalin!' : 'Gagal salin';
    setTimeout(() => (btnCopy.textContent = 'Salin URL'), 1200);
  });

  document.getElementById('btn-open-client')?.addEventListener('click', () => {
    if (!latestInfo) return;
    window.open(
      `${latestInfo.scheme}://127.0.0.1:${latestInfo.port}/?pin=${latestInfo.pin}`,
      '_blank'
    );
  });

  document.getElementById('btn-refresh')?.addEventListener('click', () => void refreshInfo(true));

  polAuto.addEventListener('click', () => {
    void runAction(polAuto as HTMLButtonElement, '/api/policy?policy=auto');
  });
  polManual.addEventListener('click', () => {
    void runAction(polManual as HTMLButtonElement, '/api/policy?policy=manual');
  });

  permScreen.addEventListener('click', () => {
    if (!latestInfo) return;
    void runAction(
      permScreen as HTMLButtonElement,
      `/api/permissions?screen=${latestInfo.permissions.screen ? 0 : 1}`
    );
  });
  permMouse.addEventListener('click', () => {
    if (!latestInfo) return;
    void runAction(
      permMouse as HTMLButtonElement,
      `/api/permissions?mouse=${latestInfo.permissions.mouse ? 0 : 1}`
    );
  });
  permKb.addEventListener('click', () => {
    if (!latestInfo) return;
    void runAction(
      permKb as HTMLButtonElement,
      `/api/permissions?keyboard=${latestInfo.permissions.keyboard ? 0 : 1}`
    );
  });
  permEco.addEventListener('click', () => {
    if (!latestInfo) return;
    void runAction(
      permEco as HTMLButtonElement,
      `/api/permissions?eco=${latestInfo.permissions.eco ? 0 : 1}`
    );
  });
  permAwake.addEventListener('click', () => {
    if (!latestInfo) return;
    void runAction(
      permAwake as HTMLButtonElement,
      `/api/permissions?awake=${latestInfo.permissions.awake ? 0 : 1}`
    );
  });

  const runNetControl = async (endpoint: string, busyLabel: string) => {
    if (netCtrlBusy) return;
    netCtrlBusy = true;
    btnFwOn.disabled = true;
    btnFwOff.disabled = true;
    btnTsOn.disabled = true;
    btnTsOff.disabled = true;
    btnAsOn.disabled = true;
    btnAsOff.disabled = true;
    netCtrlMsg.style.display = 'block';
    netCtrlMsg.textContent = busyLabel;

    try {
      if (!hostCsrfToken) await refreshInfo(false);
      const res = await fetch(endpoint, {
        method: 'POST',
        headers: hostCsrfToken ? { 'X-Host-Csrf': hostCsrfToken } : {},
      });
      const data = (await res.json()) as {
        ok?: boolean;
        message?: string;
        error?: string;
        auth_url?: string | null;
      };
      if (data.ok) {
        netCtrlMsg.textContent = data.message || 'Berhasil diperbarui.';
      } else {
        const errText = esc(data.error || 'Operasi gagal.');
        if (data.auth_url) {
          netCtrlMsg.innerHTML = `${errText}<br/><a href="${esc(data.auth_url)}" target="_blank" rel="noopener noreferrer" style="color: var(--active); font-weight: 700;">Buka Login Tailscale</a>`;
        } else {
          netCtrlMsg.textContent = data.error || 'Operasi gagal.';
        }
      }
    } catch {
      netCtrlMsg.textContent = 'Gagal menghubungi server host.';
    } finally {
      netCtrlBusy = false;
      btnFwOn.disabled = false;
      btnFwOff.disabled = false;
      btnTsOn.disabled = false;
      btnTsOff.disabled = false;
      btnAsOn.disabled = false;
      btnAsOff.disabled = false;
      await refreshInfo();
    }
  };

  btnFwOn.addEventListener('click', () => void runNetControl('/api/firewall?action=on', 'Mengaktifkan Firewall LAN...'));
  btnFwOff.addEventListener('click', () => void runNetControl('/api/firewall?action=off', 'Menutup Firewall LAN...'));
  btnTsOn.addEventListener('click', () => void runNetControl('/api/tailscale?action=on', 'Mengaktifkan Tailscale VPN...'));
  btnTsOff.addEventListener('click', () => void runNetControl('/api/tailscale?action=off', 'Menutup Tailscale VPN...'));
  btnAsOn.addEventListener('click', () => void runNetControl('/api/autostart?action=on', 'Mengaktifkan Auto-Start Windows...'));
  btnAsOff.addEventListener('click', () => void runNetControl('/api/autostart?action=off', 'Mematikan Auto-Start Windows...'));

  void refreshInfo(true);
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) void refreshInfo(false);
  });
  window.setInterval(() => {
    if (!document.hidden) void refreshInfo(false);
  }, 1800);
}
