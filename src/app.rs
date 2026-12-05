use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::HBRUSH;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NIM_SETVERSION, NIN_BALLOONUSERCLICK, NOTIFY_ICON_DATA_FLAGS, NOTIFYICON_VERSION_4,
    NOTIFYICONDATAW, Shell_NotifyIconW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    EnableMenuItem, GWLP_USERDATA, GetCursorPos, GetWindowLongPtrW, HICON, HMENU, MENU_ITEM_FLAGS,
    MF_BYCOMMAND, MF_CHECKED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED,
    PBT_APMPOWERSTATUSCHANGE, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, PBT_APMSUSPEND,
    PBT_POWERSETTINGCHANGE, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    SW_SHOWNORMAL, SetForegroundWindow, SetTimer, SetWindowLongPtrW, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenuEx, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE,
    WM_CONTEXTMENU, WM_DESTROY, WM_DPICHANGED, WM_ENDSESSION, WM_HOTKEY, WM_NULL,
    WM_POWERBROADCAST, WM_QUERYENDSESSION, WM_RBUTTONUP, WM_TIMER, WNDCLASS_STYLES, WNDCLASSW,
};
use windows::core::{GUID, PCWSTR};

use crate::autostart;
use crate::capture;
use crate::config::{self, AppConfig, Hotkey, TemperatureUnit};
use crate::copilot::CopilotHook;
use crate::hotkeys;
use crate::localization::{self, Key};
use crate::log;
use crate::power;
use crate::temp_icon::{self, IconHandle};
use crate::temperature::{self, Severity, TemperatureService};
use crate::updater;
use crate::win;

pub const APP_NAME: &str = "Turbo Toggle";

const WM_TRAY: u32 = WM_APP + 1;
const WM_APP_HOTKEY: u32 = WM_APP + 2;
const WM_APP_AUTOSTART: u32 = WM_APP + 3;
const WM_APP_UPDATE: u32 = WM_APP + 4;
const WM_APP_AUTOSTART_STATE: u32 = WM_APP + 5;
const WM_APP_TOGGLE_DONE: u32 = WM_APP + 6;
const WM_APP_TEMP: u32 = WM_APP + 7;

static SESSION_END: AtomicBool = AtomicBool::new(false);
static EXIT_REQUEST: AtomicBool = AtomicBool::new(false);
static RESTORE_ON_EXIT: AtomicBool = AtomicBool::new(false);

pub fn take_session_end() -> bool {
    SESSION_END.swap(false, Ordering::AcqRel)
}

pub fn take_exit_request() -> bool {
    EXIT_REQUEST.swap(false, Ordering::AcqRel)
}

pub fn restore_on_panic() {
    if RESTORE_ON_EXIT.load(Ordering::Acquire) {
        let _ = power::restore_boost();
    }
}

struct MenuHandle(HMENU);

impl MenuHandle {
    fn new() -> Option<Self> {
        unsafe { CreatePopupMenu() }.ok().map(Self)
    }

    fn raw(&self) -> HMENU {
        self.0
    }

    fn into_raw(self) -> HMENU {
        let handle = self.0;
        std::mem::forget(self);
        handle
    }
}

impl Drop for MenuHandle {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            let _ = unsafe { DestroyMenu(self.0) };
        }
    }
}

struct ToggleOutcome {
    generation: u64,
    target: bool,
    applied: bool,
    scheme: GUID,
    overlay_before: Option<GUID>,
    overlay_write_ok: bool,
    overlay_rc: Option<u32>,
    final_scheme: Option<GUID>,
    final_overlay: Option<GUID>,
    final_state: Option<bool>,
}

enum Deferred {
    Update {
        result: Box<updater::CheckResult>,
        manual: bool,
    },
    Toggle(Box<ToggleOutcome>),
    Autostart {
        ok: bool,
        target: bool,
    },
    AutostartState(bool),
    Hotkey,
    Timer(usize),
    Power,
    Temperature {
        generation: u64,
        value: Option<i32>,
    },
}

static DEFERRED: OnceLock<Mutex<VecDeque<Deferred>>> = OnceLock::new();

fn deferred_queue() -> &'static Mutex<VecDeque<Deferred>> {
    DEFERRED.get_or_init(|| Mutex::new(VecDeque::new()))
}

fn enqueue_deferred(item: Deferred) {
    let Ok(mut queue) = deferred_queue().lock() else {
        return;
    };
    let coalesced = match &item {
        Deferred::Hotkey => queue
            .iter()
            .any(|queued| matches!(queued, Deferred::Hotkey)),
        Deferred::Power => queue.iter().any(|queued| matches!(queued, Deferred::Power)),
        Deferred::Timer(timer) => queue
            .iter()
            .any(|queued| matches!(queued, Deferred::Timer(queued_timer) if queued_timer == timer)),
        Deferred::Temperature { generation, .. } => {
            let newer = queue.iter().any(|queued| {
                matches!(
                    queued,
                    Deferred::Temperature {
                        generation: queued_generation,
                        ..
                    } if *queued_generation > *generation
                )
            });
            if newer {
                true
            } else {
                queue.retain(|queued| {
                    !matches!(
                        queued,
                        Deferred::Temperature {
                            generation: queued_generation,
                            ..
                        } if *queued_generation <= *generation
                    )
                });
                false
            }
        }
        _ => false,
    };
    if coalesced {
        return;
    }
    if queue.len() >= 1024 {
        crate::log::error("deferred message queue overflow; dropping the oldest event");
        let _ = queue.pop_front();
    }
    queue.push_back(item);
}

const TIMER_POLL: usize = 1;
const TIMER_HOTKEY_RETRY: usize = 2;
const TIMER_SAVE: usize = 3;
const TIMER_UPDATE: usize = 4;
const TIMER_STATE: usize = 5;
const TIMER_TOGGLE: usize = 6;
const TIMER_TRAY_RETRY: usize = 7;

const HOTKEY_ID: i32 = 1;
const MAX_HOTKEY_RETRIES: u32 = 4;

const ID_ENABLE: u16 = 100;
const ID_DISABLE: u16 = 101;
const ID_HOTKEY_BASE: u16 = 200;
const ID_HOTKEY_CUSTOM: u16 = 210;
const ID_HOTKEY_OFF: u16 = 211;
const ID_AUTOSTART: u16 = 300;
const ID_LANG_BASE: u16 = 310;
const ID_RESTORE: u16 = 320;
const ID_NOTIFICATIONS: u16 = 321;
const ID_AUTOUPDATE: u16 = 322;
const ID_CHECKNOW: u16 = 323;
const ID_TEMP_SHOW: u16 = 330;
const ID_TEMP_CELSIUS: u16 = 331;
const ID_TEMP_FAHRENHEIT: u16 = 332;
const ID_EXIT: u16 = 400;
const ID_GITHUB: u16 = 500;

const POLL_INTERVAL_MS: u32 = 120_000;
const HOTKEY_RETRY_MS: u32 = 500;
const SAVE_DEBOUNCE_MS: u32 = 500;
const SAVE_RETRY_MS: u32 = 5_000;
const STARTUP_UPDATE_DELAY_MS: u32 = 15_000;
const STATE_RETRY_MS: u32 = 2_000;
const TRAY_RETRY_MS: u32 = 1_000;
const TRAY_RETRY_MAX: u32 = 5;

const GITHUB_URL: &str = "https://github.com/vornixbit/CPU-TurboBoost-Toggle";

pub fn title() -> String {
    format!("{APP_NAME} v{}", env!("TT_VERSION"))
}

pub struct App {
    hwnd: HWND,
    config: AppConfig,
    turbo_on: bool,
    initial_state: Option<bool>,
    icon_on: HICON,
    icon_off: HICON,
    copilot: CopilotHook,
    hotkey_enabled: bool,
    hotkey: Hotkey,
    retry_prev: Option<Hotkey>,
    retry_prev_enabled: bool,
    retry_remaining: u32,
    registered_hotkey: Option<Hotkey>,
    applying: bool,
    toggle_generation: u64,
    exiting: bool,
    shutting_down: bool,
    restored: bool,
    notifications: bool,
    auto_update: bool,
    restore_on_exit: bool,
    autostart_cached: bool,
    autostart_busy: bool,
    last_autostart_check: Option<Instant>,
    checking_updates: bool,
    update_url: String,
    update_armed: bool,
    update_armed_for: String,
    last_balloon: Option<Instant>,
    last_balloon_text: String,
    last_mode_notify: Option<Instant>,
    config_dirty: bool,
    taskbar_created: u32,
    tray_retry_remaining: u32,
    show_temperature: bool,
    temperature_unit: TemperatureUnit,
    temperature: Option<TemperatureService>,
    detached_temperature_workers: Vec<std::thread::JoinHandle<()>>,
    temp_icon: Option<IconHandle>,
    temperature_generation: u64,
    temperature_tenths: Option<i32>,
    temperature_severity: Severity,
    temperature_icon_severity: Severity,
    temperature_display: Option<i32>,
    temperature_icon_size: i32,
    temperature_icon_added: bool,
}

