use std::env;
use std::path::PathBuf;
use std::process::Command;

fn find_windres() -> Option<PathBuf> {
    if Command::new("windres").arg("--version").output().is_ok() {
        return Some(PathBuf::from("windres"));
    }
    if let Ok(profile) = env::var("USERPROFILE") {
        let p = PathBuf::from(profile)
            .join(".w64devkit")
            .join("w64devkit")
            .join("bin")
            .join("windres.exe");
        if p.exists() {
            return Some(p);
        }
    }
    None
}

fn main() {
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-changed=assets/app.ico");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os != "windows" {
        return;
    }

    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let rc_path = manifest_dir.join("assets").join("app.rc");
    let ico_path = manifest_dir.join("assets").join("app.ico");
    if !rc_path.exists() || !ico_path.exists() {
        println!("cargo:warning=Missing assets/app.rc or assets/app.ico; skipping Windows resources.");
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();

    if target_env == "gnu" {
        let Some(windres) = find_windres() else {
            println!("cargo:warning=windres not found; skipping Windows icon/version resources.");
            return;
        };
        let out_obj = out_dir.join("app_res.o");
        let mut cmd = Command::new(windres);
        cmd.arg("-i")
            .arg(&rc_path)
            .arg("-o")
            .arg(&out_obj)
            .arg("-O")
            .arg("coff");
        if target_arch == "x86_64" {
            cmd.arg("-F").arg("pe-x86-64");
        }
        match cmd.status() {
            Ok(st) if st.success() => {
                println!(
                    "cargo:rustc-link-arg-bin=remote-laptop={}",
                    out_obj.display()
                );
            }
            Ok(st) => {
                println!("cargo:warning=windres exited with {st}; skipping Windows resources.");
            }
            Err(e) => {
                println!("cargo:warning=Failed to invoke windres: {e}; skipping Windows resources.");
            }
        }
    } else if target_env == "msvc" {
        let out_res = out_dir.join("app_res.res");
        match Command::new("rc.exe")
            .arg("/nologo")
            .arg(format!("/fo{}", out_res.display()))
            .arg(&rc_path)
            .status()
        {
            Ok(st) if st.success() => {
                println!(
                    "cargo:rustc-link-arg-bin=remote-laptop={}",
                    out_res.display()
                );
            }
            Ok(st) => {
                println!("cargo:warning=rc.exe exited with {st}; skipping Windows resources.");
            }
            Err(e) => {
                println!("cargo:warning=rc.exe not found ({e}); skipping Windows resources.");
            }
        }
    }
}
