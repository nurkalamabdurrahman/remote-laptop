use std::env;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

use rand::RngCore;
use windows::Win32::Foundation::ERROR_BUFFER_OVERFLOW;
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GAA_FLAG_INCLUDE_PREFIX, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN};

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
    pub lan_ips: Vec<Ipv4Addr>,
    pub tailscale_ips: Vec<Ipv4Addr>,
}

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub mode: BindMode,
    pub open_browser: bool,
    pub port: u16,
    pub auth_token: String,
    pub session_pin: String,
    pub max_fps: u8,
    pub default_quality: u8,
    pub tls_cert: Option<String>,
    pub tls_key: Option<String>,
    pub bind_addrs: Vec<SocketAddr>,
    pub lan_ips: Vec<Ipv4Addr>,
    pub tailscale_ips: Vec<Ipv4Addr>,
}

pub fn generate_pin_6() -> String {
    let mut bytes = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut bytes);
    let n = u32::from_le_bytes(bytes) % 1_000_000;
    format!("{n:06}")
}

pub fn check_firewall_rule_exists() -> bool {
    let has_port_allow = std::process::Command::new("netsh")
        .args(["advfirewall", "firewall", "show", "rule", "name=RemoteLaptop-8080"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !has_port_allow {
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
    if enable {
        let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", "name=remote-laptop"]);
        let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", "name=RemoteLaptop-8080"]);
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

        Ok(format!("Firewall LAN port {port} diaktifkan"))
    } else {
        let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", "name=RemoteLaptop-8080"]);
        let _ = run_netsh(&["advfirewall", "firewall", "delete", "rule", "name=RemoteLaptop-App"]);
        if check_firewall_rule_exists() {
            return Err(
                "Gagal menutup Firewall (butuh izin Administrator — jalankan via start-remote.bat)".to_owned(),
            );
        }
        Ok(format!("Firewall LAN port {port} ditutup"))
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

pub fn configure_tailscale(enable: bool) -> Result<String, (String, Option<String>)> {
    let Some(exe) = find_tailscale_exe() else {
        return Err((
            "Tailscale belum terinstall (winget install Tailscale.Tailscale)".to_owned(),
            None,
        ));
    };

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
        let msg = if combined.is_empty() {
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

pub fn save_env_key(key: &str, value: &str) {
    let env_path = Path::new(".env");
    let existing = fs::read_to_string(env_path).unwrap_or_default();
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
    let _ = fs::write(env_path, next);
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
    let raw = fs::read_to_string(".trusted_devices").unwrap_or_default();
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
    if fs::write(".trusted_devices.tmp", &buf).is_ok() {
        let _ = fs::rename(".trusted_devices.tmp", ".trusted_devices");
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

pub fn detect_network_ips() -> NetworkSnapshot {
    let mut lan_candidates: Vec<(i32, Ipv4Addr)> = Vec::new();
    let mut tailscale_ips: Vec<Ipv4Addr> = Vec::new();
    let mut buf_len: u32 = 32 * 1024;
    let mut buf = vec![0u8; buf_len as usize];

    unsafe {
        let ret = GetAdaptersAddresses(
            AF_INET.0 as u32,
            GAA_FLAG_INCLUDE_PREFIX,
            None,
            Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut buf_len,
        );
        if ret == ERROR_BUFFER_OVERFLOW.0 {
            buf.resize(buf_len as usize, 0);
            let ret2 = GetAdaptersAddresses(
                AF_INET.0 as u32,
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
                    if !sa.is_null() && (*sa).sa_family == AF_INET {
                        let sin = &*(sa as *const SOCKADDR_IN);
                        let raw = u32::from_be(sin.sin_addr.S_un.S_addr);
                        let ip = Ipv4Addr::from(raw);
                        if is_tailscale_ipv4(ip) {
                            if !tailscale_ips.contains(&ip) {
                                tailscale_ips.push(ip);
                            }
                        } else if !virtual_iface && is_private_lan_ipv4(ip) {
                            let score = score_lan_interface(&combined, ip);
                            if score >= 0 && !lan_candidates.iter().any(|(_, existing)| *existing == ip) {
                                lan_candidates.push((score, ip));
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
        lan_ips,
        tailscale_ips,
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

fn parse_cli_flags() -> (BindMode, bool) {
    let mut mode = BindMode::Both;
    let mut open_browser = true;
    for arg in env::args().skip(1) {
        match arg.as_str() {
            "--mode=local" => mode = BindMode::Local,
            "--mode=internet" => mode = BindMode::Internet,
            "--mode=both" => mode = BindMode::Both,
            "--no-open" => open_browser = false,
            _ => {}
        }
    }
    (mode, open_browser)
}

pub fn load_config() -> AppConfig {
    let _ = dotenvy::dotenv();
    let (mode, open_browser) = parse_cli_flags();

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

    let auth_token = ensure_env_token();
    let session_pin = ensure_env_pin();
    let net = detect_network_ips();
    let bind_addrs = build_bind_addrs(mode, port, &net);

    AppConfig {
        mode,
        open_browser,
        port,
        auth_token,
        session_pin,
        max_fps,
        default_quality,
        tls_cert,
        tls_key,
        bind_addrs,
        lan_ips: net.lan_ips,
        tailscale_ips: net.tailscale_ips,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn test_extract_login_url() {
        let sample = "To authenticate, visit:\n\n\thttps://login.tailscale.com/a/abc123def\n";
        assert_eq!(
            extract_login_url(sample).as_deref(),
            Some("https://login.tailscale.com/a/abc123def")
        );
        assert_eq!(extract_login_url("Tailscale is running."), None);
    }
}
