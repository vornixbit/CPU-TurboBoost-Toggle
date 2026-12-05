use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, RPC_E_CHANGED_MODE, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
    CoSetProxyBlanket, CoUninitialize, EOAC_NONE, RPC_C_AUTHN_LEVEL_DEFAULT,
    RPC_C_IMP_LEVEL_IMPERSONATE,
};
use windows::Win32::System::Rpc::{RPC_C_AUTHN_WINNT, RPC_C_AUTHZ_NONE};
use windows::Win32::System::Variant::{
    VARIANT, VT_BOOL, VT_I4, VT_R4, VT_R8, VT_UI4, VariantClear, VariantInit,
};
use windows::Win32::System::Wmi::{
    IWbemClassObject, IWbemLocator, IWbemServices, WBEM_FLAG_FORWARD_ONLY,
    WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_S_TIMEDOUT,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;
use windows::core::{BSTR, GUID, PCWSTR};

use crate::config::TemperatureUnit;
use crate::log;
use crate::win;

const CLSID_WBEM_LOCATOR: GUID = GUID::from_u128(0x4590f811_1d3a_11d0_891f_00aa004b2e24);

const POLL_INTERVAL: Duration = Duration::from_secs(5);
const FALLBACK_POLL_INTERVAL: Duration = Duration::from_secs(10);
const RETRY_INTERVAL: Duration = Duration::from_secs(30);
const WMI_TIMEOUT_MS: i32 = 1_500;
const MIN_KELVIN_TENTHS: u32 = 2_000;
const MAX_KELVIN_TENTHS: u32 = 4_231;
const HYSTERESIS_TENTHS: i32 = 10;
const THRESHOLDS: [i32; 3] = [600, 800, 900];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Normal,
    Warm,
    Hot,
    Critical,
    Unavailable,
}

impl Severity {
    fn index(self) -> usize {
        match self {
            Self::Normal => 0,
            Self::Warm => 1,
            Self::Hot => 2,
            Self::Critical => 3,
            Self::Unavailable => 0,
        }
    }
}

pub struct TemperatureService {
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
    alive: Arc<AtomicBool>,
}

impl TemperatureService {
    pub fn start(hwnd: HWND, message: u32, generation: u64) -> Option<Self> {
        let (stop, receiver) = mpsc::channel();
        let alive = Arc::new(AtomicBool::new(true));
        let worker_alive = Arc::clone(&alive);
        let hwnd = hwnd.0 as isize;
        let thread = thread::Builder::new()
            .name("temperature".to_owned())
            .spawn(move || run(hwnd, message, generation, receiver, worker_alive))
            .ok()?;
        Some(Self {
            stop: Some(stop),
            thread: Some(thread),
            alive,
        })
    }

    pub fn stop_detached(&mut self) -> Option<JoinHandle<()>> {
        self.alive.store(false, Ordering::Release);
        drop(self.stop.take());
        self.thread.take()
    }
}

impl Drop for TemperatureService {
    fn drop(&mut self) {
        self.stop_detached();
    }
}

