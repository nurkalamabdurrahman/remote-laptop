use std::env;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

use rand::RngCore;
use windows::Win32::Foundation::{ERROR_BUFFER_OVERFLOW, FILETIME};
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_INCLUDE_PREFIX, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::GetSystemTimes;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostSysTelemetry {
    pub cpu_pct: u8,
    pub ram_pct: u8,
    pub batt_pct: u8,
    pub charging: bool,
}

pub struct SystemMonitor {
    prev_idle: u64,
    prev_kernel: u64,
    prev_user: u64,
    initialized: bool,
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

impl SystemMonitor {
    pub fn new() -> Self {
        Self {
            prev_idle: 0,
            prev_kernel: 0,
            prev_user: 0,
            initialized: false,
        }
    }

    pub fn sample(&mut self) -> HostSysTelemetry {
        let mut cpu_pct = 0u8;
        let mut ram_pct = 0u8;
        let mut batt_pct = 255u8;
        let mut charging = false;

        unsafe {
            let mut idle = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            if GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_ok() {
                let i = filetime_to_u64(idle);
                let k = filetime_to_u64(kernel);
                let u = filetime_to_u64(user);
                if self.initialized {
                    let di = i.saturating_sub(self.prev_idle);
                    let dk = k.saturating_sub(self.prev_kernel);
                    let du = u.saturating_sub(self.prev_user);
                    let total = dk.saturating_add(du);
                    if total > 0 {
                        let busy = total.saturating_sub(di);
                        cpu_pct = ((busy * 100) / total).min(100) as u8;
                    }
                } else {
                    self.initialized = true;
                }
                self.prev_idle = i;
                self.prev_kernel = k;
                self.prev_user = u;
            }

            let mut mem = MEMORYSTATUSEX {
                dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
                ..Default::default()
            };
            if GlobalMemoryStatusEx(&mut mem).is_ok() {
                ram_pct = mem.dwMemoryLoad.min(100) as u8;
            }

            let mut pwr = SYSTEM_POWER_STATUS::default();
            if GetSystemPowerStatus(&mut pwr).is_ok() {
                batt_pct = if pwr.BatteryLifePercent <= 100 {
                    pwr.BatteryLifePercent
                } else {
                    255
                };
                charging = pwr.ACLineStatus == 1;
            }
        }

        HostSysTelemetry {
            cpu_pct,
            ram_pct,
            batt_pct,
            charging,
        }
    }
}

pub fn remote_files_dir() -> PathBuf {
    if let Ok(profile) = env::var("USERPROFILE") {
        let p = PathBuf::from(profile).join("Downloads").join("RemoteLaptop");
        if fs::create_dir_all(&p).is_ok() {
            return p;
        }
    }
    let fallback = app_data_dir().join("SharedFiles");
    let _ = fs::create_dir_all(&fallback);
    fallback
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindMode {
    Local,
    Internet,
    Both,
}

impl BindMode {
    pub fn as_str(self) -> &'static str {
        match self {
            BindMode::Local => "local",
            BindMode::Internet => "internet",
            BindMode::Both => "both",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkSnapshot {
    pub usb_ips: Vec<Ipv4Addr>,
    pub lan_ips: Vec<Ipv4Addr>,
    pub tailscale_ips: Vec<Ipv4Addr>,
    pub ipv6_ips: Vec<Ipv6Addr>,
}

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub mode: BindMode,
    pub open_browser: bool,
    pub tray_mode: bool,
    pub port: u16,
    pub auth_token: String,
    pub session_pin: String,
    pub max_fps: u8,
    pub default_quality: u8,
    pub tls_cert: Option<String>,
    pub tls_key: Option<String>,
    pub public_host: Option<String>,
    pub ice_servers: Vec<String>,
    pub bind_addrs: Vec<SocketAddr>,
    pub usb_ips: Vec<Ipv4Addr>,
    pub lan_ips: Vec<Ipv4Addr>,
    pub tailscale_ips: Vec<Ipv4Addr>,
    pub ipv6_ips: Vec<Ipv6Addr>,
}

pub fn is_global_unicast_ipv6(ip: Ipv6Addr) -> bool {
    let seg = ip.segments();
    // 2000::/3 global unicast (exclude loopback, link-local fe80::/10, ULA fc00::/7, multicast ff00::/8)
    (seg[0] & 0xe000) == 0x2000 && !ip.is_loopback() && !ip.is_unspecified()
}

pub fn generate_pin_6() -> String {
    let mut bytes = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut bytes);
    let n = u32::from_le_bytes(bytes) % 1_000_000;
    format!("{n:06}")
}

fn has_firewall_rule(name: &str) -> bool {
    let arg = format!("name={name}");
    std::process::Command::new("netsh")
        .args(["advfirewall", "firewall", "show", "rule", &arg])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn check_firewall_rule_exists(port: u16) -> bool {
    let udp_port = port.saturating_add(1);
    let udp_rule = format!("RemoteLaptop-UDP-{udp_port}");
    if !has_firewall_rule("RemoteLaptop-8080") || !has_firewall_rule(&udp_rule) {
        return false;
    }

    // Windows Defender often auto-creates a Public profile "Block" rule named "remote-laptop"
    // that overrides custom Allow rules on Wi-Fi / Hotspot.
    let has_app_block = std::process::Command::new("netsh")
        .args(["advfirewall", "firewall", "show", "rule", "name=remote-laptop"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| {
            o.status.success()
                && String::from_utf8_lossy(&o.stdout)
                    .to_ascii_lowercase()
                    .contains("block")
        })
        .unwrap_or(false);

    !has_app_block
}

fn run_netsh(args: &[&str]) -> Result<(), String> {
    let out = std::process::Command::new("netsh")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Gagal menjalankan netsh: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let msg = format!("{} {}", stdout.trim(), stderr.trim()).trim().to_owned();
        Err(if msg.is_empty() {
            "Perintah netsh ditolak".to_owned()
        } else {
            msg
        })
    }
}

pub fn configure_firewall(enable: bool, port: u16) -> Result<String, String> {
    let https_port = if port == 8080 {
        8443
    } else {
        port.saturating_add(1000)
    };
    let udp_port = port.saturating_add(1);
    let udp_rule = format!("RemoteLaptop-UDP-{udp_port}");
    if enable {
        let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", "name=remote-laptop"]);
        let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", "name=RemoteLaptop-8080"]);
        let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", "name=RemoteLaptop-8443"]);
        let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", "name=RemoteLaptop-UDP-8081"]);
        let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", &format!("name={udp_rule}")]);
        let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", "name=RemoteLaptop-App"]);

        let port_arg = format!("localport={port}");
        if run_netsh(&[
            "advfirewall",
            "firewall",
            "add",
            "rule",
            "name=RemoteLaptop-8080",
            "dir=in",
            "action=allow",
            "protocol=TCP",
            &port_arg,
            "profile=any",
        ])
        .is_err()
        {
            return Err(
                "Gagal mengaktifkan Firewall (butuh izin Administrator — jalankan via start-remote.bat)".to_owned(),
            );
        }

        let https_port_arg = format!("localport={https_port}");
        let _ = run_netsh(&[
            "advfirewall",
            "firewall",
            "add",
            "rule",
            "name=RemoteLaptop-8443",
            "dir=in",
            "action=allow",
            "protocol=TCP",
            &https_port_arg,
            "profile=any",
        ]);

        let udp_port_arg = format!("localport={udp_port}");
        let _ = run_netsh(&[
            "advfirewall",
            "firewall",
            "add",
            "rule",
            &format!("name={udp_rule}"),
            "dir=in",
            "action=allow",
            "protocol=UDP",
            &udp_port_arg,
            "profile=any",
        ]);

        if let Ok(exe) = std::env::current_exe() {
            let prog_arg = format!("program={}", exe.display());
            let _ = run_netsh(&[
                "advfirewall",
                "firewall",
                "add",
                "rule",
                "name=RemoteLaptop-App",
                "dir=in",
                "action=allow",
                &prog_arg,
                "profile=any",
            ]);
        }

        Ok(format!("Firewall LAN port TCP {port}/{https_port} + UDP {udp_port} diaktifkan"))
    } else {
        let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", "name=RemoteLaptop-8080"]);
        let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", "name=RemoteLaptop-8443"]);
        let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", "name=RemoteLaptop-UDP-8081"]);
        let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", &format!("name={udp_rule}")]);
        let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", "name=RemoteLaptop-App"]);
        if has_firewall_rule("RemoteLaptop-8080") || has_firewall_rule(&udp_rule) {
            return Err(
                "Gagal menutup Firewall (butuh izin Administrator — jalankan via start-remote.bat)".to_owned(),
            );
        }
        Ok(format!("Firewall LAN port TCP {port}/{https_port} + UDP {udp_port} ditutup"))
    }
}

pub fn find_tailscale_exe() -> Option<PathBuf> {
    const CANDIDATES: &[&str] = &[
        r"C:\Program Files\Tailscale\tailscale.exe",
        r"C:\Program Files (x86)\Tailscale\tailscale.exe",
    ];
    for c in CANDIDATES {
        let p = PathBuf::from(c);
        if p.exists() {
            return Some(p);
        }
    }
    let ok = std::process::Command::new("tailscale")
        .arg("--version")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if ok {
        Some(PathBuf::from("tailscale"))
    } else {
        None
    }
}

pub fn check_tailscale_installed() -> bool {
    find_tailscale_exe().is_some()
}

pub fn extract_login_url(output: &str) -> Option<String> {
    for token in output.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | '.' | ';' | ')' | ']'));
        if trimmed.starts_with("https://login.tailscale.com/") {
            return Some(trimmed.to_owned());
        }
    }
    None
}

