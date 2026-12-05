use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{DEFAULT_GUI_FONT, GetStockObject, HBRUSH};
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetSystemMetrics, HHOOK, IsWindow, KBDLLHOOKSTRUCT, KillTimer, MSG, MoveWindow, PM_REMOVE,
    PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW,
    SendMessageW, SetForegroundWindow, SetTimer, SetWindowTextW, ShowWindow, TranslateMessage,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE,
    WM_DESTROY, WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_SETFONT, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
    WNDCLASS_STYLES, WNDCLASSW,
};
use windows::core::PCWSTR;

use crate::hotkeys;
use crate::localization::{self, Key};
use crate::win;

const WM_CAPTURE_UPDATE: u32 = WM_APP + 10;
const CAPTURE_TIMEOUT_MS: u32 = 10_000;
const SS_CENTER: u32 = 0x0000_0001;

pub enum CaptureResult {
    Captured(u32, u32, bool),
    Cancelled,
    TimedOut,
    HookFailed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Slot(u8);

const SLOT_SHIFT: Slot = Slot(0);
const SLOT_LSHIFT: Slot = Slot(1);
const SLOT_RSHIFT: Slot = Slot(2);
const SLOT_CTRL: Slot = Slot(3);
const SLOT_LCTRL: Slot = Slot(4);
const SLOT_RCTRL: Slot = Slot(5);
const SLOT_ALT: Slot = Slot(6);
const SLOT_LALT: Slot = Slot(7);
const SLOT_RALT: Slot = Slot(8);
const SLOT_LWIN: Slot = Slot(9);
const SLOT_RWIN: Slot = Slot(10);

struct State {
    dialog: isize,
    label: isize,
    default_text: String,
    slots: [bool; 11],
    mods: u32,
    unsupported: Option<u32>,
    result: Option<(u32, u32)>,
    copilot_held: bool,
    cancelled: bool,
    timed_out: bool,
    done: bool,
}

impl State {
    fn update_modifier(&mut self, slot: Slot, down: bool) {
        self.unsupported = None;
        self.slots[slot.0 as usize] = down;
        let generic = match slot {
            SLOT_LSHIFT | SLOT_RSHIFT => Some(SLOT_SHIFT),
            SLOT_LCTRL | SLOT_RCTRL => Some(SLOT_CTRL),
            SLOT_LALT | SLOT_RALT => Some(SLOT_ALT),
            _ => None,
        };
        if let Some(generic) = generic {
            let index = generic.0 as usize;
            self.slots[index] = down || self.slots[index + 1] || self.slots[index + 2];
        }
        self.mods = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, down)| **down)
            .fold(0, |mods, (index, _)| {
                mods | match index {
                    0..=2 => hotkeys::MOD_SHIFT,
                    3..=5 => hotkeys::MOD_CONTROL,
                    6..=8 => hotkeys::MOD_ALT,
                    _ => hotkeys::MOD_WIN,
                }
            });
    }
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static HOOK: AtomicUsize = AtomicUsize::new(0);
static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| {
        Mutex::new(State {
            dialog: 0,
            label: 0,
            default_text: String::new(),
            slots: [false; 11],
            mods: 0,
            unsupported: None,
            result: None,
            copilot_held: false,
            cancelled: false,
            timed_out: false,
            done: false,
        })
    })
}

fn slot_of(vk: u32) -> Option<Slot> {
    match vk {
        0x10 => Some(SLOT_SHIFT),
        0xA0 => Some(SLOT_LSHIFT),
        0xA1 => Some(SLOT_RSHIFT),
        0x11 => Some(SLOT_CTRL),
        0xA2 => Some(SLOT_LCTRL),
        0xA3 => Some(SLOT_RCTRL),
        0x12 => Some(SLOT_ALT),
        0xA4 => Some(SLOT_LALT),
        0xA5 => Some(SLOT_RALT),
        0x5B => Some(SLOT_LWIN),
        0x5C => Some(SLOT_RWIN),
        _ => None,
    }
}

