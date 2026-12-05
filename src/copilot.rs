use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HHOOK, KBDLLHOOKSTRUCT, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WM_APP, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;
const VK_F23: u32 = 0x86;
const HELD_TIMEOUT_MS: u64 = 1_000;

const WM_APP_HOTKEY: u32 = WM_APP + 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Idle,
    CopilotHeld,
}

struct State {
    hwnd: isize,
    stage: Stage,
    entered_at: u64,
    swallow_f23_up: bool,
    ignore_until_up: bool,
    suspended: bool,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static HOOK: AtomicUsize = AtomicUsize::new(0);

fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| {
        Mutex::new(State {
            hwnd: 0,
            stage: Stage::Idle,
            entered_at: 0,
            swallow_f23_up: false,
            ignore_until_up: false,
            suspended: false,
        })
    })
}

pub struct CopilotHook;

impl CopilotHook {
    pub const fn new() -> Self {
        Self
    }

    pub fn install(&self, hwnd: HWND) -> bool {
        let installed = HOOK.load(Ordering::Acquire) != 0;
        if let Ok(mut state) = state().lock() {
            state.hwnd = hwnd.0 as isize;
            if !installed {
                state.stage = Stage::Idle;
                state.swallow_f23_up = false;
                state.ignore_until_up = false;
            }
        }
        if installed {
            return true;
        }
        let hook = unsafe {
            SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(hook_proc),
                Some(crate::win::hinstance()),
                0,
            )
        };
        match hook {
            Ok(hook) => {
                HOOK.store(hook.0 as usize, Ordering::Release);
                true
            }
            Err(error) => {
                crate::log::error(format!("SetWindowsHookExW failed: {error}"));
                false
            }
        }
    }

    pub fn uninstall(&self) {
        let value = HOOK.load(Ordering::Acquire);
        if value != 0 {
            let hook = HHOOK(value as *mut core::ffi::c_void);
            match unsafe { UnhookWindowsHookEx(hook) } {
                Ok(()) => {
                    let _ = HOOK.compare_exchange(value, 0, Ordering::AcqRel, Ordering::Acquire);
                }
                Err(error) => {
                    crate::log::error(format!(
                        "UnhookWindowsHookEx failed (hook remains tracked): {error}"
                    ));
                }
            }
        }
        if let Ok(mut state) = state().lock() {
            state.stage = Stage::Idle;
            state.swallow_f23_up = false;
            state.ignore_until_up = false;
        }
    }

    pub fn set_suspended(&self, suspended: bool) {
        if let Ok(mut state) = state().lock() {
            state.suspended = suspended;
            state.stage = Stage::Idle;
            state.swallow_f23_up = false;
            if !suspended {
                let held = unsafe { GetAsyncKeyState(VK_F23 as i32) } as u16 & 0x8000 != 0;
                state.ignore_until_up = held;
            }
        }
    }

    pub fn ignore_until_key_up(&self) {
        if let Ok(mut state) = state().lock() {
            state.ignore_until_up = true;
        }
    }
}

impl Drop for CopilotHook {
    fn drop(&mut self) {
        self.uninstall();
    }
}

unsafe extern "system" fn hook_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if ncode < 0 {
        return unsafe { CallNextHookEx(None, ncode, wparam, lparam) };
    }
    let message = wparam.0 as u32;
    let down = matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN);
    let up = matches!(message, WM_KEYUP | WM_SYSKEYUP);
    if !down && !up {
        return unsafe { CallNextHookEx(None, ncode, wparam, lparam) };
    }
    let keyboard = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
    let vk = keyboard.vkCode;

    let mut fire = false;
    let mut swallow = false;
    if let Ok(mut state) = state().lock() {
        if state.suspended {
            return unsafe { CallNextHookEx(None, ncode, wparam, lparam) };
        }
        let now = unsafe { GetTickCount64() };
        if state.ignore_until_up && vk == VK_F23 {
            if up {
                state.ignore_until_up = false;
            }
            swallow = true;
        } else {
            if state.stage == Stage::CopilotHeld
                && now.saturating_sub(state.entered_at) > HELD_TIMEOUT_MS
            {
                state.stage = Stage::Idle;
            }
            if down && vk == VK_F23 {
                if state.stage == Stage::CopilotHeld || state.swallow_f23_up {
                    swallow = true;
                } else {
                    state.stage = Stage::CopilotHeld;
                    state.entered_at = now;
                    state.swallow_f23_up = true;
                    fire = true;
                    swallow = true;
                }
            } else if up && state.swallow_f23_up && vk == VK_F23 {
                state.swallow_f23_up = false;
                state.stage = Stage::Idle;
                swallow = true;
            } else if up && matches!(vk, VK_LWIN | VK_RWIN) && state.stage == Stage::CopilotHeld {
                state.stage = Stage::Idle;
            }
        }
        if fire {
            let hwnd = HWND(state.hwnd as *mut core::ffi::c_void);
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                    Some(hwnd),
                    WM_APP_HOTKEY,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
    }

    if swallow {
        LRESULT(1)
    } else {
        unsafe { CallNextHookEx(None, ncode, wparam, lparam) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn reset() {
        if let Ok(mut state) = state().lock() {
            state.hwnd = 0;
            state.stage = Stage::Idle;
            state.entered_at = 0;
            state.swallow_f23_up = false;
            state.ignore_until_up = false;
            state.suspended = false;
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
    fn copilot_autorepeat_is_suppressed_until_key_up() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset();
        send(VK_F23, true);
        {
            let state = state().lock().unwrap();
            assert_eq!(state.stage, Stage::CopilotHeld);
            assert!(state.swallow_f23_up);
        }
        send(VK_F23, true);
        {
            let state = state().lock().unwrap();
            assert_eq!(state.stage, Stage::CopilotHeld);
        }
        send(VK_F23, false);
        {
            let state = state().lock().unwrap();
            assert_eq!(state.stage, Stage::Idle);
            assert!(!state.swallow_f23_up);
        }
    }

    #[test]
    fn copilot_timeout_keeps_autorepeat_swallowed_until_key_up() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset();
        send(VK_F23, true);
        if let Ok(mut state) = state().lock() {
            state.entered_at = unsafe { GetTickCount64() }.saturating_sub(HELD_TIMEOUT_MS + 100);
        }
        send(VK_F23, true);
        {
            let state = state().lock().unwrap();
            assert_eq!(state.stage, Stage::Idle);
            assert!(state.swallow_f23_up);
        }
        send(VK_F23, false);
        {
            let state = state().lock().unwrap();
            assert_eq!(state.stage, Stage::Idle);
            assert!(!state.swallow_f23_up);
        }
    }

    #[test]
    fn suspended_hook_passes_events_through() {
        let _guard = TEST_LOCK.lock().unwrap();
        reset();
        if let Ok(mut state) = state().lock() {
            state.suspended = true;
        }
        send(VK_F23, true);
        {
            let state = state().lock().unwrap();
            assert_eq!(state.stage, Stage::Idle);
        }
    }
}