pub(crate) fn extract_tailscale_backend_state(json: &str) -> Option<String> {
    let key = "\"BackendState\"";
    let idx = json.find(key)?;
    let rest = &json[idx + key.len()..];
    let colon = rest.find(':')?;
    let after_colon = &rest[colon + 1..];
    let q1 = after_colon.find('"')?;
    let val_rest = &after_colon[q1 + 1..];
    let q2 = val_rest.find('"')?;
    Some(val_rest[..q2].trim().to_owned())
}

fn query_tailscale_backend_state(exe: &Path) -> Option<String> {
    let out = std::process::Command::new(exe)
        .args(["status", "--json"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    extract_tailscale_backend_state(&stdout)
}

fn ensure_tailscale_gui_running(ts_exe: &Path) {
    let ipn = ts_exe.with_file_name("tailscale-ipn.exe");
    if !ipn.exists() {
        return;
    }
    let sysroot = env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    let tasklist = PathBuf::from(sysroot).join("System32").join("tasklist.exe");
    let already_running = std::process::Command::new(tasklist)
        .args(["/FI", "IMAGENAME eq tailscale-ipn.exe", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .to_ascii_lowercase()
                .contains("tailscale-ipn.exe")
        })
        .unwrap_or(false);
    if !already_running {
        let _ = std::process::Command::new(ipn).spawn();
    }
}

pub fn configure_tailscale(enable: bool) -> Result<String, (String, Option<String>)> {
    let Some(exe) = find_tailscale_exe() else {
        return Err((
            "Tailscale belum terinstall (winget install Tailscale.Tailscale)".to_owned(),
            None,
        ));
    };

    if enable {
        let mut st = query_tailscale_backend_state(&exe);
        if st.is_none() || st.as_deref() == Some("NoState") {
            ensure_tailscale_gui_running(&exe);
            for _ in 0..15 {
                std::thread::sleep(std::time::Duration::from_millis(400));
                st = query_tailscale_backend_state(&exe);
                if matches!(
                    st.as_deref(),
                    Some(s) if !s.is_empty() && s != "NoState"
                ) {
                    break;
                }
            }
        }
        if st.as_deref() == Some("Running") {
            return Ok("Tailscale diaktifkan".to_owned());
        }
    }

    let args: &[&str] = if enable { &["up", "--timeout=12s"] } else { &["down"] };
    let out = std::process::Command::new(&exe)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| (format!("Gagal menjalankan Tailscale: {e}"), None))?;

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let combined = format!("{} {}", stdout.trim(), stderr.trim()).trim().to_owned();

    if out.status.success() {
        Ok(if enable {
            "Tailscale diaktifkan".to_owned()
        } else {
            "Tailscale ditutup".to_owned()
        })
    } else {
        let login_url = if enable {
            extract_login_url(&combined)
        } else {
            None
        };
        let lower = combined.to_ascii_lowercase();
        let after_state = if enable {
            query_tailscale_backend_state(&exe)
        } else {
            None
        };
        let msg = if enable
            && (after_state.as_deref() == Some("NoState")
                || lower.contains("nostate")
                || lower.contains("access is denied"))
        {
            "Tailscale masih belum siap (NoState). Buka ikon Tailscale di System Tray Windows untuk inisialisasi/login, atau jalankan Host sebagai Administrator."
                .to_owned()
        } else if combined.is_empty() {
            if enable {
                "Gagal mengaktifkan Tailscale".to_owned()
            } else {
                "Gagal menutup Tailscale".to_owned()
            }
        } else {
            combined
        };
        Err((msg, login_url))
    }
}

pub fn generate_hex_token_32() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    let mut out = String::with_capacity(32);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn app_data_dir() -> PathBuf {
    if let Ok(exe) = env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            // When run from <repo>/host-agent/target/{debug,release}/remote-laptop.exe,
            // store .env, .trusted_devices, and certs/ at <repo> so there is one source of truth.
            let is_target_profile = exe_dir
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case("release") || n.eq_ignore_ascii_case("debug"))
                .unwrap_or(false);
            if is_target_profile {
                if let Some(target_dir) = exe_dir.parent() {
                    if target_dir
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.eq_ignore_ascii_case("target"))
                        .unwrap_or(false)
                    {
                        if let Some(host_dir) = target_dir.parent() {
                            if let Some(repo_dir) = host_dir.parent() {
                                if host_dir.join("Cargo.toml").exists()
                                    && repo_dir.join("start-remote.bat").exists()
                                {
                                    return repo_dir.to_path_buf();
                                }
                            }
                        }
                    }
                }
            }
            if exe_dir.join(".portable").exists() {
                return exe_dir.to_path_buf();
            }
        }
    }
    if let Ok(local_app_data) = env::var("LOCALAPPDATA") {
        let dir = PathBuf::from(local_app_data).join("RemoteLaptop");
        if fs::create_dir_all(&dir).is_ok() {
            return dir;
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            return exe_dir.to_path_buf();
        }
    }
    env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn append_app_log(msg: &str) {
    use std::io::Write;
    let log_path = app_data_dir().join("app.log");
    const MAX_LOG_BYTES: u64 = 1_048_576;
    if let Ok(meta) = fs::metadata(&log_path) {
        if meta.len() > MAX_LOG_BYTES {
            let _ = fs::write(&log_path, "");
        }
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        let _ = writeln!(f, "[{secs}] {msg}");
    }
}

