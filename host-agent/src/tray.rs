use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use tokio::sync::oneshot;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::Console::GetConsoleWindow;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DispatchMessageW,
    GetCursorPos, GetMessageW, KillTimer, LoadIconW, PostQuitMessage, RegisterClassW,
    SetForegroundWindow, SetTimer, ShowWindow, TrackPopupMenu, TranslateMessage, CW_USEDEFAULT,
    IDI_APPLICATION, MF_SEPARATOR, MF_STRING, MSG, SW_HIDE, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    WM_COMMAND, WM_DESTROY, WM_LBUTTONDBLCLK, WM_RBUTTONUP, WM_TIMER, WM_USER, WNDCLASSW,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const AUTOSTART_TASK_NAME: &str = "RemoteLaptopAutoStart";
const WM_TRAYICON: u32 = WM_USER + 1;
const TIMER_TOOLTIP_ID: usize = 1;
const ID_TRAY_OPEN: usize = 1001;
const ID_TRAY_COPY_URL: usize = 1002;
const ID_TRAY_OPEN_DATA: usize = 1003;
const ID_TRAY_AWAKE: usize = 1004;
const ID_TRAY_AUTOSTART: usize = 1005;
const ID_TRAY_QUIT: usize = 1006;

pub struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub fn acquire_single_instance(port: u16) -> Option<SingleInstanceGuard> {
    let name = to_wide(&format!("Local\\RemoteLaptopHost_Port_{port}"));
    unsafe {
        let Ok(handle) = CreateMutexW(None, false, PCWSTR(name.as_ptr())) else {
            return None;
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return None;
        }
        Some(SingleInstanceGuard(handle))
    }
}

