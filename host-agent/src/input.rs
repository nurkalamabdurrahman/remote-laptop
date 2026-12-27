use std::mem::size_of;
use std::time::Duration;
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, POINT};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_AWAYMODE_REQUIRED, ES_CONTINUOUS, ES_DISPLAY_REQUIRED,
    ES_SYSTEM_REQUIRED,
};
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEINPUT,
    MOUSE_EVENT_FLAGS, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetSystemMetrics, SetCursorPos, SetProcessDPIAware, SM_CXSCREEN, SM_CYSCREEN,
};

const CF_UNICODETEXT: u32 = 13;
const MAX_CLIPBOARD_UTF16_UNITS: usize = 65_536;

pub fn get_desktop_size() -> (u16, u16) {
    unsafe {
        let w = GetSystemMetrics(SM_CXSCREEN).max(1) as u16;
        let h = GetSystemMetrics(SM_CYSCREEN).max(1) as u16;
        (w, h)
    }
}

pub fn enable_dpi_awareness() {
    unsafe {
        let _ = SetProcessDPIAware();
    }
}

fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 | 0x2D | 0x2E | 0x5B | 0x5C | 0x5D | 0xA3 | 0xA5
    )
}

fn mouse_input(dx: i32, dy: i32, mouse_data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn key_input(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

pub fn move_mouse_rel(dx: i16, dy: i16) {
    if dx == 0 && dy == 0 {
        return;
    }
    let inputs = [mouse_input(dx as i32, dy as i32, 0, MOUSEEVENTF_MOVE)];
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

pub fn move_mouse_abs(x: u16, y: u16) {
    let (w, h) = get_desktop_size();
    let cx = (x as i32).min(w.saturating_sub(1) as i32);
    let cy = (y as i32).min(h.saturating_sub(1) as i32);
    unsafe {
        let _ = SetCursorPos(cx, cy);
        let inputs = [mouse_input(0, 0, 0, MOUSEEVENTF_MOVE)];
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

pub fn trigger_ctrl_v() {
    let inputs = [
        key_input(0x11, 0, KEYBD_EVENT_FLAGS(0)),
        key_input(0x56, 0, KEYBD_EVENT_FLAGS(0)),
        key_input(0x56, 0, KEYEVENTF_KEYUP),
        key_input(0x11, 0, KEYEVENTF_KEYUP),
    ];
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

pub fn lock_workstation() -> bool {
    unsafe { LockWorkStation().is_ok() }
}

fn open_clipboard_with_retry() -> Result<(), String> {
    let mut last_err = String::new();
    for attempt in 0..5 {
        match unsafe { OpenClipboard(None) } {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = e.to_string();
                if attempt < 4 {
                    std::thread::sleep(Duration::from_millis(15));
                }
            }
        }
    }
    Err(format!("Clipboard sedang sibuk: {last_err}"))
}

pub fn get_clipboard_text() -> Result<String, String> {
    open_clipboard_with_retry()?;
    let result = unsafe {
        let Ok(handle) = GetClipboardData(CF_UNICODETEXT) else {
            return {
                let _ = CloseClipboard();
                Ok(String::new())
            };
        };
        let hglobal = HGLOBAL(handle.0);
        let ptr = GlobalLock(hglobal) as *const u16;
        if ptr.is_null() {
            let _ = CloseClipboard();
            return Ok(String::new());
        }
        let mut len = 0usize;
        while len < MAX_CLIPBOARD_UTF16_UNITS && *ptr.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let text = String::from_utf16_lossy(slice);
        let _ = GlobalUnlock(hglobal);
        let _ = CloseClipboard();
        Ok(text)
    };
    result
}

pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if wide.len() > MAX_CLIPBOARD_UTF16_UNITS {
        wide.truncate(MAX_CLIPBOARD_UTF16_UNITS);
    }
    wide.push(0);
    let byte_len = wide.len() * 2;

    unsafe {
        let hmem = GlobalAlloc(GMEM_MOVEABLE, byte_len)
            .map_err(|e| format!("GlobalAlloc gagal: {e}"))?;
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(hmem);
            return Err("GlobalLock gagal".to_owned());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        let _ = GlobalUnlock(hmem);

        if let Err(err) = open_clipboard_with_retry() {
            let _ = GlobalFree(hmem);
            return Err(err);
        }

        let _ = EmptyClipboard();
        if let Err(e) = SetClipboardData(CF_UNICODETEXT, HANDLE(hmem.0)) {
            let _ = GlobalFree(hmem);
            let _ = CloseClipboard();
            return Err(format!("SetClipboardData gagal: {e}"));
        }
        let _ = CloseClipboard();
        Ok(())
    }
}

pub fn mouse_button(button: u8, action: u8) {
    let flags = match (button, action) {
        (1, 1) => MOUSEEVENTF_LEFTDOWN,
        (1, 0) => MOUSEEVENTF_LEFTUP,
        (2, 1) => MOUSEEVENTF_RIGHTDOWN,
        (2, 0) => MOUSEEVENTF_RIGHTUP,
        (3, 1) => MOUSEEVENTF_MIDDLEDOWN,
        (3, 0) => MOUSEEVENTF_MIDDLEUP,
        _ => return,
    };
    let inputs = [mouse_input(0, 0, 0, flags)];
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

pub fn mouse_scroll(scroll_x: i16, scroll_y: i16) {
    let mut inputs = Vec::with_capacity(2);
    if scroll_y != 0 {
        inputs.push(mouse_input(0, 0, scroll_y as i32 as u32, MOUSEEVENTF_WHEEL));
    }
    if scroll_x != 0 {
        inputs.push(mouse_input(0, 0, scroll_x as i32 as u32, MOUSEEVENTF_HWHEEL));
    }
    if !inputs.is_empty() {
        unsafe {
            SendInput(&inputs, size_of::<INPUT>() as i32);
        }
    }
}

pub fn key_vk(vk_code: u16, action: u8) {
    if vk_code == 0 {
        return;
    }
    let ext = if is_extended_vk(vk_code) {
        KEYEVENTF_EXTENDEDKEY
    } else {
        KEYBD_EVENT_FLAGS(0)
    };
    let flags = if action == 0 {
        ext | KEYEVENTF_KEYUP
    } else {
        ext
    };
    let inputs = [key_input(vk_code, 0, flags)];
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

pub fn inject_unicode_text(text: &str) {
    if text.is_empty() {
        return;
    }
    let mut inputs = Vec::with_capacity(text.len() * 2);
    for code_unit in text.encode_utf16() {
        if code_unit == 0x000D {
            continue;
        }
        if code_unit == 0x000A {
            inputs.push(key_input(0x0D, 0, KEYBD_EVENT_FLAGS(0)));
            inputs.push(key_input(0x0D, 0, KEYEVENTF_KEYUP));
            continue;
        }
        inputs.push(key_input(0, code_unit, KEYEVENTF_UNICODE));
        inputs.push(key_input(0, code_unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
    }
    if !inputs.is_empty() {
        unsafe {
            SendInput(&inputs, size_of::<INPUT>() as i32);
        }
    }
}

pub fn get_cursor_pos() -> (u16, u16) {
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_ok() {
            return (
                pt.x.max(0).min(u16::MAX as i32) as u16,
                pt.y.max(0).min(u16::MAX as i32) as u16,
            );
        }
    }
    (0, 0)
}

pub fn set_power_keep_awake(system_awake: bool, display_awake: bool) {
    unsafe {
        let flags = if system_awake && display_awake {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED | ES_AWAYMODE_REQUIRED
        } else if system_awake {
            ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_AWAYMODE_REQUIRED
        } else {
            ES_CONTINUOUS
        };
        SetThreadExecutionState(flags);
    }
}

pub fn nudge_display_wake() {
    let inputs = [mouse_input(0, 0, 0, MOUSEEVENTF_MOVE)];
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

pub fn release_stuck_inputs() {
    let mut inputs = Vec::with_capacity(7);
    let is_down = |vk: i32| unsafe { (GetAsyncKeyState(vk) as u16) & 0x8000 != 0 };

    if is_down(0x11) {
        inputs.push(key_input(0x11, 0, KEYEVENTF_KEYUP)); // VK_CONTROL
    }
    if is_down(0x12) {
        inputs.push(key_input(0x12, 0, KEYEVENTF_KEYUP)); // VK_MENU (Alt)
    }
    if is_down(0x10) {
        inputs.push(key_input(0x10, 0, KEYEVENTF_KEYUP)); // VK_SHIFT
    }
    if is_down(0x5B) {
        inputs.push(key_input(0x5B, 0, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP)); // VK_LWIN
    }
    if is_down(0x5C) {
        inputs.push(key_input(0x5C, 0, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP)); // VK_RWIN
    }
    if is_down(0x01) {
        inputs.push(mouse_input(0, 0, 0, MOUSEEVENTF_LEFTUP)); // VK_LBUTTON
    }
    if is_down(0x02) {
        inputs.push(mouse_input(0, 0, 0, MOUSEEVENTF_RIGHTUP)); // VK_RBUTTON
    }
    if !inputs.is_empty() {
        unsafe {
            SendInput(&inputs, size_of::<INPUT>() as i32);
        }
    }
}