fn upsert_env_content(existing: &str, key: &str, value: &str) -> String {
    let prefix = format!("{key}=");
    let mut next = String::new();
    let mut replaced = false;
    for line in existing.lines() {
        if line.trim_start().starts_with(&prefix) {
            next.push_str(&format!("{key}={value}\n"));
            replaced = true;
        } else {
            next.push_str(line);
            next.push('\n');
        }
    }
    if !replaced {
        next.push_str(&format!("{key}={value}\n"));
    }
    next
}

pub fn save_env_key(key: &str, value: &str) {
    let dir = app_data_dir();
    let env_path = dir.join(".env");
    let tmp_path = dir.join(".env.tmp");
    let existing = fs::read_to_string(&env_path).unwrap_or_default();
    let next = upsert_env_content(&existing, key, value);
    if fs::write(&tmp_path, &next).is_ok() {
        if fs::rename(&tmp_path, &env_path).is_err() {
            let _ = fs::remove_file(&tmp_path);
            let _ = fs::write(&env_path, &next);
        }
    } else {
        let _ = fs::write(&env_path, &next);
    }
}

pub fn save_env_token(token: &str) {
    save_env_key("AUTH_TOKEN", token);
}

pub fn save_env_pin(pin: &str) {
    save_env_key("SESSION_PIN", pin);
}