pub fn capture(parent: HWND) -> CaptureResult {
    let default_text = format!(
        "{}\n{}",
        localization::tr(Key::PressKeys),
        localization::tr(Key::CancelHint)
    );
    if let Ok(mut state) = state().lock() {
        *state = State {
            dialog: 0,
            label: 0,
            default_text: default_text.clone(),
            slots: [false; 11],
            mods: 0,
            unsupported: None,
            result: None,
            copilot_held: false,
            cancelled: false,
            timed_out: false,
            done: false,
        };
        for vk in [
            0x10u32, 0x11, 0x12, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0x5B, 0x5C,
        ] {
            let down = unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000 != 0;
            if let Some(slot) = slot_of(vk) {
                state.update_modifier(slot, down);
            }
        }
        state.copilot_held = unsafe { GetAsyncKeyState(0x86) } as u16 & 0x8000 != 0;
    }

    if !CLASS_REGISTERED.load(Ordering::Acquire) {
        if !register_class() {
            return CaptureResult::HookFailed;
        }
        CLASS_REGISTERED.store(true, Ordering::Release);
    }

    let title = win::wide(crate::app::APP_NAME);
    let class_name = win::wide("TurboToggleCaptureWindow");
    let mut dpi = unsafe { GetDpiForWindow(parent) };
    if dpi == 0 {
        dpi = unsafe { GetDpiForSystem() };
    }
    let dpi = dpi.max(96);
    let width = win::scale(360, dpi);
    let height = win::scale(92, dpi);
    let screen_width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let screen_height = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let x = (screen_width - width) / 2;
    let y = (screen_height - height) / 2;
    let hwnd = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0x0000_0008 | 0x0000_0080),
            win::pcwstr(&class_name),
            win::pcwstr(&title),
            WINDOW_STYLE(0x8000_0000 | 0x00C0_0000 | 0x0008_0000),
            x,
            y,
            width,
            height,
            Some(parent),
            None,
            Some(win::hinstance()),
            None,
        )
    } {
        Ok(hwnd) => hwnd,
        Err(error) => {
            crate::log::error(format!("capture window creation failed: {error}"));
            return CaptureResult::HookFailed;
        }
    };

    let label_text = win::wide(&default_text);
    let static_name = win::wide("STATIC");
    let label = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            win::pcwstr(&static_name),
            win::pcwstr(&label_text),
            WINDOW_STYLE(0x4000_0000 | 0x1000_0000 | SS_CENTER),
            0,
            0,
            width,
            height,
            Some(hwnd),
            None,
            Some(win::hinstance()),
            None,
        )
    };
    let label_handle = label.ok();
    if let Some(label) = label_handle {
        let font = unsafe { GetStockObject(DEFAULT_GUI_FONT) };
        unsafe {
            SendMessageW(
                label,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
            let mut client = windows::Win32::Foundation::RECT::default();
            if GetClientRect(hwnd, &mut client).is_ok() {
                let _ = MoveWindow(
                    label,
                    0,
                    0,
                    client.right - client.left,
                    client.bottom - client.top,
                    true,
                );
            }
        }
    }

    if let Ok(mut state) = state().lock() {
        state.dialog = hwnd.0 as isize;
        state.label = label_handle.map(|handle| handle.0 as isize).unwrap_or(0);
    }

    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        SetTimer(Some(hwnd), 1, CAPTURE_TIMEOUT_MS, None);
    }

    let hook = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(hook_proc),
            Some(win::hinstance()),
            0,
        )
    };
    let hook = match hook {
        Ok(hook) => hook,
        Err(error) => {
            crate::log::error(format!("capture hook failed: {error}"));
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            drain_pending_quit();
            return CaptureResult::HookFailed;
        }
    };
    HOOK.store(hook.0 as usize, Ordering::Release);
    post_update(hwnd);

    let mut message = MSG::default();
    let mut quit_seen = false;
    let mut deferred = Vec::new();
    while unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 <= 0 {
            quit_seen = true;
            if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
                unsafe { PostQuitMessage(0) };
            }
            break;
        }
        if message.hwnd == hwnd || message.hwnd.0.is_null() {
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        } else {
            deferred.push(message);
        }
    }
    if !quit_seen {
        drain_pending_quit();
    }
    for message in deferred {
        if !message.hwnd.0.is_null() {
            let _ = unsafe {
                PostMessageW(
                    Some(message.hwnd),
                    message.message,
                    message.wParam,
                    message.lParam,
                )
            };
        }
    }

    let hook = HOOK.swap(0, Ordering::AcqRel);
    if hook != 0 {
        let _ = unsafe { UnhookWindowsHookEx(HHOOK(hook as *mut core::ffi::c_void)) };
    }
    unsafe {
        let _ = KillTimer(Some(hwnd), 1);
    }

    let Ok(mut state) = state().lock() else {
        return CaptureResult::TimedOut;
    };
    state.dialog = 0;
    state.label = 0;
    if let Some((mods, vk)) = state.result {
        CaptureResult::Captured(mods, vk, state.copilot_held)
    } else if state.cancelled {
        CaptureResult::Cancelled
    } else if state.timed_out {
        CaptureResult::TimedOut
    } else {
        CaptureResult::Cancelled
    }
}