fn run(hwnd: isize, message: u32, generation: u64, receiver: Receiver<()>, alive: Arc<AtomicBool>) {
    let Some(_com) = ComGuard::new() else {
        return;
    };
    let mut client = WmiClient::default();
    let mut failures = 0u32;

    while alive.load(Ordering::Acquire) {
        let value = client.read();
        if !alive.load(Ordering::Acquire) {
            break;
        }
        match value {
            Some(kelvin_tenths) => {
                failures = 0;
                post(
                    hwnd,
                    message,
                    generation,
                    Some(kelvin_tenths_to_celsius_tenths(kelvin_tenths)),
                );
            }
            None => {
                failures = failures.saturating_add(1);
                if failures >= 2 {
                    post(hwnd, message, generation, None);
                }
            }
        }

        let wait = poll_interval(failures, client.using_fallback());
        match receiver.recv_timeout(wait) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn post(hwnd: isize, message: u32, generation: u64, value: Option<i32>) {
    let encoded = value
        .map(|tenths| tenths as isize)
        .unwrap_or(i32::MIN as isize);
    let hwnd = HWND(hwnd as *mut c_void);
    let _ = unsafe {
        PostMessageW(
            Some(hwnd),
            message,
            WPARAM(generation as usize),
            LPARAM(encoded),
        )
    };
}

struct ComGuard;

impl ComGuard {
    fn new() -> Option<Self> {
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if result == RPC_E_CHANGED_MODE {
            log::error("temperature worker cannot enter a multithreaded COM apartment");
            return None;
        }
        if result.is_err() {
            log::error(format!("CoInitializeEx failed: {result:?}"));
            return None;
        }
        Some(Self)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QueryStatus {
    Completed,
    Failed,
    TimedOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Acpi,
    Perf,
}

impl Source {
    fn namespace(self) -> &'static str {
        match self {
            Self::Acpi => "ROOT\\WMI",
            Self::Perf => "ROOT\\CIMV2",
        }
    }

    fn query(self) -> &'static str {
        match self {
            Self::Acpi => "SELECT CurrentTemperature, Active FROM MSAcpi_ThermalZoneTemperature",
            Self::Perf => {
                "SELECT Name, Temperature, HighPrecisionTemperature FROM Win32_PerfFormattedData_Counters_ThermalZoneInformation"
            }
        }
    }
}

#[derive(Default)]
struct WmiClient {
    services: Option<(Source, IWbemServices)>,
    last_source: Option<Source>,
    next_retry: Option<Instant>,
}

impl WmiClient {
    fn read(&mut self) -> Option<u32> {
        let now = Instant::now();
        if self.services.is_none() && self.next_retry.is_some_and(|retry| now < retry) {
            return None;
        }

        if let Some((source, services)) = self.services.take() {
            let (value, _status) = query_source(source, &services);
            if let Some(value) = value {
                self.services = Some((source, services));
                self.last_source = Some(source);
                return Some(value);
            }
        }

        let Some(locator) = create_locator() else {
            self.schedule_retry();
            return None;
        };

        for source in [Source::Acpi, Source::Perf] {
            let Some(services) = connect_source(&locator, source) else {
                continue;
            };
            let (value, _status) = query_source(source, &services);
            if let Some(value) = value {
                self.services = Some((source, services));
                self.last_source = Some(source);
                self.next_retry = None;
                return Some(value);
            }
        }

        self.schedule_retry();
        None
    }

    fn using_fallback(&self) -> bool {
        matches!(self.services, Some((Source::Perf, _)))
            || (self.services.is_none() && self.last_source == Some(Source::Perf))
    }

    fn schedule_retry(&mut self) {
        self.next_retry = Some(Instant::now() + RETRY_INTERVAL);
    }
}

fn poll_interval(failures: u32, fallback: bool) -> Duration {
    if failures >= 2 {
        RETRY_INTERVAL
    } else if fallback {
        FALLBACK_POLL_INTERVAL
    } else {
        POLL_INTERVAL
    }
}

fn create_locator() -> Option<IWbemLocator> {
    match unsafe { CoCreateInstance(&CLSID_WBEM_LOCATOR, None, CLSCTX_INPROC_SERVER) } {
        Ok(locator) => Some(locator),
        Err(error) => {
            log::error(format!("failed to create the WMI locator: {error}"));
            None
        }
    }
}

fn connect_source(locator: &IWbemLocator, source: Source) -> Option<IWbemServices> {
    let namespace = BSTR::from(source.namespace());
    let empty = BSTR::from("");
    let services =
        match unsafe { locator.ConnectServer(&namespace, &empty, &empty, &empty, 0, &empty, None) }
        {
            Ok(services) => services,
            Err(error) => {
                log::error(format!(
                    "failed to connect to WMI namespace {}: {error}",
                    source.namespace()
                ));
                return None;
            }
        };

    if let Err(error) = unsafe {
        CoSetProxyBlanket(
            &services,
            RPC_C_AUTHN_WINNT,
            RPC_C_AUTHZ_NONE,
            PCWSTR::null(),
            RPC_C_AUTHN_LEVEL_DEFAULT,
            RPC_C_IMP_LEVEL_IMPERSONATE,
            None,
            EOAC_NONE,
        )
    } {
        log::error(format!(
            "failed to set the WMI proxy blanket for {}: {error}",
            source.namespace()
        ));
        return None;
    }

    Some(services)
}

fn query_source(source: Source, services: &IWbemServices) -> (Option<u32>, QueryStatus) {
    match source {
        Source::Acpi => query_acpi(services),
        Source::Perf => query_perf(services),
    }
}

fn query_acpi(services: &IWbemServices) -> (Option<u32>, QueryStatus) {
    let mut active = None;
    let mut any = None;
    let status = for_each_object(services, Source::Acpi.query(), |object| {
        let Some(temperature) = read_u32(object, "CurrentTemperature") else {
            return;
        };
        if !plausible(temperature) {
            return;
        }
        any = Some(any.map_or(temperature, |value: u32| value.max(temperature)));
        if read_bool(object, "Active").unwrap_or(false) {
            active = Some(active.map_or(temperature, |value: u32| value.max(temperature)));
        }
    });
    if status == QueryStatus::Failed {
        (None, status)
    } else {
        (active.or(any), status)
    }
}

fn query_perf(services: &IWbemServices) -> (Option<u32>, QueryStatus) {
    let mut best = None;
    let status = for_each_object(services, Source::Perf.query(), |object| {
        let temperature = read_u32(object, "HighPrecisionTemperature")
            .filter(|value| plausible(*value))
            .or_else(|| read_u32(object, "Temperature").map(|value| value.saturating_mul(10)));
        let Some(temperature) = temperature else {
            return;
        };
        if !plausible(temperature) {
            return;
        }
        best = Some(best.map_or(temperature, |value: u32| value.max(temperature)));
    });
    if status == QueryStatus::Failed {
        (None, status)
    } else {
        (best, status)
    }
}

fn for_each_object(
    services: &IWbemServices,
    query: &str,
    mut callback: impl FnMut(&IWbemClassObject),
) -> QueryStatus {
    let language = BSTR::from("WQL");
    let query = BSTR::from(query);
    let enumerator = match unsafe {
        services.ExecQuery(
            &language,
            &query,
            WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
            None,
        )
    } {
        Ok(enumerator) => enumerator,
        Err(error) => {
            log::error(format!("WMI query failed: {error}"));
            return QueryStatus::Failed;
        }
    };

    loop {
        let mut objects: [Option<IWbemClassObject>; 4] = [None, None, None, None];
        let mut returned = 0u32;
        let result = unsafe { enumerator.Next(WMI_TIMEOUT_MS, &mut objects, &mut returned) };
        if result.is_err() {
            log::error(format!("WMI enumeration failed: {result:?}"));
            return QueryStatus::Failed;
        }
        if returned == 0 {
            return if result.0 == WBEM_S_TIMEDOUT.0 {
                QueryStatus::TimedOut
            } else {
                QueryStatus::Completed
            };
        }
        for object in objects.iter_mut().take(returned as usize) {
            if let Some(object) = object.take() {
                callback(&object);
            }
        }
        if result.0 == WBEM_S_TIMEDOUT.0 {
            return QueryStatus::TimedOut;
        }
    }
}

fn read_u32(object: &IWbemClassObject, name: &str) -> Option<u32> {
    with_variant(object, name, |variant| unsafe {
        match variant.Anonymous.Anonymous.vt {
            VT_UI4 => Some(variant.Anonymous.Anonymous.Anonymous.ulVal),
            VT_I4 => {
                let value = variant.Anonymous.Anonymous.Anonymous.lVal;
                (value >= 0).then_some(value as u32)
            }
            VT_R4 => {
                let value = variant.Anonymous.Anonymous.Anonymous.fltVal;
                (value >= 0.0).then_some(value.round() as u32)
            }
            VT_R8 => {
                let value = variant.Anonymous.Anonymous.Anonymous.dblVal;
                (value >= 0.0).then_some(value.round() as u32)
            }
            _ => None,
        }
    })
    .flatten()
}

fn read_bool(object: &IWbemClassObject, name: &str) -> Option<bool> {
    with_variant(object, name, |variant| unsafe {
        (variant.Anonymous.Anonymous.vt == VT_BOOL)
            .then_some(variant.Anonymous.Anonymous.Anonymous.boolVal.0 != 0)
    })
    .flatten()
}

fn with_variant<T>(
    object: &IWbemClassObject,
    name: &str,
    read: impl FnOnce(&VARIANT) -> T,
) -> Option<T> {
    let name = win::wide(name);
    let mut value = unsafe { VariantInit() };
    let result = unsafe { object.Get(win::pcwstr(&name), 0, &mut value, None, None) };
    let output = result.is_ok().then(|| read(&value));
    unsafe {
        let _ = VariantClear(&mut value);
    }
    output
}

pub fn plausible(kelvin_tenths: u32) -> bool {
    (MIN_KELVIN_TENTHS..=MAX_KELVIN_TENTHS).contains(&kelvin_tenths)
}

pub fn kelvin_tenths_to_celsius_tenths(kelvin_tenths: u32) -> i32 {
    (kelvin_tenths as f64 - 2731.5).round() as i32
}

pub fn celsius_tenths_to_fahrenheit_tenths(celsius_tenths: i32) -> i32 {
    (celsius_tenths as f64 * 9.0 / 5.0 + 320.0).round() as i32
}

pub fn display_value(celsius_tenths: i32, unit: TemperatureUnit) -> i32 {
    let tenths = match unit {
        TemperatureUnit::Celsius => celsius_tenths,
        TemperatureUnit::Fahrenheit => celsius_tenths_to_fahrenheit_tenths(celsius_tenths),
    };
    round_div10(tenths)
}

fn round_div10(value: i32) -> i32 {
    if value >= 0 {
        (value + 5) / 10
    } else {
        (value - 5) / 10
    }
}

pub fn severity(celsius_tenths: i32, previous: Option<Severity>) -> Severity {
    let raw = raw_severity(celsius_tenths);
    let Some(previous) = previous.filter(|value| *value != Severity::Unavailable) else {
        return raw;
    };

    let previous_index = previous.index() as isize;
    let raw_index = raw.index() as isize;
    match raw_index - previous_index {
        1 if celsius_tenths < THRESHOLDS[previous_index as usize] + HYSTERESIS_TENTHS => previous,
        -1 if celsius_tenths > THRESHOLDS[raw_index as usize] - HYSTERESIS_TENTHS => previous,
        _ => raw,
    }
}

fn raw_severity(celsius_tenths: i32) -> Severity {
    if celsius_tenths < THRESHOLDS[0] {
        Severity::Normal
    } else if celsius_tenths < THRESHOLDS[1] {
        Severity::Warm
    } else if celsius_tenths < THRESHOLDS[2] {
        Severity::Hot
    } else {
        Severity::Critical
    }
}

#[cfg(test)]
fn query_once() -> Option<i32> {
    let _com = ComGuard::new()?;
    let mut client = WmiClient::default();
    client.read().map(kelvin_tenths_to_celsius_tenths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temperature_conversion_rounds_to_tenths() {
        assert_eq!(kelvin_tenths_to_celsius_tenths(2731), -1);
        assert_eq!(kelvin_tenths_to_celsius_tenths(2732), 1);
        assert_eq!(kelvin_tenths_to_celsius_tenths(3322), 591);
        assert_eq!(celsius_tenths_to_fahrenheit_tenths(0), 320);
        assert_eq!(celsius_tenths_to_fahrenheit_tenths(1000), 2120);
    }

    #[test]
    fn display_value_rounds_to_nearest_degree() {
        assert_eq!(display_value(591, TemperatureUnit::Celsius), 59);
        assert_eq!(display_value(595, TemperatureUnit::Celsius), 60);
        assert_eq!(display_value(590, TemperatureUnit::Fahrenheit), 138);
    }

    #[test]
    fn fallback_source_polls_less_often() {
        assert_eq!(poll_interval(0, false), POLL_INTERVAL);
        assert_eq!(poll_interval(0, true), FALLBACK_POLL_INTERVAL);
        assert_eq!(poll_interval(2, false), RETRY_INTERVAL);
    }

    #[test]
    fn plausibility_filters_sensor_garbage() {
        assert!(!plausible(0));
        assert!(!plausible(1_999));
        assert!(plausible(3_322));
        assert!(plausible(4_231));
        assert!(!plausible(4_232));
    }

    #[test]
    fn severity_has_hysteresis_at_boundaries() {
        assert_eq!(severity(599, Some(Severity::Normal)), Severity::Normal);
        assert_eq!(severity(609, Some(Severity::Normal)), Severity::Normal);
        assert_eq!(severity(610, Some(Severity::Normal)), Severity::Warm);
        assert_eq!(severity(809, Some(Severity::Warm)), Severity::Warm);
        assert_eq!(severity(810, Some(Severity::Warm)), Severity::Hot);
        assert_eq!(severity(909, Some(Severity::Hot)), Severity::Hot);
        assert_eq!(severity(910, Some(Severity::Hot)), Severity::Critical);
        assert_eq!(severity(795, Some(Severity::Hot)), Severity::Hot);
        assert_eq!(severity(789, Some(Severity::Hot)), Severity::Warm);
        assert_eq!(severity(895, Some(Severity::Critical)), Severity::Critical);
        assert_eq!(severity(889, Some(Severity::Critical)), Severity::Hot);
        assert_eq!(severity(595, Some(Severity::Critical)), Severity::Normal);
        assert_eq!(severity(800, Some(Severity::Normal)), Severity::Hot);
    }

    #[test]
    fn unavailable_previous_state_does_not_block_a_new_severity() {
        assert_eq!(
            severity(900, Some(Severity::Unavailable)),
            Severity::Critical
        );
    }

    #[test]
    #[ignore = "requires a real WMI/ACPI thermal zone"]
    fn reads_real_wmi_temperature() {
        let value = query_once().expect("no WMI temperature source is available");
        assert!(
            value > -500 && value < 1_500,
            "unexpected temperature: {value}"
        );
    }
}
