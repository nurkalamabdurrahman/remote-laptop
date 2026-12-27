use std::fs;
use std::io::BufReader;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use rcgen::{CertificateParams, DnType, KeyPair, SanType};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::TlsAcceptor;

use crate::config::find_tailscale_exe;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct AutoTlsInfo {
    pub acceptor: TlsAcceptor,
    pub https_port: u16,
    pub tailscale_dns: Option<String>,
    pub cert_kind: &'static str,
}

pub fn load_tls_acceptor_from_files(cert_path: &str, key_path: &str) -> Result<TlsAcceptor, String> {
    let cert_file = fs::File::open(cert_path).map_err(|e| format!("TLS cert open: {e}"))?;
    let key_file = fs::File::open(key_path).map_err(|e| format!("TLS key open: {e}"))?;

    let certs: Vec<CertificateDer<'static>> =
        rustls_pemfile::certs(&mut BufReader::new(cert_file))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("TLS cert parse: {e}"))?;

    let key: PrivateKeyDer<'static> = rustls_pemfile::private_key(&mut BufReader::new(key_file))
        .map_err(|e| format!("TLS key parse: {e}"))?
        .ok_or_else(|| "No private key found in TLS_KEY".to_string())?;

    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls_cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS protocol versions: {e}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("TLS config: {e}"))?;

    Ok(TlsAcceptor::from(Arc::new(tls_cfg)))
}

fn is_fresh_file(path: &Path, max_age_secs: u64) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if meta.len() < 64 {
        return false;
    }
    meta.modified()
        .ok()
        .and_then(|m| SystemTime::now().duration_since(m).ok())
        .map(|d| d < Duration::from_secs(max_age_secs))
        .unwrap_or(false)
}