impl App {
    pub fn new(config: AppConfig) -> Self {
        let initial_state = power::read_state();
        let turbo_on = initial_state.unwrap_or(false);
        let show_temperature = config.show_temperature;
        let temperature_unit = config.temperature_unit;
        RESTORE_ON_EXIT.store(config.restore_on_exit, Ordering::Release);
        Self {
            hwnd: HWND::default(),
            hotkey: config.hotkey,
            hotkey_enabled: config.hotkey_enabled,
            notifications: config.notifications,
            auto_update: config.auto_update,
            restore_on_exit: config.restore_on_exit,
            config,
            turbo_on,
            initial_state,
            icon_on: unsafe { win::load_icon(101) },
            icon_off: unsafe { win::load_icon(102) },
            copilot: CopilotHook::new(),
            retry_prev: None,
            retry_prev_enabled: true,
            retry_remaining: 0,
            registered_hotkey: None,
            applying: false,
            toggle_generation: 0,
            exiting: false,
            shutting_down: false,
            restored: false,
            autostart_cached: false,
            autostart_busy: false,
            last_autostart_check: None,
            checking_updates: false,
            update_url: String::new(),
            update_armed: false,
            update_armed_for: String::new(),
            last_balloon: None,
            last_balloon_text: String::new(),
            last_mode_notify: None,
            config_dirty: false,
            taskbar_created: 0,
            tray_retry_remaining: 0,
            show_temperature,
            temperature_unit,
            temperature: None,
            detached_temperature_workers: Vec::new(),
            temp_icon: None,
            temperature_generation: 0,
            temperature_tenths: None,
            temperature_severity: Severity::Unavailable,
            temperature_icon_severity: Severity::Unavailable,
            temperature_display: None,
            temperature_icon_size: 0,
            temperature_icon_added: false,
        }
    }