fn ensure_env_token() -> String {
    if let Ok(tok) = env::var("AUTH_TOKEN") {
        let trimmed = tok.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }

    let token = generate_hex_token_32();
    save_env_token(&token);
    token
}

fn ensure_env_pin() -> String {
    if let Ok(pin) = env::var("SESSION_PIN") {
        let trimmed = pin.trim();
        if trimmed.len() == 6 && trimmed.chars().all(|c| c.is_ascii_digit()) {
            return trimmed.to_owned();
        }
    }

    let pin = generate_pin_6();
    save_env_pin(&pin);
    pin
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedDevice {
    pub id: String,
    pub token: String,
    pub device_name: String,
    pub ip: String,
}

fn clean_tsv_field(s: &str) -> String {
    s.chars()
        .filter(|c| *c != '\t' && *c != '\n' && *c != '\r')
        .collect()
}

pub fn load_trusted_devices() -> Vec<TrustedDevice> {
    let path = app_data_dir().join(".trusted_devices");
    let raw = fs::read_to_string(path).unwrap_or_default();
    let mut out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(4, '\t');
        let id = parts.next().unwrap_or("").trim();
        let token = parts.next().unwrap_or("").trim();
        let device_name = parts.next().unwrap_or("Phone Chrome").trim();
        let ip = parts.next().unwrap_or("").trim();
        if !id.is_empty() && !token.is_empty() {
            out.push(TrustedDevice {
                id: id.to_owned(),
                token: token.to_owned(),
                device_name: if device_name.is_empty() {
                    "Phone Chrome".to_owned()
                } else {
                    device_name.to_owned()
                },
                ip: ip.to_owned(),
            });
        }
    }
    out
}

