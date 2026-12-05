use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Power::{
    GetSystemPowerStatus, PowerGetActiveScheme, PowerReadACValueIndex, PowerReadDCValueIndex,
    PowerSetActiveScheme, PowerWriteACValueIndex, PowerWriteDCValueIndex, SYSTEM_POWER_STATUS,
};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::core::{GUID, PCSTR};

use crate::win::{pcwstr, wide};

pub const VALUE_OFF: u32 = 0;
pub const VALUE_ON: u32 = 2;

const SUB_PROCESSOR: GUID = GUID::from_u128(0x54533251_82be_4824_96c1_47b60b740d00);
const PERF_BOOST_MODE: GUID = GUID::from_u128(0xbe337238_0d82_4146_a960_4f3749d470c7);
const MAX_MEMORY: usize = 64;

static MEMORY: OnceLock<Mutex<Memory>> = OnceLock::new();
static AC: OnceLock<Mutex<AcState>> = OnceLock::new();
static SCHEME_CACHE: OnceLock<Mutex<Option<(GUID, u64)>>> = OnceLock::new();

struct Memory {
    values: HashMap<(GUID, bool), u32>,
    order: VecDeque<(GUID, bool)>,
}

struct AcState {
    on_ac: bool,
    known: bool,
    checked_at: u64,
}

fn memory() -> &'static Mutex<Memory> {
    MEMORY.get_or_init(|| {
        Mutex::new(Memory {
            values: HashMap::new(),
            order: VecDeque::new(),
        })
    })
}

fn ac_state() -> &'static Mutex<AcState> {
    AC.get_or_init(|| {
        Mutex::new(AcState {
            on_ac: true,
            known: false,
            checked_at: 0,
        })
    })
}

fn scheme_cache() -> &'static Mutex<Option<(GUID, u64)>> {
    SCHEME_CACHE.get_or_init(|| Mutex::new(None))
}

pub fn get_active_scheme() -> Option<GUID> {
    get_active_scheme_cached(true)
}

pub fn get_active_scheme_fresh() -> Option<GUID> {
    get_active_scheme_cached(false)
}

fn get_active_scheme_cached(use_cache: bool) -> Option<GUID> {
    if use_cache {
        if let Ok(cache) = scheme_cache().lock() {
            if let Some((guid, at)) = *cache {
                if unsafe { GetTickCount64() }.saturating_sub(at) < 2_000 {
                    return Some(guid);
                }
            }
        }
    }
    let mut ptr: *mut GUID = std::ptr::null_mut();
    let rc = unsafe { PowerGetActiveScheme(None, &mut ptr) };
    if ptr.is_null() {
        return None;
    }
    if rc.0 != 0 {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(ptr as *mut core::ffi::c_void)));
        }
        return None;
    }
    let guid = unsafe { *ptr };
    unsafe {
        let _ = LocalFree(Some(HLOCAL(ptr as *mut core::ffi::c_void)));
    }
    if let Ok(mut cache) = scheme_cache().lock() {
        *cache = Some((guid, unsafe { GetTickCount64() }));
    }
    Some(guid)
}

pub fn invalidate_scheme_cache() {
    if let Ok(mut cache) = scheme_cache().lock() {
        *cache = None;
    }
}

type OverlayGet = unsafe extern "system" fn(*mut GUID) -> u32;
type OverlaySet = unsafe extern "system" fn(*const GUID) -> u32;

fn overlay_functions() -> Option<(OverlayGet, OverlaySet)> {
    static FUNCS: OnceLock<Option<(OverlayGet, OverlaySet)>> = OnceLock::new();
    *FUNCS.get_or_init(|| unsafe {
        let name = wide("powrprof.dll");
        let mut module = GetModuleHandleW(pcwstr(&name)).ok();
        if module.is_none() {
            module = LoadLibraryW(pcwstr(&name)).ok();
        }
        let module = module?;
        let get = GetProcAddress(module, PCSTR(b"PowerGetActualOverlayScheme\0".as_ptr()))?;
        let set = GetProcAddress(module, PCSTR(b"PowerSetActiveOverlayScheme\0".as_ptr()))?;
        let get: OverlayGet = std::mem::transmute(get);
        let set: OverlaySet = std::mem::transmute(set);
        Some((get, set))
    })
}