    pub fn init(&mut self, cell: *const RefCell<App>) -> bool {
        if !self.create_window(cell) {
            return false;
        }
        let mut tray_ok = self.tray_add();
        for _ in 0..4 {
            if tray_ok {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
            tray_ok = self.tray_add();
        }
        if !tray_ok {
            return false;
        }
        if self.show_temperature {
            self.temperature_start();
        }
        self.autostart_busy = true;
        self.request_autostart_state();
        self.update_visuals();

        if self.hotkey_enabled && !self.register_hotkey(self.hotkey) {
            if hotkeys::is_copilot(self.hotkey.mods, self.hotkey.vk) {
                self.notify(localization::tr(Key::HotkeyFailed), true, false, false);
            } else {
                self.retry_prev = Some(self.hotkey);
                self.retry_prev_enabled = self.hotkey_enabled;
                self.start_hotkey_retry();
            }
        }

        unsafe {
            SetTimer(Some(self.hwnd), TIMER_POLL, POLL_INTERVAL_MS, None);
            if self.initial_state.is_none() {
                SetTimer(Some(self.hwnd), TIMER_STATE, STATE_RETRY_MS, None);
            }
            if self.auto_update {
                SetTimer(Some(self.hwnd), TIMER_UPDATE, STARTUP_UPDATE_DELAY_MS, None);
            }
        }
        true
    }

    fn create_window(&mut self, cell: *const RefCell<App>) -> bool {
        unsafe {
            let instance = win::hinstance();
            self.taskbar_created =
                RegisterWindowMessageW(win::pcwstr(&win::wide("TaskbarCreated")));
            if self.taskbar_created == 0 {
                log::error("RegisterWindowMessageW(TaskbarCreated) failed");
            }
            let class_name = win::wide("TurboToggleRustWindow");
            let class = WNDCLASSW {
                style: WNDCLASS_STYLES(0),
                lpfnWndProc: Some(wndproc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: instance,
                hIcon: self.icon_on,
                hCursor: Default::default(),
                hbrBackground: HBRUSH::default(),
                lpszMenuName: PCWSTR::null(),
                lpszClassName: win::pcwstr(&class_name),
            };
            if RegisterClassW(&class) == 0 {
                log::error(format!("RegisterClassW failed: {}", win::last_error()));
                return false;
            }
            let title = win::wide(&title());
            let hwnd = match CreateWindowExW(
                WINDOW_EX_STYLE(0),
                win::pcwstr(&class_name),
                win::pcwstr(&title),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            ) {
                Ok(hwnd) => hwnd,
                Err(error) => {
                    log::error(format!("CreateWindowExW failed: {error}"));
                    return false;
                }
            };
            self.hwnd = hwnd;
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, cell as isize);
            true
        }
    }

    fn nid(&self, flags: NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
        self.nid_for(1, flags)
    }

    fn nid_for(&self, uid: u32, flags: NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW::default();
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = self.hwnd;
        data.uID = uid;
        data.uFlags = flags;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = if self.turbo_on {
            self.icon_on
        } else {
            self.icon_off
        };
        fill_wide(&mut data.szTip, &self.tooltip());
        data
    }

    fn tray_add(&self) -> bool {
        let data = self.nid(NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP);
        let mut added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool();
        if !added {
            added = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool();
        }
        if !added {
            log::error("Shell_NotifyIconW(NIM_ADD/NIM_MODIFY) failed");
            return false;
        }
        let mut version = self.nid(NIF_MESSAGE);
        version.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        if !unsafe { Shell_NotifyIconW(NIM_SETVERSION, &version) }.as_bool() {
            log::error("Shell_NotifyIconW(NIM_SETVERSION) failed");
        }
        true
    }

    fn tray_remove(&self) {
        let data = self.nid(NIF_MESSAGE);
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
    }

    fn schedule_tray_retry(&mut self, ok: bool) {
        if ok {
            self.tray_retry_remaining = 0;
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(
                    Some(self.hwnd),
                    TIMER_TRAY_RETRY,
                );
            }
            return;
        }
        if self.tray_retry_remaining == 0 {
            self.tray_retry_remaining = TRAY_RETRY_MAX;
        }
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_TRAY_RETRY, TRAY_RETRY_MS, None);
        }
    }

    fn tooltip(&self) -> String {
        let hotkey = if self.hotkey_enabled {
            hotkeys::display_name(self.hotkey.mods, self.hotkey.vk)
        } else {
            localization::tr(Key::Disabled).to_owned()
        };
        let status = localization::tr(if self.turbo_on {
            Key::StatusOn
        } else {
            Key::StatusOff
        });
        win::truncate_tooltip(&format!("{status} [{hotkey}]"))
    }

    fn update_visuals(&self) {
        let data = self.nid(NIF_ICON | NIF_TIP | NIF_SHOWTIP);
        if !unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool() {
            log::error("Shell_NotifyIconW(NIM_MODIFY icon) failed");
        }
    }

    fn temperature_start(&mut self) {
        if self.temperature.is_some() {
            return;
        }
        self.reap_temperature_workers();
        self.temperature_generation = self.temperature_generation.wrapping_add(1);
        self.temperature_tenths = None;
        self.temperature_display = None;
        self.temperature_severity = Severity::Unavailable;
        self.temperature_icon_severity = Severity::Unavailable;
        self.temperature_icon_added = false;
        self.temperature_tray_add();
        self.temperature =
            TemperatureService::start(self.hwnd, WM_APP_TEMP, self.temperature_generation);
        if self.temperature.is_none() {
            log::error("failed to start the temperature worker");
            self.show_temperature = false;
            self.config.show_temperature = false;
            self.mark_dirty();
            self.temperature_stop();
        }
    }

    fn temperature_stop(&mut self) {
        self.temperature_generation = self.temperature_generation.wrapping_add(1);
        if let Some(mut service) = self.temperature.take() {
            if let Some(handle) = service.stop_detached() {
                self.detached_temperature_workers.push(handle);
            }
        }
        self.reap_temperature_workers();
        self.temperature_tray_remove();
        self.temp_icon = None;
        self.temperature_tenths = None;
        self.temperature_display = None;
        self.temperature_severity = Severity::Unavailable;
        self.temperature_icon_severity = Severity::Unavailable;
        self.temperature_icon_size = 0;
        self.temperature_icon_added = false;
    }

    fn restart_temperature_on_resume(&mut self) {
        if self.show_temperature {
            self.temperature_stop();
            self.temperature_start();
        }
    }

    fn reap_temperature_workers(&mut self) {
        self.detached_temperature_workers
            .retain(|handle| !handle.is_finished());
    }

    fn temperature_tray_add(&mut self) {
        if !self.show_temperature {
            return;
        }
        let size = temp_icon::icon_size(self.hwnd);
        if self.temp_icon.is_none() || self.temperature_icon_size != size {
            self.temp_icon = temp_icon::render_unavailable(size);
            self.temperature_icon_size = size;
            self.temperature_display = None;
            self.temperature_icon_severity = Severity::Unavailable;
            if self.temperature_tenths.is_none() {
                self.temperature_severity = Severity::Unavailable;
            }
        }
        let icon = match self.temp_icon.as_ref() {
            Some(icon) => icon,
            None => {
                self.temperature_icon_added = false;
                log::error("failed to render the temperature icon");
                return;
            }
        };

        let mut data = self.nid_for(2, NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP);
        data.hIcon = icon.raw();
        fill_wide(&mut data.szTip, &self.temperature_tooltip());
        let mut added = unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool();
        if !added {
            added = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool();
        }
        self.temperature_icon_added = added;
        if !added {
            log::error("Shell_NotifyIconW(NIM_ADD/NIM_MODIFY temperature) failed");
            return;
        }
        let mut version = self.nid_for(2, NIF_MESSAGE);
        version.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        if !unsafe { Shell_NotifyIconW(NIM_SETVERSION, &version) }.as_bool() {
            log::error("Shell_NotifyIconW(NIM_SETVERSION temperature) failed");
        }
    }

    fn temperature_tray_remove(&self) {
        let data = self.nid_for(2, NIF_MESSAGE);
        let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &data) };
    }

    fn temperature_tooltip(&self) -> String {
        let text = match self.temperature_tenths {
            Some(tenths) => format!(
                "CPU {} °{}",
                temperature::display_value(tenths, self.temperature_unit),
                self.temperature_unit.symbol()
            ),
            None => localization::tr(Key::TemperatureUnavailable).to_owned(),
        };
        win::truncate_tooltip(&text)
    }

    fn update_temp_icon(&mut self, force: bool) {
        if !self.show_temperature {
            return;
        }
        if !self.temperature_icon_added {
            self.temperature_tray_add();
            if !self.temperature_icon_added {
                return;
            }
        }
        if self.temp_icon.is_none() {
            return;
        }

        let size = temp_icon::icon_size(self.hwnd);
        let display = self
            .temperature_tenths
            .map(|tenths| temperature::display_value(tenths, self.temperature_unit));
        let severity = self.temperature_severity;
        if !temperature_icon_needs_update(
            force,
            self.temperature_icon_size,
            size,
            self.temperature_display,
            display,
            self.temperature_icon_severity,
            severity,
        ) {
            return;
        }

        let icon = match display {
            Some(value) => temp_icon::render(value, severity, size),
            None => temp_icon::render_unavailable(size),
        };
        let Some(icon) = icon else {
            log::error("failed to render the temperature icon");
            return;
        };

        let mut data = self.nid_for(2, NIF_ICON | NIF_TIP | NIF_SHOWTIP);
        data.hIcon = icon.raw();
        fill_wide(&mut data.szTip, &self.temperature_tooltip());
        if unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool() {
            self.temp_icon = Some(icon);
            self.temperature_icon_size = size;
            self.temperature_display = display;
            self.temperature_icon_severity = severity;
        } else {
            self.temperature_icon_added = false;
            log::error("Shell_NotifyIconW(NIM_MODIFY temperature) failed");
        }
    }

    fn on_temperature(&mut self, generation: u64, value: Option<i32>) {
        if generation != self.temperature_generation || !self.show_temperature {
            return;
        }
        match value {
            Some(tenths) => {
                self.temperature_tenths = Some(tenths);
                self.temperature_severity =
                    temperature::severity(tenths, Some(self.temperature_severity));
                self.update_temp_icon(false);
            }
            None => {
                self.temperature_tenths = None;
                self.temperature_severity = Severity::Unavailable;
                self.update_temp_icon(false);
            }
        }
    }

    fn toggle_temperature(&mut self) {
        self.show_temperature = !self.show_temperature;
        self.config.show_temperature = self.show_temperature;
        self.mark_dirty();
        if self.show_temperature {
            self.temperature_start();
        } else {
            self.temperature_stop();
        }
    }

    fn set_temperature_unit(&mut self, unit: TemperatureUnit) {
        if self.temperature_unit == unit {
            return;
        }
        self.temperature_unit = unit;
        self.config.temperature_unit = unit;
        self.mark_dirty();
        self.update_temp_icon(true);
    }

    fn notify(
        &mut self,
        text: &str,
        important: bool,
        update_balloon: bool,
        skip_rate_limit: bool,
    ) -> bool {
        if !update_balloon {
            self.update_armed = false;
        }
        if (!self.notifications && !important) || self.exiting {
            return false;
        }
        let now = Instant::now();
        if let Some(last) = self.last_balloon {
            let age = now.duration_since(last);
            if !important && !skip_rate_limit && age < Duration::from_secs(2) {
                return false;
            }
            if (important || skip_rate_limit)
                && text == self.last_balloon_text
                && age < Duration::from_secs(10)
            {
                return false;
            }
        }

        let mut data = self.nid(NIF_INFO);
        fill_wide(&mut data.szInfoTitle, APP_NAME);
        fill_wide(&mut data.szInfo, text);
        data.dwInfoFlags = NIIF_INFO;
        let shown = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) }.as_bool();
        if shown {
            self.last_balloon = Some(now);
            self.last_balloon_text = text.to_owned();
        } else {
            log::error("Shell_NotifyIconW(NIM_MODIFY info) failed");
        }
        shown
    }

    fn notify_mode_change(&mut self, text: &str) {
        if !mode_notify_allowed(self.last_mode_notify) {
            return;
        }
        if self.notify(text, false, false, true) {
            self.last_mode_notify = Some(Instant::now());
        }
    }

    pub fn handle(&mut self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        match msg {
            WM_TRAY => {
                self.on_tray(lparam);
                LRESULT(0)
            }
            WM_HOTKEY => {
                if wparam.0 as i32 == HOTKEY_ID {
                    self.set_state(None);
                }
                LRESULT(0)
            }
            WM_APP_HOTKEY => {
                self.set_state(None);
                LRESULT(0)
            }
            WM_APP_AUTOSTART => {
                self.on_autostart_done(wparam.0 != 0, lparam.0 != 0);
                LRESULT(0)
            }
            WM_APP_AUTOSTART_STATE => {
                self.autostart_cached = wparam.0 != 0;
                self.autostart_busy = false;
                self.last_autostart_check = Some(Instant::now());
                LRESULT(0)
            }
            WM_APP_TOGGLE_DONE => {
                if lparam.0 == 0 {
                    return LRESULT(0);
                }
                let outcome = unsafe { *Box::from_raw(lparam.0 as *mut ToggleOutcome) };
                self.on_toggle_done(outcome);
                LRESULT(0)
            }
            WM_APP_UPDATE => {
                if lparam.0 == 0 {
                    return LRESULT(0);
                }
                let manual = wparam.0 != 0;
                let result = unsafe { *Box::from_raw(lparam.0 as *mut updater::CheckResult) };
                self.on_update_result(result, manual);
                LRESULT(0)
            }
            WM_APP_TEMP => {
                self.on_temperature(wparam.0 as u64, temperature_value(lparam));
                LRESULT(0)
            }
            WM_TIMER => {
                self.on_timer(wparam.0);
                LRESULT(0)
            }
            WM_POWERBROADCAST => {
                let power_event = wparam.0 as u32;
                if matches!(
                    power_event,
                    PBT_APMPOWERSTATUSCHANGE
                        | PBT_APMRESUMEAUTOMATIC
                        | PBT_APMRESUMESUSPEND
                        | PBT_POWERSETTINGCHANGE
                        | PBT_APMSUSPEND
                ) {
                    self.on_power_changed();
                    if matches!(power_event, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) {
                        self.restart_temperature_on_resume();
                    }
                    LRESULT(1)
                } else {
                    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
                }
            }
            WM_QUERYENDSESSION => LRESULT(1),
            WM_ENDSESSION => {
                if wparam.0 != 0 {
                    self.exiting = true;
                    self.shutdown();
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    unsafe { PostQuitMessage(0) };
                }
                LRESULT(0)
            }
            _ if self.taskbar_created != 0 && msg == self.taskbar_created => {
                let main_ok = self.tray_add();
                let temp_ok = if self.show_temperature {
                    self.temperature_tray_add();
                    self.update_temp_icon(false);
                    self.temperature_icon_added
                } else {
                    true
                };
                self.schedule_tray_retry(main_ok && temp_ok);
                LRESULT(0)
            }
            WM_DPICHANGED => {
                self.icon_on = unsafe { win::load_icon(101) };
                self.icon_off = unsafe { win::load_icon(102) };
                self.update_visuals();
                self.update_temp_icon(true);
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
            WM_CLOSE => {
                self.exit_app();
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn on_tray(&mut self, lparam: LPARAM) {
        let event = tray_event(lparam);
        let icon = tray_icon_id(lparam);
        if event == WM_CONTEXTMENU || event == WM_RBUTTONUP {
            self.show_menu();
        } else if event == NIN_BALLOONUSERCLICK && icon == 1 && self.update_armed {
            self.update_armed = false;
            self.open_url(&self.update_url);
        }
    }

    fn show_menu(&mut self) {
        if !self.autostart_busy {
            self.request_autostart_state();
        }
        let mut point = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut point);
            let _ = SetForegroundWindow(self.hwnd);
        }

        let Some(menu) = MenuHandle::new() else {
            return;
        };
        unsafe {
            append_item(menu.raw(), MF_STRING | MF_GRAYED, 0, &title());
            append_separator(menu.raw());
            append_item(
                menu.raw(),
                MF_STRING
                    | if self.turbo_on {
                        MF_CHECKED
                    } else {
                        MF_UNCHECKED
                    },
                ID_ENABLE,
                localization::tr(Key::Enable),
            );
            append_item(
                menu.raw(),
                MF_STRING
                    | if self.turbo_on {
                        MF_UNCHECKED
                    } else {
                        MF_CHECKED
                    },
                ID_DISABLE,
                localization::tr(Key::Disable),
            );
            append_separator(menu.raw());

            let hotkey_menu = build_hotkey_menu(self.hotkey_enabled, self.hotkey, self.applying);
            if let Some(submenu) = hotkey_menu {
                append_submenu(menu.raw(), localization::tr(Key::Hotkey), submenu);
            }
            let settings_menu = build_settings_menu(SettingsMenuState {
                autostart: self.autostart_cached,
                autostart_busy: self.autostart_busy,
                restore: self.restore_on_exit,
                notifications: self.notifications,
                auto_update: self.auto_update,
                checking_updates: self.checking_updates,
                show_temperature: self.show_temperature,
                temperature_unit: self.temperature_unit,
                applying: self.applying,
            });
            if let Some(submenu) = settings_menu {
                append_submenu(menu.raw(), localization::tr(Key::Settings), submenu);
            }
            append_item(
                menu.raw(),
                MF_STRING
                    | if self.applying {
                        MF_GRAYED
                    } else {
                        MF_UNCHECKED
                    },
                ID_GITHUB,
                "GitHub",
            );
            append_separator(menu.raw());
            append_item(menu.raw(), MF_STRING, ID_EXIT, localization::tr(Key::Exit));

            if self.applying {
                let mut ids = vec![
                    ID_ENABLE,
                    ID_DISABLE,
                    ID_HOTKEY_CUSTOM,
                    ID_HOTKEY_OFF,
                    ID_AUTOSTART,
                    ID_RESTORE,
                    ID_NOTIFICATIONS,
                    ID_AUTOUPDATE,
                    ID_CHECKNOW,
                    ID_TEMP_SHOW,
                    ID_TEMP_CELSIUS,
                    ID_TEMP_FAHRENHEIT,
                ];
                ids.extend((0..hotkeys::PRESETS.len()).map(|index| ID_HOTKEY_BASE + index as u16));
                ids.extend((0..localization::LANGS.len()).map(|index| ID_LANG_BASE + index as u16));
                for id in ids {
                    let _ = EnableMenuItem(menu.raw(), id as u32, MF_BYCOMMAND | MF_GRAYED);
                }
            }

            let command = TrackPopupMenuEx(
                menu.raw(),
                (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY).0,
                point.x,
                point.y,
                self.hwnd,
                None,
            );
            let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            if command.0 != 0 {
                self.dispatch(command.0 as u16);
            }
        }
    }

    fn dispatch(&mut self, command: u16) {
        if self.applying && command != ID_EXIT {
            return;
        }
        match command {
            ID_ENABLE => self.set_state(Some(true)),
            ID_DISABLE => self.set_state(Some(false)),
            ID_HOTKEY_CUSTOM => self.capture_hotkey(),
            ID_HOTKEY_OFF => self.set_hotkey_enabled(!self.hotkey_enabled),
            ID_AUTOSTART => self.toggle_autostart(),
            ID_RESTORE => self.toggle_restore(),
            ID_NOTIFICATIONS => self.toggle_notifications(),
            ID_AUTOUPDATE => self.toggle_auto_update(),
            ID_CHECKNOW => self.check_updates(true),
            ID_TEMP_SHOW => self.toggle_temperature(),
            ID_TEMP_CELSIUS => self.set_temperature_unit(TemperatureUnit::Celsius),
            ID_TEMP_FAHRENHEIT => self.set_temperature_unit(TemperatureUnit::Fahrenheit),
            ID_EXIT => self.exit_app(),
            ID_GITHUB => self.open_url(GITHUB_URL),
            _ if (ID_HOTKEY_BASE..ID_HOTKEY_BASE + hotkeys::PRESETS.len() as u16)
                .contains(&command) =>
            {
                let index = (command - ID_HOTKEY_BASE) as usize;
                let (_, mods, vk) = hotkeys::PRESETS[index];
                self.apply_hotkey(mods, vk, false);
            }
            _ if (ID_LANG_BASE..ID_LANG_BASE + localization::LANGS.len() as u16)
                .contains(&command) =>
            {
                let index = (command - ID_LANG_BASE) as usize;
                self.set_language(localization::LANGS[index]);
            }
            _ => {}
        }
    }

    fn set_state(&mut self, requested: Option<bool>) {
        if self.applying || self.exiting {
            return;
        }
        self.applying = true;
        if !self.set_state_inner(requested) {
            self.applying = false;
        }
    }

    fn set_state_inner(&mut self, requested: Option<bool>) -> bool {
        power::refresh_power_source();
        let Some(scheme) = power::get_active_scheme_fresh() else {
            self.notify(localization::tr(Key::CannotScheme), true, false, false);
            return false;
        };
        let overlay_before = power::get_active_overlay();
        let current = power::read_state_for(scheme, overlay_before);
        let Some(target) = requested.or_else(|| current.map(|value| !value)) else {
            self.notify(localization::tr(Key::CannotConfirm), true, false, false);
            return false;
        };
        let value = if target {
            power::VALUE_ON
        } else {
            power::VALUE_OFF
        };
        let _ = power::write_boost(scheme, value);

        let mut overlay_write_ok = true;
        let mut overlay_rc = None;
        if let Some(overlay) = overlay_before {
            let (ac, dc) = power::write_boost(overlay, value);
            overlay_write_ok = ac == 0 && dc == 0;
            overlay_rc = power::activate_overlay(overlay);
        }

        let Some(active_after) = power::get_active_scheme() else {
            self.notify(localization::tr(Key::CannotConfirm), true, false, false);
            return false;
        };
        if active_after != scheme || power::get_active_overlay() != overlay_before {
            self.notify(localization::tr(Key::CannotScheme), true, false, false);
            return false;
        }
        let _ = power::reapply_active_scheme(scheme);
        let fast = power::read_state();
        self.toggle_generation = self.toggle_generation.wrapping_add(1);
        let generation = self.toggle_generation;
        let hwnd = self.hwnd.0 as isize;
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_TOGGLE, 5_000, None);
        }
        std::thread::spawn(move || {
            let applied = power::verify_state(target, fast);
            let final_overlay = power::get_active_overlay();
            let outcome = ToggleOutcome {
                generation,
                target,
                applied,
                scheme,
                overlay_before,
                overlay_write_ok,
                overlay_rc,
                final_scheme: power::get_active_scheme(),
                final_overlay,
                final_state: power::read_state_for(scheme, final_overlay),
            };
            let pointer = Box::into_raw(Box::new(outcome));
            let hwnd = HWND(hwnd as *mut c_void);
            if unsafe {
                PostMessageW(
                    Some(hwnd),
                    WM_APP_TOGGLE_DONE,
                    WPARAM(0),
                    LPARAM(pointer as isize),
                )
            }
            .is_err()
            {
                unsafe { drop(Box::from_raw(pointer)) };
            }
        });
        true
    }

    fn on_toggle_done(&mut self, outcome: ToggleOutcome) {
        if outcome.generation != self.toggle_generation {
            return;
        }
        unsafe {
            let _ =
                windows::Win32::UI::WindowsAndMessaging::KillTimer(Some(self.hwnd), TIMER_TOGGLE);
        }
        self.applying = false;
        if self.exiting || self.shutting_down {
            return;
        }
        if outcome.final_scheme != Some(outcome.scheme)
            || outcome.final_overlay != outcome.overlay_before
        {
            self.notify(localization::tr(Key::CannotScheme), true, false, false);
            return;
        }
        if let Some(value) = outcome.final_state {
            self.turbo_on = value;
        } else if outcome.applied {
            self.turbo_on = outcome.target;
        }
        self.update_visuals();
        if outcome.final_state.is_none() {
            self.notify(localization::tr(Key::CannotConfirm), true, false, false);
        } else if outcome.final_state == Some(outcome.target) {
            self.notify_mode_change(localization::tr(if self.turbo_on {
                Key::TurboEnabled
            } else {
                Key::TurboDisabled
            }));
        } else if outcome.overlay_before.is_some()
            && outcome.overlay_write_ok
            && outcome.overlay_rc == Some(0)
        {
            self.notify(
                localization::tr(Key::PowerModeOverride),
                false,
                false,
                false,
            );
        } else {
            self.notify(localization::tr(Key::NotApplied), true, false, false);
        }
    }

    fn on_power_changed(&mut self) {
        if self.exiting || self.shutting_down {
            return;
        }
        power::refresh_power_source();
        power::invalidate_scheme_cache();
        if let Some(state) = power::read_state() {
            if state != self.turbo_on && !self.applying {
                self.turbo_on = state;
                self.update_visuals();
            }
        }
    }

    fn register_hotkey(&mut self, hotkey: Hotkey) -> bool {
        if self.registered_hotkey == Some(hotkey) {
            return true;
        }
        self.unregister_hotkey();
        let ok = if hotkeys::is_copilot(hotkey.mods, hotkey.vk) {
            self.copilot.install(self.hwnd)
        } else {
            unsafe {
                RegisterHotKey(
                    Some(self.hwnd),
                    HOTKEY_ID,
                    HOT_KEY_MODIFIERS(hotkey.mods) | MOD_NOREPEAT,
                    hotkey.vk,
                )
                .is_ok()
            }
        };
        self.registered_hotkey = ok.then_some(hotkey);
        ok
    }

    fn unregister_hotkey(&mut self) {
        unsafe {
            let _ = UnregisterHotKey(Some(self.hwnd), HOTKEY_ID);
        }
        self.copilot.uninstall();
        self.registered_hotkey = None;
    }

    fn start_hotkey_retry(&mut self) {
        self.retry_remaining = MAX_HOTKEY_RETRIES;
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_HOTKEY_RETRY, HOTKEY_RETRY_MS, None);
        }
    }

    fn stop_hotkey_retry(&mut self) {
        self.retry_remaining = 0;
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(
                Some(self.hwnd),
                TIMER_HOTKEY_RETRY,
            );
        }
    }

    fn hotkey_retry_tick(&mut self) {
        if self.exiting || !self.hotkey_enabled {
            self.stop_hotkey_retry();
            return;
        }
        if hotkeys::is_copilot(self.hotkey.mods, self.hotkey.vk) {
            self.stop_hotkey_retry();
            return;
        }
        if self.register_hotkey(self.hotkey) {
            self.stop_hotkey_retry();
            self.notify(
                &format!(
                    "{} {}",
                    localization::tr(Key::HotkeySet),
                    hotkeys::display_name(self.hotkey.mods, self.hotkey.vk)
                ),
                false,
                false,
                false,
            );
            self.update_visuals();
            return;
        }
        self.retry_remaining = self.retry_remaining.saturating_sub(1);
        if self.retry_remaining > 0 {
            return;
        }
        self.stop_hotkey_retry();
        if self.retry_prev == Some(self.hotkey) {
            self.hotkey_enabled = false;
            self.config.hotkey_enabled = false;
            self.mark_dirty();
            self.update_visuals();
            self.notify(localization::tr(Key::HotkeyFailed), true, false, false);
        } else if let Some(previous) = self.retry_prev {
            self.hotkey = previous;
            self.config.hotkey = previous;
            self.hotkey_enabled = self.retry_prev_enabled;
            self.config.hotkey_enabled = self.retry_prev_enabled;
            if self.retry_prev_enabled {
                let _ = self.register_hotkey(previous);
            }
            self.mark_dirty();
            self.update_visuals();
            self.notify(localization::tr(Key::HotkeyFailed), true, false, false);
        }
    }

    fn apply_hotkey(&mut self, mods: u32, vk: u32, copilot_held: bool) {
        if !hotkeys::is_supported_combo(mods, vk) {
            return;
        }
        let previous = self.hotkey;
        let previous_enabled = self.hotkey_enabled;
        let previous_config = self.config.hotkey;
        let previous_config_enabled = self.config.hotkey_enabled;

        self.hotkey = Hotkey { mods, vk };
        self.hotkey_enabled = true;
        self.config.hotkey = self.hotkey;
        self.config.hotkey_enabled = true;

        if self.register_hotkey(self.hotkey) {
            self.stop_hotkey_retry();
            if copilot_held {
                self.copilot.ignore_until_key_up();
            }
            self.mark_dirty();
            self.update_visuals();
            self.notify(
                &format!(
                    "{} {}",
                    localization::tr(Key::HotkeySet),
                    hotkeys::display_name(mods, vk)
                ),
                false,
                false,
                false,
            );
            return;
        }

        if !hotkeys::is_copilot(mods, vk) && !hotkeys::is_copilot(previous.mods, previous.vk) {
            self.stop_hotkey_retry();
            self.retry_prev = Some(previous);
            self.retry_prev_enabled = previous_enabled;
            self.mark_dirty();
            self.update_visuals();
            self.notify(localization::tr(Key::HotkeyBusy), true, false, false);
            self.start_hotkey_retry();
            return;
        }

        self.hotkey = previous;
        self.hotkey_enabled = previous_enabled;
        self.config.hotkey = previous_config;
        self.config.hotkey_enabled = previous_config_enabled;
        if previous_enabled {
            let _ = self.register_hotkey(previous);
        } else {
            self.unregister_hotkey();
        }
        self.mark_dirty();
        self.update_visuals();
        self.notify(localization::tr(Key::HotkeyFailed), true, false, false);
    }

    fn set_hotkey_enabled(&mut self, enabled: bool) {
        self.hotkey_enabled = enabled;
        self.config.hotkey_enabled = enabled;
        if enabled {
            if self.register_hotkey(self.hotkey) {
                self.stop_hotkey_retry();
                self.notify(
                    &format!(
                        "{} {}",
                        localization::tr(Key::HotkeySet),
                        hotkeys::display_name(self.hotkey.mods, self.hotkey.vk)
                    ),
                    false,
                    false,
                    false,
                );
            } else if hotkeys::is_copilot(self.hotkey.mods, self.hotkey.vk) {
                self.notify(localization::tr(Key::HotkeyFailed), true, false, false);
            } else {
                self.retry_prev = Some(self.hotkey);
                self.retry_prev_enabled = true;
                self.start_hotkey_retry();
            }
        } else {
            self.unregister_hotkey();
            self.stop_hotkey_retry();
            self.notify(localization::tr(Key::HotkeyDisabled), false, false, false);
        }
        self.mark_dirty();
        self.update_visuals();
    }

    fn capture_hotkey(&mut self) {
        let was_enabled = self.hotkey_enabled;
        self.stop_hotkey_retry();
        self.unregister_hotkey();
        self.copilot.set_suspended(true);
        let result = capture::capture(self.hwnd);
        self.copilot.set_suspended(false);

        let (captured, message) = match result {
            capture::CaptureResult::Captured(mods, vk, copilot_held) => {
                (Some((mods, vk, copilot_held)), None)
            }
            capture::CaptureResult::Cancelled => (None, None),
            capture::CaptureResult::TimedOut => (None, Some(Key::CaptureNone)),
            capture::CaptureResult::HookFailed => (None, Some(Key::HotkeyFailed)),
        };

        if let Some((mods, vk, copilot_held)) = captured {
            self.apply_hotkey(mods, vk, copilot_held);
            return;
        }

        if was_enabled {
            if !self.register_hotkey(self.hotkey) {
                self.retry_prev = Some(self.hotkey);
                self.retry_prev_enabled = true;
                self.start_hotkey_retry();
            }
        }
        if let Some(key) = message {
            let important = key == Key::HotkeyFailed;
            self.notify(localization::tr(key), important, false, false);
        }
    }

    fn set_language(&mut self, code: &str) {
        if !localization::is_supported(code) || localization::language() == code {
            return;
        }
        localization::set_language(code);
        self.config.lang = code.to_owned();
        self.mark_dirty();
        self.update_visuals();
        self.update_temp_icon(true);
    }

    fn toggle_restore(&mut self) {
        self.restore_on_exit = !self.restore_on_exit;
        self.config.restore_on_exit = self.restore_on_exit;
        RESTORE_ON_EXIT.store(self.restore_on_exit, Ordering::Release);
        self.mark_dirty();
    }

    fn toggle_notifications(&mut self) {
        self.notifications = !self.notifications;
        self.config.notifications = self.notifications;
        self.mark_dirty();
    }

    fn toggle_auto_update(&mut self) {
        self.auto_update = !self.auto_update;
        self.config.auto_update = self.auto_update;
        self.mark_dirty();
    }

    fn request_autostart_state(&mut self) {
        if self
            .last_autostart_check
            .is_some_and(|last| last.elapsed() < Duration::from_secs(30))
        {
            return;
        }
        self.last_autostart_check = Some(Instant::now());
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let enabled = autostart::is_enabled();
            let hwnd = HWND(hwnd as *mut c_void);
            let _ = unsafe {
                PostMessageW(
                    Some(hwnd),
                    WM_APP_AUTOSTART_STATE,
                    WPARAM(enabled as usize),
                    LPARAM(0),
                )
            };
        });
    }

    fn toggle_autostart(&mut self) {
        if self.autostart_busy {
            return;
        }
        self.autostart_busy = true;
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let target = !autostart::is_enabled();
            let ok = autostart::set_enabled(target);
            let hwnd = HWND(hwnd as *mut c_void);
            let _ = unsafe {
                PostMessageW(
                    Some(hwnd),
                    WM_APP_AUTOSTART,
                    WPARAM(ok as usize),
                    LPARAM(target as isize),
                )
            };
        });
    }

    fn on_autostart_done(&mut self, ok: bool, target: bool) {
        self.autostart_busy = false;
        self.last_autostart_check = Some(Instant::now());
        if ok {
            self.autostart_cached = target;
            self.notify(
                localization::tr(if target {
                    Key::AutostartOn
                } else {
                    Key::AutostartOff
                }),
                false,
                false,
                false,
            );
        } else {
            self.notify(localization::tr(Key::AutostartError), true, false, false);
        }
    }

    fn check_updates(&mut self, manual: bool) {
        if self.checking_updates || self.exiting {
            return;
        }
        self.checking_updates = true;
        let hwnd = self.hwnd.0 as isize;
        std::thread::spawn(move || {
            let result = updater::check();
            let ptr = Box::into_raw(Box::new(result));
            let hwnd = HWND(hwnd as *mut c_void);
            if unsafe {
                PostMessageW(
                    Some(hwnd),
                    WM_APP_UPDATE,
                    WPARAM(manual as usize),
                    LPARAM(ptr as isize),
                )
            }
            .is_err()
            {
                unsafe { drop(Box::from_raw(ptr)) };
            }
        });
    }

    fn on_update_result(&mut self, result: updater::CheckResult, manual: bool) {
        self.checking_updates = false;
        if result.status == updater::Status::Available {
            self.update_url = result.url.clone();
            if manual {
                self.update_armed_for = result.tag.clone();
                self.update_armed = false;
                let open = win::message_box_yes_no(
                    &format!(
                        "{} {}\n{}",
                        localization::tr(Key::UpdateAvailable),
                        result.tag,
                        localization::tr(Key::OpenReleasesPage)
                    ),
                    APP_NAME,
                );
                if open {
                    self.open_url(&self.update_url);
                }
            } else if self.update_armed_for != result.tag {
                self.update_armed_for = result.tag.clone();
                self.update_armed = self.notify(
                    &format!("{} {}", localization::tr(Key::UpdateAvailable), result.tag),
                    false,
                    true,
                    false,
                );
            }
        } else {
            self.update_url.clear();
            self.update_armed = false;
            self.update_armed_for.clear();
            if manual {
                if result.status == updater::Status::Failed && !result.url.is_empty() {
                    self.update_url = result.url.clone();
                    let open = win::message_box_yes_no(
                        &format!(
                            "{}\n{}",
                            localization::tr(Key::UpdateCheckFailed),
                            localization::tr(Key::OpenReleasesPage)
                        ),
                        APP_NAME,
                    );
                    if open {
                        self.open_url(&self.update_url);
                    }
                } else {
                    let key = match result.status {
                        updater::Status::UpToDate => Key::UpToDate,
                        updater::Status::NoReleases => Key::NoReleases,
                        _ => Key::UpdateCheckFailed,
                    };
                    win::message_box_ok(localization::tr(key), APP_NAME);
                }
            }
        }
    }

    fn open_url(&self, url: &str) {
        if !url.trim().to_ascii_lowercase().starts_with("https://") {
            return;
        }
        let operation = win::wide("open");
        let url = win::wide(url);
        let result = unsafe {
            ShellExecuteW(
                Some(self.hwnd),
                win::pcwstr(&operation),
                win::pcwstr(&url),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if result.0 as isize <= 32 {
            log::error("ShellExecuteW failed to open a URL");
        }
    }

    fn mark_dirty(&mut self) {
        self.config_dirty = true;
        if !self.exiting {
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_SAVE, SAVE_DEBOUNCE_MS, None);
            }
        }
    }

    fn save_config(&mut self) -> bool {
        if config::save(&self.config) {
            self.config_dirty = false;
            true
        } else {
            false
        }
    }

    pub fn drain_deferred(&mut self) {
        loop {
            let item = deferred_queue()
                .lock()
                .ok()
                .and_then(|mut queue| queue.pop_front());
            let Some(item) = item else {
                break;
            };
            match item {
                Deferred::Update { result, manual } => {
                    self.on_update_result(*result, manual);
                }
                Deferred::Toggle(result) => self.on_toggle_done(*result),
                Deferred::Autostart { ok, target } => self.on_autostart_done(ok, target),
                Deferred::AutostartState(enabled) => {
                    self.autostart_cached = enabled;
                    self.autostart_busy = false;
                    self.last_autostart_check = Some(Instant::now());
                }
                Deferred::Hotkey => self.set_state(None),
                Deferred::Timer(timer) => self.on_timer(timer),
                Deferred::Power => self.on_power_changed(),
                Deferred::Temperature { generation, value } => {
                    self.on_temperature(generation, value)
                }
            }
        }
    }

    fn on_timer(&mut self, timer: usize) {
        match timer {
            TIMER_POLL => {
                self.reap_temperature_workers();
                self.on_power_changed();
            }
            TIMER_STATE => {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(
                        Some(self.hwnd),
                        TIMER_STATE,
                    );
                }
                self.on_power_changed();
            }
            TIMER_UPDATE => {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(
                        Some(self.hwnd),
                        TIMER_UPDATE,
                    );
                }
                if self.auto_update {
                    self.check_updates(false);
                }
            }
            TIMER_TOGGLE => {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(
                        Some(self.hwnd),
                        TIMER_TOGGLE,
                    );
                }
                if self.applying {
                    self.applying = false;
                    self.toggle_generation = self.toggle_generation.wrapping_add(1);
                    self.notify(localization::tr(Key::CannotConfirm), true, false, false);
                }
            }
            TIMER_SAVE => {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(
                        Some(self.hwnd),
                        TIMER_SAVE,
                    );
                }
                if self.config_dirty && !self.save_config() {
                    unsafe {
                        SetTimer(Some(self.hwnd), TIMER_SAVE, SAVE_RETRY_MS, None);
                    }
                }
            }
            TIMER_HOTKEY_RETRY => self.hotkey_retry_tick(),
            TIMER_TRAY_RETRY => {
                unsafe {
                    let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(
                        Some(self.hwnd),
                        TIMER_TRAY_RETRY,
                    );
                }
                if self.tray_retry_remaining == 0 {
                    return;
                }
                self.tray_retry_remaining -= 1;
                let main_ok = self.tray_add();
                let temp_ok = if self.show_temperature {
                    self.temperature_tray_add();
                    self.update_temp_icon(false);
                    self.temperature_icon_added
                } else {
                    true
                };
                if main_ok && temp_ok {
                    self.tray_retry_remaining = 0;
                } else if self.tray_retry_remaining > 0 {
                    unsafe {
                        SetTimer(Some(self.hwnd), TIMER_TRAY_RETRY, TRAY_RETRY_MS, None);
                    }
                }
            }
            _ => {}
        }
    }

    pub fn session_end(&mut self) {
        if self.shutting_down {
            return;
        }
        self.exiting = true;
        self.shutdown();
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        unsafe { PostQuitMessage(0) };
    }

    pub fn exit_app(&mut self) {
        if self.exiting {
            return;
        }
        self.exiting = true;
        self.shutdown();
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        unsafe { PostQuitMessage(0) };
    }

    pub fn shutdown(&mut self) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        power::request_shutdown();
        unsafe {
            for timer in [
                TIMER_POLL,
                TIMER_STATE,
                TIMER_UPDATE,
                TIMER_SAVE,
                TIMER_HOTKEY_RETRY,
                TIMER_TOGGLE,
                TIMER_TRAY_RETRY,
            ] {
                let _ = windows::Win32::UI::WindowsAndMessaging::KillTimer(Some(self.hwnd), timer);
            }
        }
        if self.config_dirty {
            self.save_config();
        }
        self.unregister_hotkey();
        self.temperature_tray_remove();
        self.tray_remove();
        if self.restore_on_exit && !self.restored {
            self.restored = true;
            let _ = power::restore_boost();
        }
        self.temperature_stop();
        self.detached_temperature_workers.clear();
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.shutdown();
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let pointer = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<App>;
    if pointer.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    let cell = unsafe { &*pointer };
    match cell.try_borrow_mut() {
        Ok(mut app) => app.handle(hwnd, msg, wparam, lparam),
        Err(_) => {
            if msg == WM_CLOSE {
                EXIT_REQUEST.store(true, Ordering::Release);
                return LRESULT(0);
            }
            if msg == WM_ENDSESSION {
                SESSION_END.store(true, Ordering::Release);
                if RESTORE_ON_EXIT.load(Ordering::Acquire) {
                    let _ = power::restore_boost();
                }
                return LRESULT(0);
            }
            if should_defer_message(msg) {
                let item = match msg {
                    WM_APP_UPDATE if lparam.0 != 0 => Some(Deferred::Update {
                        result: unsafe { Box::from_raw(lparam.0 as *mut updater::CheckResult) },
                        manual: wparam.0 != 0,
                    }),
                    WM_APP_TOGGLE_DONE if lparam.0 != 0 => Some(Deferred::Toggle(unsafe {
                        Box::from_raw(lparam.0 as *mut ToggleOutcome)
                    })),
                    WM_APP_AUTOSTART => Some(Deferred::Autostart {
                        ok: wparam.0 != 0,
                        target: lparam.0 != 0,
                    }),
                    WM_APP_AUTOSTART_STATE => Some(Deferred::AutostartState(wparam.0 != 0)),
                    WM_APP_TEMP => Some(Deferred::Temperature {
                        generation: wparam.0 as u64,
                        value: temperature_value(lparam),
                    }),
                    WM_HOTKEY | WM_APP_HOTKEY => Some(Deferred::Hotkey),
                    WM_TIMER => Some(Deferred::Timer(wparam.0)),
                    WM_POWERBROADCAST => Some(Deferred::Power),
                    _ => None,
                };
                if let Some(item) = item {
                    enqueue_deferred(item);
                }
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
    }
}

fn tray_event(lparam: LPARAM) -> u32 {
    (lparam.0 as u32) & 0xFFFF
}

fn tray_icon_id(lparam: LPARAM) -> u32 {
    (lparam.0 as u32 >> 16) & 0xFFFF
}

fn temperature_value(lparam: LPARAM) -> Option<i32> {
    if lparam.0 == i32::MIN as isize {
        None
    } else {
        Some(lparam.0 as i32)
    }
}

#[allow(clippy::too_many_arguments)]
fn temperature_icon_needs_update(
    force: bool,
    cached_size: i32,
    size: i32,
    cached_display: Option<i32>,
    display: Option<i32>,
    cached_severity: Severity,
    severity: Severity,
) -> bool {
    force || cached_size != size || cached_display != display || cached_severity != severity
}

fn mode_notify_allowed(last: Option<Instant>) -> bool {
    last.is_none_or(|last| last.elapsed() >= Duration::from_secs(5))
}

fn should_defer_message(msg: u32) -> bool {
    matches!(
        msg,
        WM_APP_UPDATE
            | WM_APP_TOGGLE_DONE
            | WM_APP_AUTOSTART
            | WM_APP_AUTOSTART_STATE
            | WM_APP_TEMP
            | WM_HOTKEY
            | WM_APP_HOTKEY
            | WM_TIMER
            | WM_POWERBROADCAST
    )
}

fn fill_wide(destination: &mut [u16], text: &str) {
    destination.fill(0);
    let limit = destination.len().saturating_sub(1);
    let mut units: Vec<u16> = text.encode_utf16().take(limit).collect();
    if units
        .last()
        .is_some_and(|unit| (0xD800..=0xDBFF).contains(unit))
    {
        units.pop();
    }
    for (slot, unit) in destination.iter_mut().zip(units) {
        *slot = unit;
    }
}

unsafe fn append_item(menu: HMENU, flags: MENU_ITEM_FLAGS, id: u16, text: &str) {
    let text = win::wide(text);
    let _ = unsafe { AppendMenuW(menu, flags, id as usize, win::pcwstr(&text)) };
}

unsafe fn append_separator(menu: HMENU) {
    let _ = unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) };
}

