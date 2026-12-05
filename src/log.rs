use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use windows::Win32::Storage::FileSystem::FILE_SHARE_READ;
use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::safe_file;

const MAX_LOG_BYTES: u64 = 256 * 1024;
const THROTTLE_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);
const MAX_THROTTLE_KEYS: usize = 64;

struct State {
    dir: PathBuf,
    path: PathBuf,
    file: Option<File>,
    bytes: u64,
    throttle: Throttle,
    closed: bool,
}

#[derive(Default)]
struct Throttle {
    entries: HashMap<String, ThrottleEntry>,
}

struct ThrottleEntry {
    window_start: Instant,
    last_seen: Instant,
    suppressed: u32,
}

enum ThrottleAction {
    Suppress,
    Allow { summaries: Vec<String> },
}

impl Throttle {
    fn check(&mut self, key: &str, now: Instant) -> ThrottleAction {
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_seen = now;
            if now.saturating_duration_since(entry.window_start) < THROTTLE_WINDOW {
                entry.suppressed = entry.suppressed.saturating_add(1);
                return ThrottleAction::Suppress;
            }
            let summaries = summary_for(key, entry).into_iter().collect();
            entry.window_start = now;
            entry.suppressed = 0;
            return ThrottleAction::Allow { summaries };
        }

        let summaries = self.prune(now);
        self.entries.insert(
            key.to_owned(),
            ThrottleEntry {
                window_start: now,
                last_seen: now,
                suppressed: 0,
            },
        );
        ThrottleAction::Allow { summaries }
    }

    fn prune(&mut self, now: Instant) -> Vec<String> {
        let mut summaries = Vec::new();
        let expired: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, entry)| {
                now.saturating_duration_since(entry.window_start) >= THROTTLE_WINDOW
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in expired {
            if let Some(entry) = self.entries.remove(&key) {
                if let Some(summary) = summary_for(&key, &entry) {
                    summaries.push(summary);
                }
            }
        }

        while self.entries.len() >= MAX_THROTTLE_KEYS {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_seen)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            if let Some(entry) = self.entries.remove(&oldest) {
                if let Some(summary) = summary_for(&oldest, &entry) {
                    summaries.push(summary);
                }
            }
        }
        summaries
    }

    fn summaries(&self) -> Vec<String> {
        self.entries
            .iter()
            .filter_map(|(key, entry)| summary_for(key, entry))
            .collect()
    }
}

fn normalize_key(message: &str) -> &str {
    let line = message.lines().next().unwrap_or(message);
    line.split(": ").next().unwrap_or(line).trim()
}

