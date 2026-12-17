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
  mode: 'local' | 'internet' | 'both';
  port: number;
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
  lan_ips: string[];
  tailscale_ips: string[];
  active_session: boolean;
  connected: ConnectedClient | null;
  pending: PendingRequest[];
  bytes_sent: number;
  quality: number;
  max_fps: number;
}

type NetTab = 'local' | 'internet';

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
  let activeTab: NetTab = params.get('tab') === 'internet' ? 'internet' : 'local';
  let tabInitializedFromMode = params.has('tab');
  let selectedLanIp = '';
  let selectedTsIp = '';
  let lastBytes = -1;
  let lastCheckTime = Date.now();
  let lastRenderedUrl = '';
  let latestInfo: HostInfo | null = null;

  app.innerHTML = `
    <div class="gate-shell">
      <div class="gate-frame">
        <header class="gate-header">
          <div class="mono gate-title">00 // PHONE PAIRING GATE</div>
          <button class="btn gate-rotate-btn" id="btn-rotate">↻ ROTATE PIN</button>
        </header>

        <div class="gate-tabs">
          <button class="btn gate-tab btn-invert" id="tab-local">LAN WI-FI</button>
          <button class="btn gate-tab" id="tab-internet">INTERNET</button>
        </div>

        <section class="gate-section">
          <div class="gate-status-row">
            <span class="pill" id="host-net-pill">LAN: SCANNING</span>
            <span class="pill mono" id="host-data-pill">0 KB/S · 0.00 MB</span>
          </div>

          <div id="firewall-notice" class="gate-notice" style="display: none;">
            Windows Firewall memblokir koneksi LAN/Hotspot (ada rule Public Block <strong>remote-laptop</strong>). Jalankan <strong>start-remote.bat</strong> lalu klik <strong>YES</strong> pada prompt UAC untuk menghapus rule blokir tersebut.
          </div>

          <div id="ip-chips" class="gate-chips"></div>

          <div class="gate-qr-wrap">
            <div class="qr-box" id="qr-box">MEMUAT QR...</div>
            <div class="url-box mono" id="pairing-url">--</div>
            <div class="gate-mini-actions">
              <button class="btn btn-xs btn-invert" id="btn-copy">COPY URL</button>
              <button class="btn btn-xs" id="btn-open-client">OPEN PREVIEW</button>
              <button class="btn btn-xs" id="btn-refresh">REFRESH IP</button>
            </div>
          </div>

          <div class="gate-label mono">ONE-TIME SESSION PIN · PERSISTENT (TETAP SAMA WALAU RESTART)</div>
          <div class="gate-pin-box mono" id="session-pin">------</div>

          <div class="gate-label mono">APPROVAL POLICY</div>
          <div class="gate-two-grid">
            <button class="btn gate-choice btn-invert" id="pol-auto">AUTO PIN</button>
            <button class="btn gate-choice" id="pol-manual">MANUAL GATE</button>
          </div>

          <div class="gate-label mono">ACCESS PERMISSIONS & POWER</div>
          <div class="gate-perm-grid">
            <button class="btn btn-xs gate-choice btn-invert" id="perm-screen">SCREEN: ON</button>
            <button class="btn btn-xs gate-choice btn-invert" id="perm-mouse">MOUSE: ON</button>
            <button class="btn btn-xs gate-choice btn-invert" id="perm-kb">KB: ON</button>
            <button class="btn btn-xs gate-choice" id="perm-eco">ECO: AUTO</button>
            <button class="btn btn-xs gate-choice btn-invert" id="perm-awake" style="grid-column: span 2;">KEEP AWAKE 24/7: ON</button>
          </div>

          <div class="gate-label mono">FIREWALL & TAILSCALE CONTROL</div>
          <div class="gate-ctrl-head">
            <span class="mono" style="font-size: 11px;">FIREWALL LAN (PORT 8080)</span>
            <span class="pill" id="fw-state-pill">--</span>
          </div>
          <div class="gate-two-grid">
            <button class="btn btn-xs gate-choice" id="btn-fw-on">AKTIFKAN FIREWALL</button>
            <button class="btn btn-xs gate-choice" id="btn-fw-off">TUTUP FIREWALL</button>
          </div>

          <div class="gate-ctrl-head">
            <span class="mono" style="font-size: 11px;">TAILSCALE VPN (INTERNET)</span>
            <span class="pill" id="ts-state-pill">--</span>
          </div>
          <div class="gate-two-grid">
            <button class="btn btn-xs gate-choice" id="btn-ts-on">AKTIFKAN TAILSCALE</button>
            <button class="btn btn-xs gate-choice" id="btn-ts-off">TUTUP TAILSCALE</button>
          </div>

          <div id="net-ctrl-msg" class="gate-notice" style="display: none;"></div>
        </section>

        <section class="gate-phones-section">
          <div class="gate-phones-head">
            <span class="mono" style="font-weight: 700; font-size: 13px;">CONNECTED PHONES</span>
            <span class="mono" style="font-size: 12px; color: var(--muted);" id="active-count">0 ACTIVE</span>
          </div>
          <div id="pending-list" class="gate-list"></div>
          <div id="connected-list" class="gate-list">
            <div class="mono gate-empty">NO DEVICE LINKED. SCAN QR OR OPEN THE URL ON PHONE CHROME.</div>
          </div>

          <div class="gate-phones-head" style="margin-top: 8px; padding-top: 10px; border-top: var(--border);">
            <span class="mono" style="font-weight: 700; font-size: 12px;">TRUSTED DEVICES (<span id="trusted-count">0</span>)</span>
            <button class="btn btn-xs btn-accent" id="btn-revoke-all">REVOKE ALL</button>
          </div>
          <div id="trusted-list" class="gate-list">
            <div class="mono gate-empty">BELUM ADA PERANGKAT TERSIMPAN.</div>
          </div>
        </section>
      </div>
    </div>
  `;

  const netPill = document.getElementById('host-net-pill')!;
  const dataPill = document.getElementById('host-data-pill')!;
  const fwNotice = document.getElementById('firewall-notice')!;
  const tabLocal = document.getElementById('tab-local')!;
  const tabInternet = document.getElementById('tab-internet')!;
  const ipChips = document.getElementById('ip-chips')!;
  const qrBox = document.getElementById('qr-box')!;
  const pairingUrlEl = document.getElementById('pairing-url')!;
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
  const btnFwOn = document.getElementById('btn-fw-on') as HTMLButtonElement;
  const btnFwOff = document.getElementById('btn-fw-off') as HTMLButtonElement;
  const btnTsOn = document.getElementById('btn-ts-on') as HTMLButtonElement;
  const btnTsOff = document.getElementById('btn-ts-off') as HTMLButtonElement;
  const netCtrlMsg = document.getElementById('net-ctrl-msg')!;
  const activeCountEl = document.getElementById('active-count')!;
  const pendingListEl = document.getElementById('pending-list')!;
  const connectedListEl = document.getElementById('connected-list')!;
  const trustedCountEl = document.getElementById('trusted-count')!;
  const trustedListEl = document.getElementById('trusted-list')!;
  const btnRotate = document.getElementById('btn-rotate') as HTMLButtonElement;

  const syncTabs = () => {
    tabLocal.classList.toggle('btn-invert', activeTab === 'local');
    tabInternet.classList.toggle('btn-invert', activeTab === 'internet');
  };

  const renderState = (info: HostInfo) => {
    latestInfo = info;
    if (!tabInitializedFromMode) {
      tabInitializedFromMode = true;
      if (info.mode === 'internet') activeTab = 'internet';
    }
    syncTabs();

    sessionPinEl.textContent = info.pin;
    polAuto.classList.toggle('btn-invert', info.policy === 'auto');
    polManual.classList.toggle('btn-invert', info.policy === 'manual');

    permScreen.classList.toggle('btn-invert', info.permissions.screen);
    permScreen.textContent = `SCREEN: ${info.permissions.screen ? 'ON' : 'OFF'}`;
    permMouse.classList.toggle('btn-invert', info.permissions.mouse);
    permMouse.textContent = `MOUSE: ${info.permissions.mouse ? 'ON' : 'OFF'}`;
    permKb.classList.toggle('btn-invert', info.permissions.keyboard);
    permKb.textContent = `KB: ${info.permissions.keyboard ? 'ON' : 'OFF'}`;
    permEco.classList.toggle('btn-active', info.permissions.eco);
    permEco.textContent = `ECO: ${info.permissions.eco ? 'LOCKED' : 'AUTO'}`;
    permAwake.classList.toggle('btn-invert', info.permissions.awake);
    permAwake.textContent = `KEEP AWAKE 24/7: ${info.permissions.awake ? 'ON' : 'OFF'}`;

    fwNotice.style.display = activeTab === 'local' && !info.firewall_ready ? 'block' : 'none';

    fwStatePill.textContent = info.firewall_ready ? 'TERBUKA' : 'TERTUTUP';
    fwStatePill.className = info.firewall_ready ? 'pill live' : 'pill warn';
    btnFwOn.classList.toggle('btn-invert', info.firewall_ready);
    btnFwOff.classList.toggle('btn-accent', !info.firewall_ready);

    if (!info.tailscale_installed) {
      tsStatePill.textContent = 'NOT INSTALLED';
      tsStatePill.className = 'pill warn';
      btnTsOn.disabled = true;
      btnTsOff.disabled = true;
      btnTsOn.classList.remove('btn-invert');
      btnTsOff.classList.remove('btn-accent');
    } else if (info.tailscale_ips.length > 0) {
      tsStatePill.textContent = `ON (${info.tailscale_ips[0]})`;
      tsStatePill.className = 'pill live';
      btnTsOn.classList.add('btn-invert');
      btnTsOff.classList.remove('btn-accent');
    } else {
      tsStatePill.textContent = 'OFF';
      tsStatePill.className = 'pill warn';
      btnTsOn.classList.remove('btn-invert');
      btnTsOff.classList.add('btn-accent');
    }

    const now = Date.now();
    if (lastBytes >= 0 && info.bytes_sent >= lastBytes) {
      const dtSec = Math.max(0.5, (now - lastCheckTime) / 1000);
      const kbps = Math.round((info.bytes_sent - lastBytes) / 1024 / dtSec);
      dataPill.textContent = `${kbps} KB/S · ${formatData(info.bytes_sent)}`;
    } else {
      dataPill.textContent = `0 KB/S · ${formatData(info.bytes_sent)}`;
    }
    lastBytes = info.bytes_sent;
    lastCheckTime = now;

    const ips = activeTab === 'local' ? info.lan_ips : info.tailscale_ips;
    let activeIp = '';
    if (activeTab === 'local') {
      if (!ips.includes(selectedLanIp)) selectedLanIp = ips[0] || '';
      activeIp = selectedLanIp;
      netPill.textContent = activeIp ? `LAN: READY (${activeIp})` : 'LAN: NO WI-FI';
      netPill.className = activeIp ? 'pill live' : 'pill warn';
    } else {
      if (!ips.includes(selectedTsIp)) selectedTsIp = ips[0] || '';
      activeIp = selectedTsIp;
      netPill.textContent = activeIp ? `TAILSCALE: ON (${activeIp})` : 'TAILSCALE: OFF';
      netPill.className = activeIp ? 'pill live' : 'pill warn';
    }

    ipChips.innerHTML = '';
    ips.forEach((ip) => {
      const chip = document.createElement('button');
      chip.className = `btn btn-xs mono ${ip === activeIp ? 'btn-invert' : ''}`;
      chip.textContent = ip;
      chip.onclick = () => {
        if (activeTab === 'local') selectedLanIp = ip;
        else selectedTsIp = ip;
        renderState(info);
      };
      ipChips.appendChild(chip);
    });

      if (activeTab === 'local') {
      const targetHost = activeIp || '127.0.0.1';
      const url = `${info.scheme}://${targetHost}:${info.port}/?pin=${info.pin}`;
      pairingUrlEl.textContent = activeIp.startsWith('10.')
        ? `${url}\n(Tips: Hotspot HP Android sering memblokir IP 10.x. Gunakan tab INTERNET Tailscale, Hotspot dari Laptop, atau Wi-Fi Router sama.)`
        : url;
      if (url !== lastRenderedUrl) {
        lastRenderedUrl = url;
        qrBox.innerHTML = renderQrSvg(url);
      }
    } else if (!activeIp) {
      lastRenderedUrl = '';
      pairingUrlEl.textContent = 'Tailscale belum terdeteksi (IP 100.x.y.z belum aktif).';
      qrBox.innerHTML = `
        <div class="mono" style="font-size: 11px; line-height: 1.5; padding: 10px; text-align: left; color: #0a0a0a;">
          <strong>MODE INTERNET (TAILSCALE + ECO):</strong><br/>
          1. Install Tailscale: <code>winget install Tailscale.Tailscale</code><br/>
          2. Login dengan akun yang sama di Laptop & HP.<br/>
          3. QR Code internet muncul otomatis di sini.
        </div>
      `;
    } else {
      const url = `${info.scheme}://${activeIp}:${info.port}/?pin=${info.pin}&mode=eco`;
      pairingUrlEl.textContent = url;
      if (url !== lastRenderedUrl) {
        lastRenderedUrl = url;
        qrBox.innerHTML = renderQrSvg(url);
      }
    }

    // Pending approval queue (Manual Gate)
    pendingListEl.innerHTML = '';
    info.pending.forEach((req) => {
      const card = document.createElement('div');
      card.className = 'gate-device-card';
      card.innerHTML = `
        <div>
          <div style="font-weight: 700; font-size: 12px;">PENDING APPROVAL // ${esc(req.device)}</div>
          <div class="mono" style="font-size: 11px; color: var(--muted);">IP: ${esc(req.ip)}</div>
        </div>
        <div style="display: flex; gap: 6px;">
          <button class="btn btn-xs btn-active" data-approve="${esc(req.id)}">APPROVE</button>
          <button class="btn btn-xs btn-accent" data-deny="${esc(req.id)}">DENY</button>
        </div>
      `;
      card.querySelector('[data-approve]')?.addEventListener('click', async () => {
        await fetch(`/api/approve?id=${encodeURIComponent(req.id)}`, { method: 'POST' });
        await refreshInfo();
      });
      card.querySelector('[data-deny]')?.addEventListener('click', async () => {
        await fetch(`/api/deny?id=${encodeURIComponent(req.id)}`, { method: 'POST' });
        await refreshInfo();
      });
      pendingListEl.appendChild(card);
    });

    // Connected phones
    activeCountEl.textContent = `${info.active_session ? 1 : 0} ACTIVE`;
    btnRotate.disabled = info.active_session;
    btnRotate.textContent = info.active_session ? '🔒 PIN LOCKED' : '↻ ROTATE PIN';
    if (info.active_session && info.connected) {
      connectedListEl.innerHTML = '';
      const card = document.createElement('div');
      card.className = 'gate-device-card';
      card.innerHTML = `
        <div>
          <div style="font-weight: 700; font-size: 12px;">● ${esc(info.connected.device)}</div>
          <div class="mono" style="font-size: 11px; color: var(--muted);">IP: ${esc(info.connected.ip)} · ${formatData(info.bytes_sent)}</div>
        </div>
        <button class="btn btn-xs btn-accent" id="btn-kick-active">DISCONNECT</button>
      `;
      card.querySelector('#btn-kick-active')?.addEventListener('click', async () => {
        await fetch('/api/disconnect', { method: 'POST' });
        await refreshInfo();
      });
      connectedListEl.appendChild(card);
    } else {
      connectedListEl.innerHTML = `
        <div class="mono gate-empty">NO DEVICE LINKED. SCAN QR OR OPEN THE URL ON PHONE CHROME.</div>
      `;
    }

    // Trusted devices list (permanent token per HP)
    trustedCountEl.textContent = String(info.trusted_devices.length);
    if (info.trusted_devices.length === 0) {
      trustedListEl.innerHTML = `<div class="mono gate-empty">BELUM ADA PERANGKAT TERSIMPAN.</div>`;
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
          <button class="btn btn-xs btn-accent" data-revoke="${esc(dev.id)}">REVOKE</button>
        `;
        card.querySelector('[data-revoke]')?.addEventListener('click', async () => {
          await fetch(`/api/revoke-device?id=${encodeURIComponent(dev.id)}`, { method: 'POST' });
          await refreshInfo();
        });
        trustedListEl.appendChild(card);
      });
    }
  };

  const refreshInfo = async () => {
    try {
      const res = await fetch('/api/host-info');
      if (!res.ok) return;
      const data = (await res.json()) as HostInfo;
      renderState(data);
    } catch {}
  };

  tabLocal.addEventListener('click', () => {
    activeTab = 'local';
    if (latestInfo) renderState(latestInfo);
  });
  tabInternet.addEventListener('click', () => {
    activeTab = 'internet';
    if (latestInfo) renderState(latestInfo);
  });

  document.getElementById('btn-rotate')?.addEventListener('click', async () => {
    await fetch('/api/rotate-token', { method: 'POST' });
    await refreshInfo();
  });

  document.getElementById('btn-revoke-all')?.addEventListener('click', async () => {
    await fetch('/api/revoke-all', { method: 'POST' });
    await refreshInfo();
  });

  btnCopy.addEventListener('click', async () => {
    const text = pairingUrlEl.textContent || '';
    if (!text.startsWith('http')) return;
    try {
      await navigator.clipboard.writeText(text);
      btnCopy.textContent = 'COPIED!';
      setTimeout(() => (btnCopy.textContent = 'COPY URL'), 1200);
    } catch {}
  });

  document.getElementById('btn-open-client')?.addEventListener('click', () => {
    if (!latestInfo) return;
    window.open(
      `${latestInfo.scheme}://127.0.0.1:${latestInfo.port}/?pin=${latestInfo.pin}`,
      '_blank'
    );
  });

  document.getElementById('btn-refresh')?.addEventListener('click', () => {
    void refreshInfo();
  });

  polAuto.addEventListener('click', async () => {
    await fetch('/api/policy?policy=auto', { method: 'POST' });
    await refreshInfo();
  });
  polManual.addEventListener('click', async () => {
    await fetch('/api/policy?policy=manual', { method: 'POST' });
    await refreshInfo();
  });

  permScreen.addEventListener('click', async () => {
    if (!latestInfo) return;
    await fetch(`/api/permissions?screen=${latestInfo.permissions.screen ? 0 : 1}`, {
      method: 'POST',
    });
    await refreshInfo();
  });
  permMouse.addEventListener('click', async () => {
    if (!latestInfo) return;
    await fetch(`/api/permissions?mouse=${latestInfo.permissions.mouse ? 0 : 1}`, {
      method: 'POST',
    });
    await refreshInfo();
  });
  permKb.addEventListener('click', async () => {
    if (!latestInfo) return;
    await fetch(`/api/permissions?keyboard=${latestInfo.permissions.keyboard ? 0 : 1}`, {
      method: 'POST',
    });
    await refreshInfo();
  });
  permEco.addEventListener('click', async () => {
    if (!latestInfo) return;
    await fetch(`/api/permissions?eco=${latestInfo.permissions.eco ? 0 : 1}`, {
      method: 'POST',
    });
    await refreshInfo();
  });
  permAwake.addEventListener('click', async () => {
    if (!latestInfo) return;
    await fetch(`/api/permissions?awake=${latestInfo.permissions.awake ? 0 : 1}`, {
      method: 'POST',
    });
    await refreshInfo();
  });

  let netCtrlBusy = false;
  const runNetControl = async (endpoint: string, busyLabel: string) => {
    if (netCtrlBusy) return;
    netCtrlBusy = true;
    btnFwOn.disabled = true;
    btnFwOff.disabled = true;
    btnTsOn.disabled = true;
    btnTsOff.disabled = true;
    netCtrlMsg.style.display = 'block';
    netCtrlMsg.textContent = busyLabel;

    try {
      const res = await fetch(endpoint, { method: 'POST' });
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
          netCtrlMsg.innerHTML = `${errText}<br/><a href="${esc(data.auth_url)}" target="_blank" rel="noopener noreferrer" style="color: var(--active); font-weight: 700;">BUKA LOGIN TAILSCALE</a>`;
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
      await refreshInfo();
    }
  };

  btnFwOn.addEventListener('click', () => {
    void runNetControl('/api/firewall?action=on', 'MENGAKTIFKAN FIREWALL LAN PORT 8080...');
  });
  btnFwOff.addEventListener('click', () => {
    void runNetControl('/api/firewall?action=off', 'MENUTUP FIREWALL LAN PORT 8080...');
  });
  btnTsOn.addEventListener('click', () => {
    void runNetControl('/api/tailscale?action=on', 'MENGAKTIFKAN TAILSCALE VPN...');
  });
  btnTsOff.addEventListener('click', () => {
    void runNetControl('/api/tailscale?action=off', 'MENUTUP TAILSCALE VPN...');
  });

  void refreshInfo();
  window.setInterval(() => void refreshInfo(), 1800);
}