unsafe fn append_submenu(menu: HMENU, text: &str, submenu: MenuHandle) -> bool {
    let text = win::wide(text);
    let ok = unsafe { AppendMenuW(menu, MF_POPUP, submenu.raw().0 as usize, win::pcwstr(&text)) }
        .is_ok();
    if ok {
        let _ = submenu.into_raw();
    }
    ok
}

unsafe fn build_hotkey_menu(enabled: bool, current: Hotkey, applying: bool) -> Option<MenuHandle> {
    let menu = MenuHandle::new()?;
    let gray = if applying { MF_GRAYED } else { MF_UNCHECKED };
    for (index, (label, mods, vk)) in hotkeys::PRESETS.iter().enumerate() {
        let checked = enabled && current.mods == *mods && current.vk == *vk;
        unsafe {
            append_item(
                menu.raw(),
                MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED } | gray,
                ID_HOTKEY_BASE + index as u16,
                label,
            );
        }
    }
    unsafe {
        append_item(
            menu.raw(),
            MF_STRING | gray,
            ID_HOTKEY_CUSTOM,
            localization::tr(Key::Custom),
        );
        append_separator(menu.raw());
        append_item(
            menu.raw(),
            MF_STRING | if enabled { MF_UNCHECKED } else { MF_CHECKED } | gray,
            ID_HOTKEY_OFF,
            localization::tr(Key::Disabled),
        );
    }
    Some(menu)
}