fn summary_for(key: &str, entry: &ThrottleEntry) -> Option<String> {
    (entry.suppressed > 0).then(|| {
        format!(
            "[throttled] {} more of \"{}\" within {}s",
            entry.suppressed,
            key,
            THROTTLE_WINDOW.as_secs()
        )
    })
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

pub fn init() {
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("TurboToggle");
    let path = dir.join("error.log");
    let _ = std::fs::create_dir_all(&dir);
    let file = safe_file::open_verified(&path, false, FILE_SHARE_READ);
    let bytes = file
        .as_ref()
        .and_then(|file| file.metadata().ok())
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    let state = State {
        dir,
        path,
        file,
        bytes,
        throttle: Throttle::default(),
        closed: false,
    };
    let _ = STATE.set(Mutex::new(state));
}

pub fn error(message: impl AsRef<str>) {
    let message = message.as_ref();
    if message.is_empty() {
        return;
    }
    let Some(lock) = STATE.get() else {
        return;
    };
    let Ok(mut state) = lock.lock() else {
        return;
    };
    if state.closed {
        return;
    }

    let key = normalize_key(message);
    match state.throttle.check(key, Instant::now()) {
        ThrottleAction::Suppress => return,
        ThrottleAction::Allow { summaries } => {
            for summary in summaries {
                write_record(&mut state, &summary);
            }
        }
    }
    write_record(&mut state, message);
}

pub fn shutdown() {
    let Some(lock) = STATE.get() else {
        return;
    };
    let Ok(mut state) = lock.lock() else {
        return;
    };
    if state.closed {
        return;
    }
    for summary in state.throttle.summaries() {
        write_record(&mut state, &summary);
    }
    state.throttle.entries.clear();
    state.file = None;
    state.closed = true;
}

fn timestamp() -> String {
    let st = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

fn write_record(state: &mut State, message: &str) {
    if state.file.is_none() {
        state.file = safe_file::open_verified(&state.path, false, FILE_SHARE_READ);
        state.bytes = state
            .file
            .as_ref()
            .and_then(|file| file.metadata().ok())
            .map(|metadata| metadata.len())
            .unwrap_or(0);
    }
    let line = format!("{}  {}\r\n\r\n", timestamp(), message);
    if state.bytes + line.len() as u64 > MAX_LOG_BYTES {
        rotate(state);
    }
    let Some(file) = state.file.as_mut() else {
        return;
    };
    if file.write_all(line.as_bytes()).is_err() {
        state.file = None;
        state.bytes = 0;
        return;
    }
    state.bytes += line.len() as u64;
}

fn rotate(state: &mut State) {
    state.file = None;
    let _ = std::fs::create_dir_all(&state.dir);
    let backup1 = state.path.with_extension("log.1");
    let backup2 = state.path.with_extension("log.2");
    let _ = std::fs::rename(&backup1, &backup2);
    let _ = std::fs::rename(&state.path, &backup1);
    state.file = safe_file::open_verified(&state.path, false, FILE_SHARE_READ);
    state.bytes = 0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn log_keys_ignore_dynamic_suffixes() {
        assert_eq!(
            normalize_key("WMI query failed: 0x80041003"),
            "WMI query failed"
        );
        assert_eq!(normalize_key("  spaced\nsecond line"), "spaced");
        assert_eq!(normalize_key(""), "");
    }

    #[test]
    fn throttle_tracks_each_key_independently() {
        let mut throttle = Throttle::default();
        let now = Instant::now();
        assert!(matches!(
            throttle.check("a", now),
            ThrottleAction::Allow { summaries } if summaries.is_empty()
        ));
        assert!(matches!(
            throttle.check("b", now),
            ThrottleAction::Allow { summaries } if summaries.is_empty()
        ));
        assert!(matches!(
            throttle.check("a", now + Duration::from_secs(1)),
            ThrottleAction::Suppress
        ));
        assert!(matches!(
            throttle.check("b", now + Duration::from_secs(1)),
            ThrottleAction::Suppress
        ));
        assert!(matches!(
            throttle.check("a", now + THROTTLE_WINDOW + Duration::from_secs(1)),
            ThrottleAction::Allow { summaries } if summaries.len() == 1
        ));
    }

    #[test]
    fn throttle_does_not_grow_without_bound() {
        let mut throttle = Throttle::default();
        let now = Instant::now();
        for index in 0..(MAX_THROTTLE_KEYS * 4) {
            let _ = throttle.check(&format!("key-{index}"), now);
        }
        assert!(throttle.entries.len() <= MAX_THROTTLE_KEYS);
    }

    #[test]
    fn throttle_evicts_one_key_instead_of_clearing_everything() {
        let mut throttle = Throttle::default();
        let now = Instant::now();
        for index in 0..MAX_THROTTLE_KEYS {
            let _ = throttle.check(&format!("key-{index}"), now);
        }
        let _ = throttle.check("new-key", now + Duration::from_secs(1));
        assert!(throttle.entries.len() <= MAX_THROTTLE_KEYS);
        let key = throttle
            .entries
            .keys()
            .find(|key| key.as_str() != "new-key")
            .expect("most throttled keys must survive one eviction")
            .clone();
        assert!(matches!(
            throttle.check(&key, now + Duration::from_secs(2)),
            ThrottleAction::Suppress
        ));
    }
}