pub fn get_active_overlay() -> Option<GUID> {
    let (get, _) = overlay_functions()?;
    let mut guid = GUID::zeroed();
    let rc = unsafe { get(&mut guid) };
    if rc == 0 && guid != GUID::zeroed() {
        Some(guid)
    } else {
        None
    }
}

pub fn activate_overlay(guid: GUID) -> Option<u32> {
    let (_, set) = overlay_functions()?;
    invalidate_scheme_cache();
    Some(unsafe { set(&guid) })
}

pub fn on_ac_power() -> bool {
    let now = unsafe { GetTickCount64() };
    if let Ok(state) = ac_state().lock() {
        let ttl = if state.known { 30_000 } else { 5_000 };
        if now.saturating_sub(state.checked_at) < ttl {
            return state.on_ac;
        }
    }

    let mut status = SYSTEM_POWER_STATUS::default();
    let result = unsafe { GetSystemPowerStatus(&mut status) };
    let known = result.is_ok() && status.ACLineStatus != 255;
    let on_ac = if known {
        status.ACLineStatus != 0
    } else {
        ac_state().lock().map(|state| state.on_ac).unwrap_or(true)
    };

    if let Ok(mut state) = ac_state().lock() {
        state.on_ac = on_ac;
        state.known = known;
        state.checked_at = now;
    }
    on_ac
}

pub fn refresh_power_source() {
    if let Ok(mut state) = ac_state().lock() {
        state.checked_at = 0;
    }
}

fn remember(scheme: GUID, ac: bool, value: u32) {
    if value == VALUE_OFF {
        return;
    }
    let Ok(mut memory) = memory().lock() else {
        return;
    };
    let key = (scheme, ac);
    if !memory.values.contains_key(&key) {
        memory.order.push_back(key);
    }
    memory.values.insert(key, value);
    while memory.values.len() > MAX_MEMORY {
        if let Some(oldest) = memory.order.pop_front() {
            memory.values.remove(&oldest);
        }
    }
}

fn read_index(scheme: GUID, ac: bool) -> Option<u32> {
    let mut value = 0u32;
    let rc = if ac {
        unsafe {
            PowerReadACValueIndex(
                None,
                Some(&scheme),
                Some(&SUB_PROCESSOR),
                Some(&PERF_BOOST_MODE),
                &mut value,
            )
        }
        .0
    } else {
        unsafe {
            PowerReadDCValueIndex(
                None,
                Some(&scheme),
                Some(&SUB_PROCESSOR),
                Some(&PERF_BOOST_MODE),
                &mut value,
            )
        }
    };
    if rc != 0 {
        return None;
    }
    remember(scheme, ac, value);
    Some(value)
}

fn evaluate(value: Option<u32>) -> Option<bool> {
    value.map(|value| value != VALUE_OFF)
}

pub fn read_state() -> Option<bool> {
    let scheme = get_active_scheme()?;
    read_state_for(scheme, get_active_overlay())
}

pub fn read_state_for(scheme: GUID, overlay: Option<GUID>) -> Option<bool> {
    let ac = on_ac_power();
    let overlay_state = overlay.and_then(|overlay| evaluate(read_index(overlay, ac)));
    overlay_state.or_else(|| evaluate(read_index(scheme, ac)))
}

fn select_values(
    scheme: GUID,
    value: u32,
    current_ac: Option<u32>,
    current_dc: Option<u32>,
) -> (u32, u32) {
    if let Some(current) = current_ac.filter(|value| *value > 0) {
        remember(scheme, true, current);
    }
    if let Some(current) = current_dc.filter(|value| *value > 0) {
        remember(scheme, false, current);
    }
    if value == VALUE_OFF {
        return (VALUE_OFF, VALUE_OFF);
    }
    let memory = memory().lock().ok();
    let pick = |ac: bool| {
        memory
            .as_ref()
            .and_then(|memory| memory.values.get(&(scheme, ac)).copied())
            .unwrap_or(value)
    };
    (pick(true), pick(false))
}