struct SettingsMenuState {
    autostart: bool,
    autostart_busy: bool,
    restore: bool,
    notifications: bool,
    auto_update: bool,
    checking_updates: bool,
    show_temperature: bool,
    temperature_unit: TemperatureUnit,
    applying: bool,
}

unsafe fn build_settings_menu(state: SettingsMenuState) -> Option<MenuHandle> {
    let SettingsMenuState {
        autostart,
        autostart_busy,
        restore,
        notifications,
        auto_update,
        checking_updates,
        show_temperature,
        temperature_unit,
        applying,
    } = state;
    let menu = MenuHandle::new()?;
    let gray = if applying { MF_GRAYED } else { MF_UNCHECKED };
    let autostart_flags = MF_STRING
        | if autostart { MF_CHECKED } else { MF_UNCHECKED }
        | if autostart_busy || applying {
            MF_GRAYED
        } else {
            MF_UNCHECKED
        };
    unsafe {
        append_item(
            menu.raw(),
            autostart_flags,
            ID_AUTOSTART,
            localization::tr(Key::Autostart),
        );
        append_separator(menu.raw());

        let languages = MenuHandle::new()?;
        for (index, (code, _name)) in localization::LANG_NAMES.iter().enumerate() {
            let checked = localization::language() == *code;
            append_item(
                languages.raw(),
                MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED } | gray,
                ID_LANG_BASE + index as u16,
                localization::lang_name(code),
            );
        }
        if !append_submenu(menu.raw(), localization::tr(Key::Language), languages) {
            return None;
        }
        append_separator(menu.raw());
        append_item(
            menu.raw(),
            MF_STRING
                | if show_temperature {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                }
                | gray,
            ID_TEMP_SHOW,
            localization::tr(Key::ShowTemperature),
        );

        let units = MenuHandle::new()?;
        append_item(
            units.raw(),
            MF_STRING
                | if temperature_unit == TemperatureUnit::Celsius {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                }
                | gray,
            ID_TEMP_CELSIUS,
            localization::tr(Key::Celsius),
        );
        append_item(
            units.raw(),
            MF_STRING
                | if temperature_unit == TemperatureUnit::Fahrenheit {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                }
                | gray,
            ID_TEMP_FAHRENHEIT,
            localization::tr(Key::Fahrenheit),
        );
        if !append_submenu(menu.raw(), localization::tr(Key::TemperatureUnit), units) {
            return None;
        }
        append_separator(menu.raw());

        append_item(
            menu.raw(),
            MF_STRING | if restore { MF_CHECKED } else { MF_UNCHECKED } | gray,
            ID_RESTORE,
            localization::tr(Key::RestoreOnExit),
        );
        append_item(
            menu.raw(),
            MF_STRING
                | if notifications {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                }
                | gray,
            ID_NOTIFICATIONS,
            localization::tr(Key::Notifications),
        );
        append_separator(menu.raw());
        append_item(
            menu.raw(),
            MF_STRING
                | if auto_update {
                    MF_CHECKED
                } else {
                    MF_UNCHECKED
                }
                | gray,
            ID_AUTOUPDATE,
            localization::tr(Key::AutoUpdateCheck),
        );
        append_item(
            menu.raw(),
            MF_STRING
                | if checking_updates || applying {
                    MF_GRAYED
                } else {
                    MF_UNCHECKED
                },
            ID_CHECKNOW,
            localization::tr(Key::CheckUpdates),
        );
    }
    Some(menu)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_version_four_uses_low_word() {
        assert_eq!(tray_event(LPARAM(0x0001_007B)), WM_CONTEXTMENU);
        assert_eq!(tray_event(LPARAM(0x0001_0405)), NIN_BALLOONUSERCLICK);
        assert_eq!(tray_event(LPARAM(0x007B)), WM_CONTEXTMENU);
        assert_eq!(tray_icon_id(LPARAM(0x0002_007B)), 2);
        assert_eq!(tray_icon_id(LPARAM(0x007B)), 0);
    }

    #[test]
    fn temperature_payload_round_trips() {
        assert_eq!(temperature_value(LPARAM(590)), Some(590));
        assert_eq!(temperature_value(LPARAM(-10)), Some(-10));
        assert_eq!(temperature_value(LPARAM(i32::MIN as isize)), None);
    }

    #[test]
    fn temperature_icon_rebuilds_when_only_the_severity_changes() {
        assert!(temperature_icon_needs_update(
            false,
            16,
            16,
            Some(60),
            Some(60),
            Severity::Normal,
            Severity::Warm,
        ));
        assert!(!temperature_icon_needs_update(
            false,
            16,
            16,
            Some(60),
            Some(60),
            Severity::Warm,
            Severity::Warm,
        ));
        assert!(temperature_icon_needs_update(
            true,
            16,
            16,
            Some(60),
            Some(60),
            Severity::Warm,
            Severity::Warm,
        ));
        assert!(temperature_icon_needs_update(
            false,
            16,
            16,
            None,
            Some(60),
            Severity::Unavailable,
            Severity::Normal,
        ));
        assert!(temperature_icon_needs_update(
            false,
            16,
            16,
            Some(60),
            None,
            Severity::Warm,
            Severity::Unavailable,
        ));
    }

    #[test]
    fn defers_reentrant_events() {
        for message in [
            WM_APP_UPDATE,
            WM_APP_TOGGLE_DONE,
            WM_APP_AUTOSTART,
            WM_APP_AUTOSTART_STATE,
            WM_APP_TEMP,
            WM_HOTKEY,
            WM_APP_HOTKEY,
            WM_TIMER,
            WM_POWERBROADCAST,
        ] {
            assert!(
                should_defer_message(message),
                "message {message} must defer"
            );
        }
        assert!(!should_defer_message(WM_CLOSE));
        assert!(!should_defer_message(WM_ENDSESSION));
        assert!(!should_defer_message(WM_CONTEXTMENU));
    }

    #[test]
    fn deferred_hotkeys_are_coalesced() {
        if let Ok(mut queue) = deferred_queue().lock() {
            queue.clear();
        }
        enqueue_deferred(Deferred::Hotkey);
        enqueue_deferred(Deferred::Hotkey);
        let queue = deferred_queue().lock().unwrap();
        assert_eq!(queue.len(), 1);
        drop(queue);
        if let Ok(mut queue) = deferred_queue().lock() {
            queue.clear();
        }
    }

    #[test]
    fn deferred_temperatures_keep_only_the_latest_value() {
        if let Ok(mut queue) = deferred_queue().lock() {
            queue.clear();
        }
        enqueue_deferred(Deferred::Temperature {
            generation: 1,
            value: Some(100),
        });
        enqueue_deferred(Deferred::Temperature {
            generation: 2,
            value: Some(200),
        });
        let queue = deferred_queue().lock().unwrap();
        assert_eq!(queue.len(), 1);
        assert!(matches!(
            queue.front(),
            Some(Deferred::Temperature {
                generation: 2,
                value: Some(200)
            })
        ));
        drop(queue);
        if let Ok(mut queue) = deferred_queue().lock() {
            queue.clear();
        }
    }

    #[test]
    fn deferred_temperatures_do_not_discard_a_newer_generation() {
        if let Ok(mut queue) = deferred_queue().lock() {
            queue.clear();
        }
        enqueue_deferred(Deferred::Temperature {
            generation: 2,
            value: Some(200),
        });
        enqueue_deferred(Deferred::Temperature {
            generation: 1,
            value: Some(100),
        });
        let queue = deferred_queue().lock().unwrap();
        assert_eq!(queue.len(), 1);
        assert!(matches!(
            queue.front(),
            Some(Deferred::Temperature {
                generation: 2,
                value: Some(200)
            })
        ));
        drop(queue);
        if let Ok(mut queue) = deferred_queue().lock() {
            queue.clear();
        }
    }

    #[test]
    fn popup_menu_handle_is_owned() {
        let menu = MenuHandle::new().expect("CreatePopupMenu failed");
        assert!(!menu.raw().0.is_null());
    }

    #[test]
    fn mode_notifications_are_throttled() {
        assert!(mode_notify_allowed(None));
        assert!(!mode_notify_allowed(Some(Instant::now())));
        assert!(mode_notify_allowed(Some(
            Instant::now() - Duration::from_secs(6)
        )));
    }

    #[test]
    fn fill_wide_never_splits_a_surrogate_pair() {
        let mut buffer = [0u16; 3];
        fill_wide(&mut buffer, "🚀🚀");
        assert_eq!(buffer[2], 0);
        assert!(
            String::from_utf16_lossy(&buffer).is_empty()
                || !String::from_utf16_lossy(&buffer).contains('\u{FFFD}')
        );
    }
}