fn detect_tailscale_dns_name() -> Option<String> {
    let exe = find_tailscale_exe()?;
    let out = std::process::Command::new(exe)
        .args(["status", "--json"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    // Extract Self.DNSName from `tailscale status --json` without adding serde_json dep
    let self_idx = text.find("\"Self\"")?;
    let tail = &text[self_idx..];
    let key_idx = tail.find("\"DNSName\"")?;
    let after = &tail[key_idx + "\"DNSName\"".len()..];
    let colon = after.find(':')?;
    let q1 = after[colon + 1..].find('"')?;
    let rest = &after[colon + 1 + q1 + 1..];
    let q2 = rest.find('"')?;
    let raw = rest[..q2].trim().trim_end_matches('.');
    if raw.contains('.') && !raw.contains(' ') {
        Some(raw.to_owned())
    } else {
        None
    }
}

fn try_tailscale_cert(dns_name: &str) -> Option<(String, String)> {
    let certs_dir = crate::config::app_data_dir().join("certs");
    let _ = fs::create_dir_all(&certs_dir);
    let cert_path = certs_dir.join("tailscale.crt");
    let key_path = certs_dir.join("tailscale.key");
    let fail_path = certs_dir.join("tailscale.failed");
    let cert_s = cert_path.to_string_lossy().into_owned();
    let key_s = key_path.to_string_lossy().into_owned();
    if is_fresh_file(&cert_path, 7 * 86400) && is_fresh_file(&key_path, 7 * 86400) {
        return Some((cert_s, key_s));
    }
    if is_fresh_file(&fail_path, 24 * 3600) {
        return None;
    }
    let exe = find_tailscale_exe()?;
    let out = std::process::Command::new(exe)
        .args(["cert", "--cert-file", &cert_s, "--key-file", &key_s, dns_name])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    if out.status.success() && cert_path.exists() && key_path.exists() {
        let _ = fs::remove_file(&fail_path);
        Some((cert_s, key_s))
    } else {
        let _ = fs::write(&fail_path, dns_name);
        None
    }
}

fn ensure_self_signed_cert(
    usb_ips: &[Ipv4Addr],
    lan_ips: &[Ipv4Addr],
    ts_ips: &[Ipv4Addr],
    ipv6_ips: &[Ipv6Addr],
) -> Result<(String, String), String> {
    let certs_dir = crate::config::app_data_dir().join("certs");
    let _ = fs::create_dir_all(&certs_dir);
    let cert_path = certs_dir.join("local.crt");
    let key_path = certs_dir.join("local.key");
    let ips_path = certs_dir.join("local.ips");
    let cert_s = cert_path.to_string_lossy().into_owned();
    let key_s = key_path.to_string_lossy().into_owned();
    let mut all_ips: Vec<String> = usb_ips
        .iter()
        .chain(lan_ips.iter())
        .chain(ts_ips.iter())
        .map(|ip| ip.to_string())
        .chain(ipv6_ips.iter().map(|ip6| ip6.to_string()))
        .collect();
    all_ips.sort();
    all_ips.dedup();
    let ip_sig = all_ips.join(",");
    if is_fresh_file(&cert_path, 14 * 86400)
        && is_fresh_file(&key_path, 14 * 86400)
        && fs::read_to_string(&ips_path).ok().as_deref() == Some(ip_sig.as_str())
    {
        return Ok((cert_s, key_s));
    }

    let mut params = CertificateParams::default();
    params.distinguished_name.push(DnType::CommonName, "REMOTE.LAPTOP");
    params.subject_alt_names = vec![
        SanType::DnsName("localhost".try_into().map_err(|e| format!("SAN: {e}"))?),
        SanType::IpAddress(IpAddr::V4(Ipv4Addr::LOCALHOST)),
    ];
    for ip in usb_ips.iter().chain(lan_ips.iter()).chain(ts_ips.iter()) {
        params.subject_alt_names.push(SanType::IpAddress(IpAddr::V4(*ip)));
    }
    for ip6 in ipv6_ips.iter().take(4) {
        params.subject_alt_names.push(SanType::IpAddress(IpAddr::V6(*ip6)));
    }

    let key_pair = KeyPair::generate().map_err(|e| format!("KeyPair generate: {e}"))?;
    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| format!("Self-sign cert: {e}"))?;

    fs::write(&cert_path, cert.pem()).map_err(|e| format!("Write local.crt: {e}"))?;
    fs::write(&key_path, key_pair.serialize_pem()).map_err(|e| format!("Write local.key: {e}"))?;
    let _ = fs::write(&ips_path, &ip_sig);
    Ok((cert_s, key_s))
}

pub fn init_auto_tls(
    http_port: u16,
    explicit_cert: Option<&str>,
    explicit_key: Option<&str>,
    usb_ips: &[Ipv4Addr],
    lan_ips: &[Ipv4Addr],
    ts_ips: &[Ipv4Addr],
    ipv6_ips: &[Ipv6Addr],
) -> Option<AutoTlsInfo> {
    let https_port = if http_port == 8080 {
        8443
    } else {
        http_port.saturating_add(1000)
    };

    if let (Some(c), Some(k)) = (explicit_cert, explicit_key) {
        if let Ok(acceptor) = load_tls_acceptor_from_files(c, k) {
            return Some(AutoTlsInfo {
                acceptor,
                https_port,
                tailscale_dns: detect_tailscale_dns_name(),
                cert_kind: "custom",
            });
        }
    }

    let ts_dns = detect_tailscale_dns_name();
    if let Some(ref dns) = ts_dns {
        if let Some((c, k)) = try_tailscale_cert(dns) {
            if let Ok(acceptor) = load_tls_acceptor_from_files(&c, &k) {
                return Some(AutoTlsInfo {
                    acceptor,
                    https_port,
                    tailscale_dns: ts_dns,
                    cert_kind: "tailscale-letsencrypt",
                });
            }
        }
    }

    match ensure_self_signed_cert(usb_ips, lan_ips, ts_ips, ipv6_ips) {
        Ok((c, k)) => match load_tls_acceptor_from_files(&c, &k) {
            Ok(acceptor) => Some(AutoTlsInfo {
                acceptor,
                https_port,
                tailscale_dns: ts_dns,
                cert_kind: "self-signed",
            }),
            Err(e) => {
                eprintln!("[TLS] Failed to load self-signed cert: {e}");
                None
            }
        },
        Err(e) => {
            eprintln!("[TLS] Failed to generate self-signed cert: {e}");
            None
        }
    }
}