fn register_class() -> bool {
    let class_name = win::wide("TurboToggleCaptureWindow");
    let class = WNDCLASSW {
        style: WNDCLASS_STYLES(0),
        lpfnWndProc: Some(wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: unsafe { win::hinstance() },
        hIcon: unsafe { win::load_icon(101) },
        hCursor: Default::default(),
        hbrBackground: HBRUSH(6 as *mut core::ffi::c_void),
        lpszMenuName: PCWSTR::null(),
        lpszClassName: win::pcwstr(&class_name),
    };
    unsafe { RegisterClassW(&class) != 0 }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_TIMER => {
            if let Ok(mut state) = state().lock() {
                state.timed_out = true;
                state.done = true;
            }
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_CAPTURE_UPDATE => {
            update_label();
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn drain_pending_quit() {
    let mut message = MSG::default();
    while unsafe { PeekMessageW(&mut message, None, WM_QUIT, WM_QUIT, PM_REMOVE) }.as_bool() {}
}

fn post_update(hwnd: HWND) {
    let _ = unsafe { PostMessageW(Some(hwnd), WM_CAPTURE_UPDATE, WPARAM(0), LPARAM(0)) };
}

fn update_label() {
    let (label, text) = {
        let Ok(state) = state().lock() else {
            return;
        };
        if state.label == 0 {
            return;
        }
        let text = if let Some(vk) = state.unsupported {
            format!(
                "{} {}",
                hotkeys::key_name(vk),
                localization::tr(Key::HotkeyUnsupported)
            )
        } else if state.mods != 0 {
            format!("{} …", hotkeys::mods_to_string(state.mods))
        } else {
            state.default_text.clone()
        };
        (state.label, text)
    };
    let text = win::wide(&text);
    let label = HWND(label as *mut core::ffi::c_void);
    let _ = unsafe { SetWindowTextW(label, win::pcwstr(&text)) };
}

unsafe extern "system" fn hook_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if ncode < 0 {
        return unsafe {
            windows::Win32::UI::WindowsAndMessaging::CallNextHookEx(None, ncode, wparam, lparam)
        };
    }
    let message = wparam.0 as u32;
    let down = matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN);
    let up = matches!(message, WM_KEYUP | WM_SYSKEYUP);
    if !down && !up {
        return unsafe {
            windows::Win32::UI::WindowsAndMessaging::CallNextHookEx(None, ncode, wparam, lparam)
        };
    }
    let keyboard = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    let vk = keyboard.vkCode;

    let mut swallow = false;
    let mut close = false;
    let mut update = false;
    let mut dialog = 0isize;
    if let Ok(mut state) = state().lock() {
        if state.done {
            return unsafe {
                windows::Win32::UI::WindowsAndMessaging::CallNextHookEx(None, ncode, wparam, lparam)
            };
        }
        if vk == 0x86 {
            state.copilot_held = down;
        }
        if let Some(slot) = slot_of(vk) {
            state.update_modifier(slot, down);
            swallow = true;
            update = true;
        } else if up {
            return unsafe {
                windows::Win32::UI::WindowsAndMessaging::CallNextHookEx(None, ncode, wparam, lparam)
            };
        } else if vk == 0x1B {
            state.cancelled = true;
            state.done = true;
            close = true;
            swallow = true;
        } else {
            let unsupported =
                vk == 0x5D || vk > 0xDE || (state.mods == hotkeys::MOD_WIN && vk == 0x42);
            if unsupported {
                state.unsupported = Some(vk);
                update = true;
                swallow = true;
            } else if state.mods != 0 || (0x70..=0x87).contains(&vk) {
                state.result = Some((state.mods, vk));
                state.done = true;
                close = true;
                swallow = true;
            } else {
                update = true;
                swallow = true;
            }
        }
        dialog = state.dialog;
    }

    if update && dialog != 0 {
        post_update(HWND(dialog as *mut core::ffi::c_void));
    }
    if close && dialog != 0 {
        let _ = unsafe {
            PostMessageW(
                Some(HWND(dialog as *mut core::ffi::c_void)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            )
        };
    }

    if swallow {
        LRESULT(1)
    } else {
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::CallNextHookEx(None, ncode, wparam, lparam)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_state() -> State {
        State {
            dialog: 0,
            label: 0,
            default_text: String::new(),
            slots: [false; 11],
            mods: 0,
            unsupported: None,
            result: None,
            copilot_held: false,
            cancelled: false,
            timed_out: false,
            done: false,
        }
    }

    #[test]
    fn generic_modifiers_mirror_specific_keys() {
        let mut state = test_state();
        state.update_modifier(SLOT_LCTRL, true);
        assert_eq!(state.mods, hotkeys::MOD_CONTROL);
        state.update_modifier(SLOT_RCTRL, true);
        state.update_modifier(SLOT_LCTRL, false);
        assert_eq!(state.mods, hotkeys::MOD_CONTROL);
        state.update_modifier(SLOT_RCTRL, false);
        assert_eq!(state.mods, 0);

        state.update_modifier(SLOT_SHIFT, true);
        state.update_modifier(SLOT_LSHIFT, true);
        state.update_modifier(SLOT_LSHIFT, false);
        assert_eq!(state.mods, 0);
    }

    fn reset_hook_state() {
        if let Ok(mut state) = state().lock() {
            *state = test_state();
        }
    }

    fn send(vk: u32, down: bool) -> LRESULT {
        let mut keyboard = KBDLLHOOKSTRUCT::default();
        keyboard.vkCode = vk;
        let message = if down { WM_KEYDOWN } else { WM_KEYUP };
        unsafe {
            hook_proc(
                0,
                WPARAM(message as usize),
                LPARAM(&keyboard as *const KBDLLHOOKSTRUCT as isize),
            )
        }
    }

    #[test]
    fn captures_modifier_combination() {
        reset_hook_state();
        send(0x11, true);
        send(0x12, true);
        send(0x4B, true);
        let state = state().lock().unwrap();
        assert_eq!(
            state.result,
            Some((hotkeys::MOD_CONTROL | hotkeys::MOD_ALT, 0x4B))
        );
        assert!(state.done);
    }

    #[test]
    fn escape_cancels_capture() {
        reset_hook_state();
        send(0x1B, true);
        let state = state().lock().unwrap();
        assert!(state.cancelled);
        assert!(state.done);
        assert!(state.result.is_none());
    }

    #[test]
    fn unsupported_key_is_reported_without_finishing() {
        reset_hook_state();
        send(0x5D, true);
        let state = state().lock().unwrap();
        assert_eq!(state.unsupported, Some(0x5D));
        assert!(!state.done);
        assert!(state.result.is_none());
    }

    #[test]
    fn tracks_copilot_key_state() {
        reset_hook_state();
        send(0x86, true);
        let state = state().lock().unwrap();
        assert!(state.copilot_held);
        assert_eq!(state.result, Some((0, 0x86)));
        assert!(state.done);
    }

    #[test]
    fn modifier_change_clears_unsupported_hint() {
        let mut state = test_state();
        state.unsupported = Some(0x5D);
        state.update_modifier(SLOT_LALT, true);
        assert!(state.unsupported.is_none());
        assert_eq!(state.mods, hotkeys::MOD_ALT);
    }
}