pub fn write_boost(scheme: GUID, value: u32) -> (u32, u32) {
    invalidate_scheme_cache();
    if value == VALUE_OFF {
        let _ = read_index(scheme, true);
        let _ = read_index(scheme, false);
        let ac = unsafe {
            PowerWriteACValueIndex(
                None,
                &scheme,
                Some(&SUB_PROCESSOR),
                Some(&PERF_BOOST_MODE),
                VALUE_OFF,
            )
        }
        .0;
        let dc = unsafe {
            PowerWriteDCValueIndex(
                None,
                &scheme,
                Some(&SUB_PROCESSOR),
                Some(&PERF_BOOST_MODE),
                VALUE_OFF,
            )
        };
        return (ac, dc);
    }

    let current_ac = read_index(scheme, true);
    let current_dc = read_index(scheme, false);
    let (ac_value, dc_value) = select_values(scheme, value, current_ac, current_dc);
    let ac = unsafe {
        PowerWriteACValueIndex(
            None,
            &scheme,
            Some(&SUB_PROCESSOR),
            Some(&PERF_BOOST_MODE),
            ac_value,
        )
    }
    .0;
    let dc = unsafe {
        PowerWriteDCValueIndex(
            None,
            &scheme,
            Some(&SUB_PROCESSOR),
            Some(&PERF_BOOST_MODE),
            dc_value,
        )
    };
    (ac, dc)
}

pub fn reapply_active_scheme(scheme: GUID) -> u32 {
    invalidate_scheme_cache();
    unsafe { PowerSetActiveScheme(None, Some(&scheme)) }.0
}

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

pub fn request_shutdown() {
    SHUTDOWN.store(true, Ordering::Release);
}

pub fn verify_state(target: bool, known: Option<bool>) -> bool {
    if known == Some(target) {
        return true;
    }
    if known.is_none() {
        refresh_power_source();
        if read_state() == Some(target) {
            return true;
        }
    }
    let mut delay = 100u64;
    for _ in 0..5 {
        if SHUTDOWN.load(Ordering::Acquire) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(delay));
        if SHUTDOWN.load(Ordering::Acquire) {
            return false;
        }
        refresh_power_source();
        if read_state() == Some(target) {
            return true;
        }
        delay = (delay * 2).min(250);
    }
    false
}

pub fn restore_boost() -> bool {
    refresh_power_source();
    let Some(scheme) = get_active_scheme_fresh() else {
        return false;
    };
    let _ = write_boost(scheme, VALUE_ON);
    if let Some(overlay) = get_active_overlay() {
        let _ = write_boost(overlay, VALUE_ON);
        let _ = activate_overlay(overlay);
    }
    if get_active_scheme().is_some_and(|current| current == scheme) {
        let _ = reapply_active_scheme(scheme);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn remembers_non_zero_values_per_source() {
        let _guard = TEST_LOCK.lock().unwrap();
        let scheme = GUID::from_u128(0x99999999_8888_7777_6666_555555555555);
        if let Ok(mut memory) = memory().lock() {
            memory.values.clear();
            memory.order.clear();
        }
        let first = select_values(scheme, VALUE_ON, Some(3), None);
        assert_eq!(first, (3, VALUE_ON));
        let off = select_values(scheme, VALUE_OFF, Some(3), None);
        assert_eq!(off, (VALUE_OFF, VALUE_OFF));
        let restored = select_values(scheme, VALUE_ON, Some(0), None);
        assert_eq!(restored.0, 3);
        assert_eq!(restored.1, VALUE_ON);
    }

    #[test]
    fn memory_is_bounded() {
        let _guard = TEST_LOCK.lock().unwrap();
        if let Ok(mut memory) = memory().lock() {
            memory.values.clear();
            memory.order.clear();
        }
        for index in 0..200u32 {
            let scheme = GUID::from_u128(index as u128 + 1);
            let _ = select_values(scheme, VALUE_ON, Some(4), Some(4));
        }
        let memory = memory().lock().unwrap();
        assert!(memory.values.len() <= MAX_MEMORY);
        assert_eq!(memory.values.len(), memory.order.len());
    }
}