pub fn save_trusted_devices(devices: &[TrustedDevice]) {
    let mut buf = String::new();
    for d in devices.iter().take(30) {
        buf.push_str(&clean_tsv_field(&d.id));
        buf.push('\t');
        buf.push_str(&clean_tsv_field(&d.token));
        buf.push('\t');
        buf.push_str(&clean_tsv_field(&d.device_name));
        buf.push('\t');
        buf.push_str(&clean_tsv_field(&d.ip));
        buf.push('\n');
    }
    let dir = app_data_dir();
    let tmp_path = dir.join(".trusted_devices.tmp");
    let dst_path = dir.join(".trusted_devices");
    if fs::write(&tmp_path, &buf).is_ok() {
        let _ = fs::rename(&tmp_path, &dst_path);
    }
}

pub fn is_tailscale_ipv4(ip: Ipv4Addr) -> bool {
    let oct = ip.octets();
    oct[0] == 100 && (64..=127).contains(&oct[1])
}

pub fn is_private_lan_ipv4(ip: Ipv4Addr) -> bool {
    let oct = ip.octets();
    oct[0] == 10
        || (oct[0] == 172 && (16..=31).contains(&oct[1]))
        || (oct[0] == 192 && oct[1] == 168)
}

pub fn is_virtual_adapter_name(name_lower: &str) -> bool {
    const BLOCKLIST: &[&str] = &[
        "virtualbox",
        "vmware",
        "vethernet",
        "hyper-v",
        "wsl",
        "docker",
        "zerotier",
        "radmin",
        "hamachi",
        "vbox",
        "loopback",
        "pseudo",
        "bluetooth",
        "npcap",
    ];
    BLOCKLIST.iter().any(|kw| name_lower.contains(kw))
}

pub fn score_lan_interface(name_lower: &str, ip: Ipv4Addr) -> i32 {
    const BOOST: &[&str] = &["wi-fi", "wifi", "wlan", "wireless", "ethernet", "lan"];
    let mut score = 50;
    if BOOST.iter().any(|kw| name_lower.contains(kw)) {
        score += 40;
    }
    if is_virtual_adapter_name(name_lower) || name_lower.contains("tailscale") {
        score -= 80;
    }
    let oct = ip.octets();
    if oct[0] == 169 && oct[1] == 254 {
        score -= 100;
    } else if oct[0] == 192 && oct[1] == 168 && oct[2] == 100 {
        score -= 50;
    } else if oct[0] == 192 && oct[1] == 168 && matches!(oct[2], 0 | 1 | 137) {
        score += 20;
    } else if oct[0] == 10 || oct[0] == 172 {
        score += 10;
    }
    score
}

