use std::mem::size_of;
use windows::Win32::Foundation::POINT;
use windows::Win32::System::Power::{
    SetThreadExecutionState, ES_AWAYMODE_REQUIRED, ES_CONTINUOUS, ES_DISPLAY_REQUIRED,
    ES_SYSTEM_REQUIRED,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEINPUT, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
    MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
    MOUSEEVENTF_WHEEL, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetProcessDPIAware};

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