pub fn check_autostart_enabled() -> bool {
    std::process::Command::new("schtasks")
        .args(["/Query", "/TN", AUTOSTART_TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn configure_autostart(enable: bool) -> Result<String, String> {
    if !enable {
        if !check_autostart_enabled() {
            return Ok("Auto-Start Windows sudah nonaktif.".to_owned());
        }
        let out = std::process::Command::new("schtasks")
            .args(["/Delete", "/TN", AUTOSTART_TASK_NAME, "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Gagal menjalankan schtasks: {e}"))?;
        if out.status.success() || !check_autostart_enabled() {
            return Ok("Auto-Start Windows dinonaktifkan.".to_owned());
        }
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            "Gagal menghapus tugas Auto-Start.".to_owned()
        } else {
            stderr
        });
    }

    let exe = std::env::current_exe().map_err(|e| format!("Gagal membaca path exe: {e}"))?;
    let tr = format!("\"{}\" --mode=both --tray --no-open", exe.display());

    let try_create = |rl: &str| {
        std::process::Command::new("schtasks")
            .args([
                "/Create",
                "/TN",
                AUTOSTART_TASK_NAME,
                "/SC",
                "ONLOGON",
                "/RL",
                rl,
                "/TR",
                &tr,
                "/F",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
    };

    let out_high = try_create("HIGHEST").map_err(|e| format!("Gagal menjalankan schtasks: {e}"))?;
    if out_high.status.success() {
        return Ok("Auto-Start Windows aktif (HIGHEST saat login).".to_owned());
    }

    let out_lim = try_create("LIMITED").map_err(|e| format!("Gagal menjalankan schtasks: {e}"))?;
    if out_lim.status.success() {
        return Ok("Auto-Start Windows aktif (mode standar saat login).".to_owned());
    }

    let err = String::from_utf8_lossy(&out_lim.stderr).trim().to_owned();
    Err(if err.is_empty() {
        "Gagal mengaktifkan Auto-Start Windows.".to_owned()
    } else {
        err
    })
}

struct TrayState {
    host_url: String,
    pairing_url_fn: Arc<dyn Fn() -> String + Send + Sync>,
    connected_summary_fn: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    keep_awake: Arc<AtomicBool>,
    autostart_enabled: Arc<AtomicBool>,
    version: &'static str,
    last_tooltip: Mutex<String>,
    shutdown_tx: Mutex<Option<oneshot::Sender<()>>>,
}

static TRAY_STATE: OnceLock<TrayState> = OnceLock::new();

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn fill_tip(buf: &mut [u16; 128], text: &str) {
    buf.fill(0);
    for (dst, src) in buf.iter_mut().take(127).zip(text.encode_utf16()) {
        *dst = src;
    }
}

fn build_tooltip(st: &TrayState) -> String {
    match (st.connected_summary_fn)() {
        Some(dev) => format!("REMOTE.LAPTOP v{} — Connected: {}", st.version, dev),
        None => format!("REMOTE.LAPTOP v{} — Idle", st.version),
    }
}

pub fn open_url_in_browser(url: &str) {
    let _ = std::process::Command::new("rundll32.exe")
        .args(["url.dll,FileProtocolHandler", url])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

fn open_data_folder() {
    let dir = crate::config::app_data_dir();
    let _ = std::process::Command::new("explorer")
        .arg(dir)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

pub fn hide_console_window() {
    unsafe {
        let hwnd = GetConsoleWindow();
        if !hwnd.0.is_null() {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER => {
            if wparam.0 == TIMER_TOOLTIP_ID {
                if let Some(st) = TRAY_STATE.get() {
                    let next_tip = build_tooltip(st);
                    let changed = if let Ok(mut guard) = st.last_tooltip.lock() {
                        if *guard != next_tip {
                            *guard = next_tip.clone();
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if changed {
                        let mut nid = NOTIFYICONDATAW {
                            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                            hWnd: hwnd,
                            uID: 1,
                            uFlags: NIF_TIP,
                            ..Default::default()
                        };
                        fill_tip(&mut nid.szTip, &next_tip);
                        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
                    }
                }
            }
            LRESULT(0)
        }
        WM_TRAYICON => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONDBLCLK {
                if let Some(st) = TRAY_STATE.get() {
                    open_url_in_browser(&st.host_url);
                }
            } else if ev == WM_RBUTTONUP {
                let mut pt = POINT::default();
                let _ = GetCursorPos(&mut pt);
                if let Ok(menu) = CreatePopupMenu() {
                    let ver = TRAY_STATE
                        .get()
                        .map(|s| s.version)
                        .unwrap_or(env!("CARGO_PKG_VERSION"));
                    let open_lbl = to_wide(&format!("Open Host Console (v{ver})"));
                    let copy_lbl = to_wide("Copy Pairing URL");
                    let data_lbl = to_wide("Open Data & Logs Folder");
                    let awake_on = TRAY_STATE
                        .get()
                        .map(|s| s.keep_awake.load(Ordering::Relaxed))
                        .unwrap_or(true);
                    let awake_lbl = to_wide(if awake_on {
                        "Keep Awake 24/7: ON"
                    } else {
                        "Keep Awake 24/7: OFF"
                    });
                    let autostart_on = TRAY_STATE
                        .get()
                        .map(|s| s.autostart_enabled.load(Ordering::Relaxed))
                        .unwrap_or(false);
                    let autostart_lbl = to_wide(if autostart_on {
                        "Start with Windows: ON"
                    } else {
                        "Start with Windows: OFF"
                    });
                    let quit_lbl = to_wide("Quit REMOTE.LAPTOP");

                    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_OPEN, PCWSTR(open_lbl.as_ptr()));
                    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_COPY_URL, PCWSTR(copy_lbl.as_ptr()));
                    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_OPEN_DATA, PCWSTR(data_lbl.as_ptr()));
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_AWAKE, PCWSTR(awake_lbl.as_ptr()));
                    let _ = AppendMenuW(
                        menu,
                        MF_STRING,
                        ID_TRAY_AUTOSTART,
                        PCWSTR(autostart_lbl.as_ptr()),
                    );
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    let _ = AppendMenuW(menu, MF_STRING, ID_TRAY_QUIT, PCWSTR(quit_lbl.as_ptr()));

                    let _ = SetForegroundWindow(hwnd);
                    let _ = TrackPopupMenu(
                        menu,
                        TPM_BOTTOMALIGN | TPM_LEFTALIGN,
                        pt.x,
                        pt.y,
                        0,
                        hwnd,
                        None,
                    );
                    let _ = DestroyMenu(menu);
                }
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let id = wparam.0 & 0xFFFF;
            if let Some(st) = TRAY_STATE.get() {
                match id {
                    ID_TRAY_OPEN => open_url_in_browser(&st.host_url),
                    ID_TRAY_COPY_URL => {
                        let url = (st.pairing_url_fn)();
                        if !url.is_empty() {
                            let _ = crate::input::set_clipboard_text(&url);
                        }
                    }
                    ID_TRAY_OPEN_DATA => open_data_folder(),
                    ID_TRAY_AWAKE => {
                        let prev = st.keep_awake.load(Ordering::Relaxed);
                        st.keep_awake.store(!prev, Ordering::Relaxed);
                    }
                    ID_TRAY_AUTOSTART => {
                        let next = !st.autostart_enabled.load(Ordering::Relaxed);
                        let flag = st.autostart_enabled.clone();
                        let _ = std::thread::Builder::new()
                            .name("tray-autostart".into())
                            .spawn(move || {
                                if configure_autostart(next).is_ok() {
                                    flag.store(next, Ordering::Relaxed);
                                }
                            });
                    }
                    ID_TRAY_QUIT => {
                        let _ = KillTimer(hwnd, TIMER_TOOLTIP_ID);
                        let nid = NOTIFYICONDATAW {
                            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                            hWnd: hwnd,
                            uID: 1,
                            ..Default::default()
                        };
                        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                        if let Ok(mut guard) = st.shutdown_tx.lock() {
                            if let Some(tx) = guard.take() {
                                let _ = tx.send(());
                            }
                        }
                        PostQuitMessage(0);
                    }
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, TIMER_TOOLTIP_ID);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn spawn_tray_icon(
    host_url: String,
    pairing_url_fn: Arc<dyn Fn() -> String + Send + Sync>,
    connected_summary_fn: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    keep_awake: Arc<AtomicBool>,
    autostart_enabled: Arc<AtomicBool>,
    version: &'static str,
    shutdown_tx: oneshot::Sender<()>,
) {
    let initial_tip = match connected_summary_fn() {
        Some(dev) => format!("REMOTE.LAPTOP v{version} — Connected: {dev}"),
        None => format!("REMOTE.LAPTOP v{version} — Idle"),
    };
    let _ = TRAY_STATE.set(TrayState {
        host_url,
        pairing_url_fn,
        connected_summary_fn,
        keep_awake,
        autostart_enabled,
        version,
        last_tooltip: Mutex::new(initial_tip.clone()),
        shutdown_tx: Mutex::new(Some(shutdown_tx)),
    });

    let _ = std::thread::Builder::new()
        .name("win32-tray".into())
        .spawn(move || unsafe {
            let class_name = to_wide("RemoteLaptopTrayWnd");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(tray_wnd_proc),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                Default::default(),
                PCWSTR(class_name.as_ptr()),
                PCWSTR(class_name.as_ptr()),
                Default::default(),
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                0,
                0,
                None,
                None,
                None,
                None,
            );
            let Ok(hwnd) = hwnd else {
                return;
            };

            let icon = GetModuleHandleW(None)
                .ok()
                .and_then(|hmod| LoadIconW(hmod, PCWSTR(1 as *const u16)).ok())
                .or_else(|| LoadIconW(None, IDI_APPLICATION).ok())
                .unwrap_or_default();

            let mut nid = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: 1,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                uCallbackMessage: WM_TRAYICON,
                hIcon: icon,
                ..Default::default()
            };
            fill_tip(&mut nid.szTip, &initial_tip);
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
            let _ = SetTimer(hwnd, TIMER_TOOLTIP_ID, 3000, None);

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let _ = KillTimer(hwnd, TIMER_TOOLTIP_ID);
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        });
}