pub fn is_usb_tether_adapter(name_lower: &str, ip: Ipv4Addr) -> bool {
    if is_virtual_adapter_name(name_lower) || name_lower.contains("tailscale") {
        return false;
    }
    const USB_KEYS: &[&str] = &[
        "rndis",
        "remote ndis",
        "usb ethernet",
        "usb networking",
        "android",
        "tether",
        "apple mobile device ethernet",
        "usb-to-ethernet",
    ];
    if USB_KEYS.iter().any(|kw| name_lower.contains(kw)) {
        return true;
    }
    let oct = ip.octets();
    oct[0] == 192 && oct[1] == 168 && oct[2] == 42
}

pub fn detect_network_ips() -> NetworkSnapshot {
    let mut usb_ips: Vec<Ipv4Addr> = Vec::new();
    let mut lan_candidates: Vec<(i32, Ipv4Addr)> = Vec::new();
    let mut tailscale_ips: Vec<Ipv4Addr> = Vec::new();
    let mut ipv6_ips: Vec<Ipv6Addr> = Vec::new();
    let mut buf_len: u32 = 32 * 1024;
    let mut buf = vec![0u8; buf_len as usize];

    unsafe {
        let ret = GetAdaptersAddresses(
            AF_UNSPEC.0 as u32,
            GAA_FLAG_INCLUDE_PREFIX,
            None,
            Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut buf_len,
        );
        if ret == ERROR_BUFFER_OVERFLOW.0 {
            buf.resize(buf_len as usize, 0);
            let ret2 = GetAdaptersAddresses(
                AF_UNSPEC.0 as u32,
                GAA_FLAG_INCLUDE_PREFIX,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut buf_len,
            );
            if ret2 != 0 {
                return NetworkSnapshot::default();
            }
        } else if ret != 0 {
            return NetworkSnapshot::default();
        }

        let mut adapter = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !adapter.is_null() {
            // IfOperStatusUp == 1
            if (*adapter).OperStatus.0 == 1 {
                let friendly = (*adapter).FriendlyName.to_string().unwrap_or_default();
                let desc = (*adapter).Description.to_string().unwrap_or_default();
                let combined = format!("{friendly} {desc}").to_ascii_lowercase();
                let virtual_iface = is_virtual_adapter_name(&combined);

                let mut unicast = (*adapter).FirstUnicastAddress;
                while !unicast.is_null() {
                    let sa = (*unicast).Address.lpSockaddr;
                    if !sa.is_null() {
                        if (*sa).sa_family == AF_INET {
                            let sin = &*(sa as *const SOCKADDR_IN);
                            let raw = u32::from_be(sin.sin_addr.S_un.S_addr);
                            let ip = Ipv4Addr::from(raw);
                            if is_tailscale_ipv4(ip) {
                                if !tailscale_ips.contains(&ip) {
                                    tailscale_ips.push(ip);
                                }
                            } else if !virtual_iface && is_private_lan_ipv4(ip) {
                                if is_usb_tether_adapter(&combined, ip) {
                                    if !usb_ips.contains(&ip) {
                                        usb_ips.push(ip);
                                    }
                                } else {
                                    let score = score_lan_interface(&combined, ip);
                                    if score >= 0
                                        && !lan_candidates.iter().any(|(_, existing)| *existing == ip)
                                    {
                                        lan_candidates.push((score, ip));
                                    }
                                }
                            }
                        } else if (*sa).sa_family == AF_INET6 && !virtual_iface {
                            let sin6 = &*(sa as *const SOCKADDR_IN6);
                            let bytes = sin6.sin6_addr.u.Byte;
                            let ip6 = Ipv6Addr::from(bytes);
                            if is_global_unicast_ipv6(ip6) && !ipv6_ips.contains(&ip6) {
                                ipv6_ips.push(ip6);
                            }
                        }
                    }
                    unicast = (*unicast).Next;
                }
            }
            adapter = (*adapter).Next;
        }
    }

    lan_candidates.sort_by(|a, b| b.0.cmp(&a.0));
    let lan_ips = lan_candidates.into_iter().map(|(_, ip)| ip).collect();

    NetworkSnapshot {
        usb_ips,
        lan_ips,
        tailscale_ips,
        ipv6_ips,
    }
}

pub fn build_bind_addrs(mode: BindMode, port: u16, net: &NetworkSnapshot) -> Vec<SocketAddr> {
    if matches!(mode, BindMode::Local | BindMode::Both) {
        return vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port)];
    }
    let mut addrs = vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)];
    for ip in &net.tailscale_ips {
        let sa = SocketAddr::new(IpAddr::V4(*ip), port);
        if !addrs.contains(&sa) {
            addrs.push(sa);
        }
    }
    addrs
}

fn parse_cli_flags() -> (BindMode, bool, bool) {
    let mut mode = BindMode::Both;
    let mut open_browser = env::var("NO_OPEN_BROWSER").map(|v| v != "1").unwrap_or(true);
    let mut tray_mode = env::var("NO_TRAY").map(|v| v != "1").unwrap_or(true);
    for arg in env::args().skip(1) {
        match arg.as_str() {
            "--mode=local" => mode = BindMode::Local,
            "--mode=internet" => mode = BindMode::Internet,
            "--mode=both" => mode = BindMode::Both,
            "--no-open" => open_browser = false,
            "--tray" => tray_mode = true,
            "--no-tray" => tray_mode = false,
            _ => {}
        }
    }
    (mode, open_browser, tray_mode)
}

pub fn load_config() -> AppConfig {
    let _ = dotenvy::from_path(app_data_dir().join(".env"));
    let (mode, open_browser, tray_mode) = parse_cli_flags();

    let port = env::var("PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(8080);

    let max_fps = env::var("MAX_FPS")
        .ok()
        .and_then(|v| v.parse::<u8>().ok())
        .unwrap_or(18)
        .clamp(5, 60);

    let default_quality = env::var("DEFAULT_QUALITY")
        .ok()
        .and_then(|v| v.parse::<u8>().ok())
        .unwrap_or(50)
        .clamp(25, 95);

    let tls_cert = env::var("TLS_CERT")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && Path::new(s).exists());
    let tls_key = env::var("TLS_KEY")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && Path::new(s).exists());

    let public_host = env::var("PUBLIC_HOST")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let ice_servers = env::var("ICE_SERVERS")
        .ok()
        .map(|s| {
            s.split(',')
                .map(|x| x.trim().to_owned())
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let auth_token = ensure_env_token();
    let session_pin = ensure_env_pin();
    let net = detect_network_ips();
    let bind_addrs = build_bind_addrs(mode, port, &net);

    AppConfig {
        mode,
        open_browser,
        tray_mode,
        port,
        auth_token,
        session_pin,
        max_fps,
        default_quality,
        tls_cert,
        tls_key,
        public_host,
        ice_servers,
        bind_addrs,
        usb_ips: net.usb_ips,
        lan_ips: net.lan_ips,
        tailscale_ips: net.tailscale_ips,
        ipv6_ips: net.ipv6_ips,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ipv6_global_classifier() {
        assert!(is_global_unicast_ipv6("2001:4860:4860::8888".parse().unwrap()));
        assert!(is_global_unicast_ipv6("2404:8000:1000::1".parse().unwrap()));
        assert!(!is_global_unicast_ipv6("fe80::1".parse().unwrap()));
        assert!(!is_global_unicast_ipv6("fd00::1".parse().unwrap()));
        assert!(!is_global_unicast_ipv6("::1".parse().unwrap()));
        assert!(!is_global_unicast_ipv6("::".parse().unwrap()));
    }

    #[test]
    fn test_ip_classifiers() {
        assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 101, 42, 7)));
        assert!(!is_tailscale_ipv4(Ipv4Addr::new(10, 214, 31, 205)));

        assert!(is_private_lan_ipv4(Ipv4Addr::new(10, 214, 31, 205)));
        assert!(is_private_lan_ipv4(Ipv4Addr::new(192, 168, 1, 25)));
        assert!(is_private_lan_ipv4(Ipv4Addr::new(172, 16, 0, 10)));
        assert!(!is_private_lan_ipv4(Ipv4Addr::new(8, 8, 8, 8)));
    }

    #[test]
    fn test_virtual_adapter_filter() {
        assert!(is_virtual_adapter_name("virtualbox host-only network"));
        assert!(is_virtual_adapter_name("vethernet (wsl (hyper-v firewall))"));
        assert!(!is_virtual_adapter_name("wi-fi intel(r) wi-fi 6 ax201"));
    }

    #[test]
    fn test_generate_pin_6() {
        let pin = generate_pin_6();
        assert_eq!(pin.len(), 6);
        assert!(pin.chars().all(|c| c.is_ascii_digit()));
    }

    #[test]
    fn test_score_lan_interface() {
        let wifi_score = score_lan_interface("wi-fi intel(r) wi-fi 6", Ipv4Addr::new(192, 168, 1, 13));
        let vbox_score = score_lan_interface("virtualbox host-only network", Ipv4Addr::new(192, 168, 100, 10));
        assert!(wifi_score > vbox_score);
        assert!(vbox_score < 0);
    }

    #[test]
    fn test_app_data_dir_non_empty() {
        let dir = app_data_dir();
        assert!(dir.exists(), "app_data_dir should exist: {}", dir.display());
    }

    #[test]
    fn test_append_app_log_writes_line() {
        let marker = "test-append-app-log-ok";
        append_app_log(marker);
        let log_path = app_data_dir().join("app.log");
        assert!(log_path.exists(), "app.log should exist");
        let content = fs::read_to_string(&log_path).unwrap_or_default();
        assert!(content.contains(marker));
    }

    #[test]
    fn test_upsert_env_content_preserves_other_keys() {
        let orig = "AUTH_TOKEN=abc123\nSESSION_PIN=123456\n";
        let updated = upsert_env_content(orig, "SESSION_PIN", "654321");
        assert_eq!(updated, "AUTH_TOKEN=abc123\nSESSION_PIN=654321\n");
        let appended = upsert_env_content(updated.as_str(), "PORT", "8080");
        assert_eq!(appended, "AUTH_TOKEN=abc123\nSESSION_PIN=654321\nPORT=8080\n");
    }

    #[test]
    fn test_extract_login_url() {
        let sample = "To authenticate, visit:\n\n\thttps://login.tailscale.com/a/abc123def\n";
        assert_eq!(
            extract_login_url(sample).as_deref(),
            Some("https://login.tailscale.com/a/abc123def")
        );
        assert_eq!(extract_login_url("Tailscale is running."), None);
    }

    #[test]
    fn test_extract_tailscale_backend_state() {
        let sample = "{\n  \"BackendState\": \"NoState\",\n  \"Self\": {}\n}";
        assert_eq!(
            extract_tailscale_backend_state(sample).as_deref(),
            Some("NoState")
        );
        assert_eq!(
            extract_tailscale_backend_state("{\"BackendState\":\"Running\"}").as_deref(),
            Some("Running")
        );
        assert_eq!(extract_tailscale_backend_state("{}"), None);
    }

    #[test]
    fn test_system_monitor_samples_valid_ranges() {
        let mut mon = SystemMonitor::new();
        let s1 = mon.sample();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let s2 = mon.sample();
        assert!(s1.cpu_pct <= 100 && s2.cpu_pct <= 100);
        assert!(s1.ram_pct <= 100 && s2.ram_pct <= 100);
        assert!(s2.batt_pct <= 100 || s2.batt_pct == 255);
    }

    #[test]
    fn test_usb_tether_adapter_detection() {
        assert!(is_usb_tether_adapter(
            "ethernet 2 remote ndis based internet sharing device",
            Ipv4Addr::new(192, 168, 225, 10)
        ));
        assert!(is_usb_tether_adapter(
            "usb ethernet/rndis gadget",
            Ipv4Addr::new(10, 42, 0, 12)
        ));
        assert!(is_usb_tether_adapter(
            "ethernet 3",
            Ipv4Addr::new(192, 168, 42, 129)
        ));
        assert!(is_usb_tether_adapter(
            "apple mobile device ethernet",
            Ipv4Addr::new(172, 20, 10, 2)
        ));
        assert!(!is_usb_tether_adapter(
            "wi-fi intel(r) wi-fi 6 ax201",
            Ipv4Addr::new(192, 168, 1, 7)
        ));
        assert!(!is_usb_tether_adapter(
            "virtualbox host-only network",
            Ipv4Addr::new(192, 168, 42, 1)
        ));
        assert!(!is_usb_tether_adapter(
            "tailscale tunnel",
            Ipv4Addr::new(100, 87, 133, 98)
        ));
    }
}
