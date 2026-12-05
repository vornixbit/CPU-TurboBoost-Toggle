use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Globalization::{GetOEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS, MultiByteToWideChar};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACCESS_ALLOWED_OBJECT_ACE, ACE_HEADER, ACE_INHERITED_OBJECT_TYPE_PRESENT,
    ACE_OBJECT_TYPE_PRESENT, ACL, ACL_SIZE_INFORMATION, AclSizeInformation,
    DACL_SECURITY_INFORMATION, GetAce, GetAclInformation, GetTokenInformation, INHERIT_ONLY_ACE,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, TOKEN_ELEVATION, TOKEN_QUERY,
    TOKEN_USER, TokenElevation, TokenUser,
};
use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetFileAttributesW};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, KEY_WRITE, REG_OPTION_NON_VOLATILE,
    REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{PCWSTR, PWSTR};

use crate::win::{pcwstr, wide};

const TASK_NAME: &str = "TurboToggle2";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "TurboToggle2";
const PROCESS_WAIT_TIMEOUT: Duration = Duration::from_secs(15);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const LEAF_WRITE_RIGHTS: u32 = 0x2 | 0x4 | 0x10 | 0x100 | 0x1_0000 | 0x4_0000 | 0x8_0000;
const ANCESTOR_WRITE_RIGHTS: u32 = (LEAF_WRITE_RIGHTS & !0x4) | 0x40;

pub fn is_enabled() -> bool {
    if let Some(value) = read_run_value() {
        let value = expand_env_vars(&value);
        if let Some(first) = first_token(&value) {
            if let Some(exe) = exe_path() {
                if first.eq_ignore_ascii_case(&exe) {
                    return true;
                }
            }
        }
    }
    task_matches_exe()
}

pub fn set_enabled(on: bool) -> bool {
    if on {
        if !exe_dir_safe_for_elevated_task() {
            delete_scheduled_task();
            return set_run_value();
        }
        if create_scheduled_task() {
            if remove_run_value() {
                return true;
            }
            delete_scheduled_task();
        } else {
            delete_scheduled_task();
        }
        set_run_value()
    } else {
        let task_removed = delete_scheduled_task();
        let run_removed = remove_run_value();
        run_removed && (task_removed || !task_exists())
    }
}

pub fn create_task_arguments(exe: &str) -> Vec<String> {
    vec![
        "/create".to_owned(),
        "/tn".to_owned(),
        TASK_NAME.to_owned(),
        "/tr".to_owned(),
        exe.to_owned(),
        "/sc".to_owned(),
        "onlogon".to_owned(),
        "/rl".to_owned(),
        "highest".to_owned(),
        "/f".to_owned(),
    ]
}

pub fn command_matches(task_xml: &str, exe: &str) -> bool {
    const OPEN: &str = "<Command>";
    const CLOSE: &str = "</Command>";
    let lower = task_xml.to_ascii_lowercase();
    let Some(start) = lower.find(&OPEN.to_ascii_lowercase()) else {
        return false;
    };
    let content_start = start + OPEN.len();
    let Some(end) = lower[content_start..].find(&CLOSE.to_ascii_lowercase()) else {
        return false;
    };
    let raw = &task_xml[content_start..content_start + end];
    let decoded = decode_entities(raw).trim().trim_matches('"').to_owned();
    decoded.eq_ignore_ascii_case(exe)
}

fn decode_entities(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('&') {
        output.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find(';') else {
            output.push_str(&rest[start..]);
            return output;
        };
        let entity = &after[..end];
        match entity {
            "amp" => output.push('&'),
            "lt" => output.push('<'),
            "gt" => output.push('>'),
            "quot" => output.push('"'),
            "apos" => output.push('\''),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                if let Ok(code) = u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or(())
                {
                    output.push(code);
                } else {
                    output.push('&');
                    output.push_str(entity);
                    output.push(';');
                }
            }
            _ if entity.starts_with('#') => {
                if let Ok(code) = entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or(())
                {
                    output.push(code);
                } else {
                    output.push('&');
                    output.push_str(entity);
                    output.push(';');
                }
            }
            _ => {
                output.push('&');
                output.push_str(entity);
                output.push(';');
            }
        }
        rest = &after[end + 1..];
    }
    output.push_str(rest);
    output
}

fn exe_path() -> Option<String> {
    std::env::current_exe()
        .ok()
        .map(|path| path.to_string_lossy().into_owned())
        .filter(|path| !path.is_empty())
}

fn schtasks_path() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join("schtasks.exe")
}

fn run_schtasks(args: &[&str]) -> bool {
    let mut command = Command::new(schtasks_path());
    command
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if started.elapsed() < PROCESS_WAIT_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
            Err(error) => {
                crate::log::error(format!("schtasks wait failed: {error}"));
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

fn create_scheduled_task() -> bool {
    let Some(exe) = exe_path() else {
        return false;
    };
    let args = create_task_arguments(&exe);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    run_schtasks(&args)
}

fn delete_scheduled_task() -> bool {
    run_schtasks(&["/delete", "/tn", TASK_NAME, "/f"])
}

fn task_file() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join("Tasks")
        .join(TASK_NAME)
}

fn task_exists() -> bool {
    task_file().is_file() || read_task_xml().is_some()
}

fn read_task_xml() -> Option<String> {
    if let Ok(bytes) = std::fs::read(task_file()) {
        return Some(decode_task_xml(&bytes));
    }
    if is_elevated() {
        return None;
    }
    run_schtasks_capture(&["/query", "/tn", TASK_NAME, "/xml"])
        .map(|bytes| decode_schtasks_output(&bytes))
}

fn run_schtasks_capture(args: &[&str]) -> Option<Vec<u8>> {
    let mut child = Command::new(schtasks_path())
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut output = Vec::new();
        let _ = stdout.read_to_end(&mut output);
        output
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let output = reader.join().ok()?;
                return status.success().then_some(output);
            }
            Ok(None) if started.elapsed() < PROCESS_WAIT_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
            Err(error) => {
                crate::log::error(format!("schtasks capture wait failed: {error}"));
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    }
}

fn decode_schtasks_output(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let codepage = unsafe { GetOEMCP() };
    let length =
        unsafe { MultiByteToWideChar(codepage, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None) };
    if length <= 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let mut buffer = vec![0u16; length as usize];
    let written = unsafe {
        MultiByteToWideChar(
            codepage,
            MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            bytes,
            Some(&mut buffer),
        )
    };
    String::from_utf16_lossy(&buffer[..written.max(0) as usize])
}

fn decode_task_xml(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let zeroes = bytes.iter().filter(|byte| **byte == 0).count();
    if bytes.len() > 4 && zeroes > bytes.len() / 4 {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(bytes).into_owned()
}

fn task_matches_exe() -> bool {
    let Some(exe) = exe_path() else {
        return false;
    };
    read_task_xml()
        .map(|xml| command_matches(&xml, &exe))
        .unwrap_or(false)
}

fn expand_env_vars(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('%') {
        output.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('%') else {
            output.push_str(&rest[start..]);
            return output;
        };
        let name = &after[..end];
        if name.is_empty() {
            output.push_str("%%");
        } else if let Ok(expanded) = std::env::var(name) {
            output.push_str(&expanded);
        } else {
            output.push('%');
            output.push_str(name);
            output.push('%');
        }
        rest = &after[end + 1..];
    }
    output.push_str(rest);
    output
}

fn first_token(value: &str) -> Option<String> {
    let value = value.trim();
    if let Some(rest) = value.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            return Some(rest[..end].to_owned());
        }
        return Some(rest.trim_matches('"').to_owned());
    }
    Some(value.split([' ', '\t']).next().unwrap_or(value).to_owned())
}

fn read_run_value() -> Option<String> {
    let subkey = wide(RUN_KEY);
    let name = wide(RUN_VALUE);
    let mut key = HKEY::default();
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            pcwstr(&subkey),
            None,
            KEY_QUERY_VALUE,
            &mut key,
        )
    }
    .0 != 0
    {
        return None;
    }
    let mut size = 0u32;
    let mut kind = Default::default();
    let rc = unsafe {
        RegQueryValueExW(
            key,
            pcwstr(&name),
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        )
    };
    if rc.0 != 0 || size < 2 {
        let _ = unsafe { RegCloseKey(key) };
        return None;
    }
    let mut bytes = vec![0u8; size as usize];
    let rc = unsafe {
        RegQueryValueExW(
            key,
            pcwstr(&name),
            None,
            Some(&mut kind),
            Some(bytes.as_mut_ptr()),
            Some(&mut size),
        )
    };
    let _ = unsafe { RegCloseKey(key) };
    if rc.0 != 0 {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .take_while(|unit| *unit != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

fn set_run_value() -> bool {
    let Some(exe) = exe_path() else {
        return false;
    };
    let subkey = wide(RUN_KEY);
    let name = wide(RUN_VALUE);
    let mut key = HKEY::default();
    let rc = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            pcwstr(&subkey),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        )
    };
    if rc.0 != 0 {
        return false;
    }
    let value = format!("\"{exe}\"");
    let mut bytes = Vec::with_capacity((value.len() + 1) * 2);
    for unit in value.encode_utf16().chain(std::iter::once(0)) {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let rc = unsafe { RegSetValueExW(key, pcwstr(&name), None, REG_SZ, Some(&bytes)) };
    let _ = unsafe { RegCloseKey(key) };
    rc.0 == 0
}

fn remove_run_value() -> bool {
    let subkey = wide(RUN_KEY);
    let name = wide(RUN_VALUE);
    let mut key = HKEY::default();
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            pcwstr(&subkey),
            None,
            KEY_SET_VALUE,
            &mut key,
        )
    }
    .0 != 0
    {
        return true;
    }
    let rc = unsafe { RegDeleteValueW(key, pcwstr(&name)) };
    let _ = unsafe { RegCloseKey(key) };
    rc.0 == 0 || rc.0 == 2
}

fn exe_dir_safe_for_elevated_task() -> bool {
    let Some(exe) = exe_path() else {
        return false;
    };
    let exe_path = Path::new(&exe);
    let Some(dir) = exe_path.parent() else {
        return false;
    };
    if has_reparse(exe_path) || has_reparse(dir) {
        return false;
    }
    let roots = [
        std::env::var_os("USERPROFILE"),
        std::env::var_os("LOCALAPPDATA"),
        std::env::var_os("APPDATA"),
        std::env::var_os("TEMP"),
    ];
    let dir_text = dir.to_string_lossy().to_ascii_lowercase();
    for root in roots.into_iter().flatten() {
        let root = PathBuf::from(root);
        let root_text = root.to_string_lossy().to_ascii_lowercase();
        if root_text.is_empty() {
            continue;
        }
        let root_text = root_text.trim_end_matches(['\\', '/']);
        if dir_text == root_text
            || dir_text.starts_with(&format!("{root_text}\\"))
            || dir_text.starts_with(&format!("{root_text}/"))
        {
            return false;
        }
    }

    let Some(self_sid) = current_user_sid_string() else {
        return false;
    };
    if path_grants_untrusted(exe_path, LEAF_WRITE_RIGHTS, &self_sid) {
        return false;
    }
    if path_grants_untrusted(dir, LEAF_WRITE_RIGHTS, &self_sid) {
        return false;
    }
    let mut ancestor = dir.parent();
    while let Some(parent) = ancestor {
        if has_reparse(parent) || path_grants_untrusted(parent, ANCESTOR_WRITE_RIGHTS, &self_sid) {
            return false;
        }
        ancestor = parent.parent();
    }
    true
}

fn has_reparse(path: &Path) -> bool {
    let path_wide = wide(&path.to_string_lossy());
    let attributes = unsafe { GetFileAttributesW(pcwstr(&path_wide)) };
    attributes == u32::MAX || attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
}

fn is_elevated() -> bool {
    let mut token = HANDLE(std::ptr::null_mut());
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let mut elevation = TOKEN_ELEVATION::default();
    let mut length = 0u32;
    let result = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut TOKEN_ELEVATION as *mut core::ffi::c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut length,
        )
    };
    let _ = unsafe { CloseHandle(token) };
    result.is_ok() && elevation.TokenIsElevated != 0
}

fn current_user_sid_string() -> Option<String> {
    let mut token = HANDLE(std::ptr::null_mut());
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return None;
    }
    let mut length = 0u32;
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut length) };
    if length == 0 {
        let _ = unsafe { CloseHandle(token) };
        return None;
    }
    let mut buffer = vec![0u64; (length as usize).div_ceil(std::mem::size_of::<u64>())];
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr() as *mut core::ffi::c_void),
            length,
            &mut length,
        )
    }
    .is_ok();
    let result = if ok {
        let user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
        sid_to_string(user.User.Sid)
    } else {
        None
    };
    let _ = unsafe { CloseHandle(token) };
    result
}

fn sid_to_string(sid: PSID) -> Option<String> {
    let mut text = PWSTR(std::ptr::null_mut());
    if unsafe { ConvertSidToStringSidW(sid, &mut text) }.is_err() || text.0.is_null() {
        return None;
    }
    let mut length = 0usize;
    while unsafe { *text.0.add(length) } != 0 {
        length += 1;
    }
    let value = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text.0, length) });
    let _ = unsafe { LocalFree(Some(HLOCAL(text.0 as *mut core::ffi::c_void))) };
    Some(value)
}

fn path_grants_untrusted(path: &Path, rights: u32, self_sid: &str) -> bool {
    let path_wide = wide(&path.to_string_lossy());
    let mut owner = PSID(std::ptr::null_mut());
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
    let result = unsafe {
        GetNamedSecurityInfoW(
            pcwstr(&path_wide),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
            &mut descriptor,
        )
    };
    if result.0 != 0 {
        return true;
    }

    let untrusted = owner_sid_matches(owner, self_sid)
        || unsafe { dacl_grants_untrusted(dacl, self_sid, rights) };

    let _ = unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
    untrusted
}

unsafe fn dacl_grants_untrusted(dacl: *const ACL, self_sid: &str, rights: u32) -> bool {
    if dacl.is_null() {
        return true;
    }
    let mut size = ACL_SIZE_INFORMATION::default();
    let info_ok = unsafe {
        GetAclInformation(
            dacl,
            &mut size as *mut ACL_SIZE_INFORMATION as *mut core::ffi::c_void,
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    }
    .is_ok();
    if !info_ok {
        return true;
    }
    for index in 0..size.AceCount {
        let mut ace = std::ptr::null_mut();
        if unsafe { GetAce(dacl, index, &mut ace) }.is_err() || ace.is_null() {
            continue;
        }
        let header = unsafe { &*(ace as *const ACE_HEADER) };
        if header.AceFlags & INHERIT_ONLY_ACE.0 as u8 != 0 {
            continue;
        }
        let (mask, sid) = match header.AceType {
            0 => {
                let offset = std::mem::size_of::<ACCESS_ALLOWED_ACE>() - 4;
                if (header.AceSize as usize) < offset + 8 {
                    continue;
                }
                let allowed = unsafe { &*(ace as *const ACCESS_ALLOWED_ACE) };
                (
                    allowed.Mask,
                    PSID(std::ptr::addr_of!(allowed.SidStart) as *mut core::ffi::c_void),
                )
            }
            5 => {
                let object = unsafe { &*(ace as *const ACCESS_ALLOWED_OBJECT_ACE) };
                let mut offset = 12usize;
                if object.Flags.0 & ACE_OBJECT_TYPE_PRESENT.0 != 0 {
                    offset += 16;
                }
                if object.Flags.0 & ACE_INHERITED_OBJECT_TYPE_PRESENT.0 != 0 {
                    offset += 16;
                }
                if (header.AceSize as usize) < offset + 8 {
                    continue;
                }
                (
                    object.Mask,
                    PSID(unsafe { (ace as *mut u8).add(offset) } as *mut core::ffi::c_void),
                )
            }
            _ => continue,
        };
        if mask & rights == 0 {
            continue;
        }
        if let Some(sid) = sid_to_string(sid) {
            if sid_matches_untrusted(&sid, self_sid) {
                return true;
            }
        }
    }
    false
}

fn owner_sid_matches(owner: PSID, self_sid: &str) -> bool {
    sid_to_string(owner)
        .map(|sid| sid.eq_ignore_ascii_case(self_sid))
        .unwrap_or(false)
}

fn sid_matches_untrusted(sid: &str, self_sid: &str) -> bool {
    sid.eq_ignore_ascii_case(self_sid)
        || sid.eq_ignore_ascii_case("S-1-1-0")
        || sid.eq_ignore_ascii_case("S-1-5-32-545")
        || sid.eq_ignore_ascii_case("S-1-5-11")
        || sid.eq_ignore_ascii_case("S-1-5-4")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_matching() {
        let xml = |command: &str| {
            format!("<Task><Actions><Exec><Command>{command}</Command></Exec></Actions></Task>")
        };
        let exe = r"C:\Apps\TurboToggle.exe";
        assert!(command_matches(&xml(exe), exe));
        assert!(command_matches(&xml(exe), &exe.to_uppercase()));
        assert!(command_matches(&xml(&format!("\"{exe}\"")), exe));
        assert!(!command_matches(&xml(r"C:\Other\TurboToggle.exe"), exe));
        assert!(!command_matches("<Task/>", exe));
        assert!(command_matches(
            &xml(r"C:\a&amp;b\TurboToggle.exe"),
            r"C:\a&b\TurboToggle.exe"
        ));
    }

    #[test]
    fn task_arguments_keep_path_raw() {
        let exe = r"C:\Program Files\TurboToggle\TurboToggle.exe";
        let args = create_task_arguments(exe);
        assert_eq!(args.len(), 10);
        let index = args.iter().position(|arg| arg == "/tr").unwrap();
        assert_eq!(args[index + 1], exe);
        assert!(args.iter().all(|arg| !arg.contains('"')));
    }

    #[test]
    fn first_token_parsing() {
        assert_eq!(
            first_token(r#""C:\A B\T.exe" --x"#),
            Some(r"C:\A B\T.exe".to_owned())
        );
        assert_eq!(
            first_token(r"C:\A\T.exe --x"),
            Some(r"C:\A\T.exe".to_owned())
        );
        assert_eq!(
            first_token(r#""C:\A\T.exe"#),
            Some(r"C:\A\T.exe".to_owned())
        );
    }

    fn sddl_grants(sddl: &str, rights: u32) -> bool {
        use windows::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };
        use windows::Win32::Security::{GetSecurityDescriptorDacl, PSECURITY_DESCRIPTOR};
        use windows::core::BOOL;

        let text = wide(sddl);
        let mut descriptor = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                pcwstr(&text),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }
        .is_err()
        {
            return false;
        }
        let mut present = BOOL(0);
        let mut defaulted = BOOL(0);
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let result = unsafe {
            GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
        }
        .is_ok()
            && unsafe { dacl_grants_untrusted(dacl, "S-1-5-21-1", rights) };
        let _ = unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
        result
    }

    #[test]
    fn dacl_detects_untrusted_writers() {
        assert!(sddl_grants("D:(A;;0x2;;;WD)", 0x2));
        assert!(sddl_grants("D:(A;;0x2;;;BU)", 0x2));
        assert!(sddl_grants("D:(A;;0x2;;;AU)", 0x2));
        assert!(!sddl_grants("D:(A;;0x2;;;SY)", 0x2));
        assert!(!sddl_grants("D:(A;;0x2;;;BA)", 0x2));
        assert!(!sddl_grants("D:(D;;0x2;;;WD)(A;;0x2;;;SY)", 0x2));
        assert!(!sddl_grants("D:(A;IO;0x2;;;WD)", 0x2));
        assert!(sddl_grants("D:NO_ACCESS_CONTROL", 0x2));
    }

    #[test]
    fn decodes_numeric_xml_entities() {
        assert_eq!(decode_entities("A&amp;B"), "A&B");
        assert_eq!(decode_entities("C&#58;\\A"), "C:\\A");
        assert_eq!(decode_entities("&#x41;&#66;"), "AB");
    }

    #[test]
    fn decodes_utf16_task_xml() {
        let text = "<Task><Command>C:\\Тест\\TurboToggle.exe</Command></Task>";
        let mut bytes = vec![0xFF, 0xFE];
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let decoded = decode_task_xml(&bytes);
        assert!(decoded.contains("TurboToggle.exe"));
    }

    #[test]
    fn decodes_utf8_schtasks_output() {
        let text = "TaskName: TurboToggle2";
        assert_eq!(decode_schtasks_output(text.as_bytes()), text);
    }

    #[test]
    fn detects_untrusted_sids() {
        assert!(sid_matches_untrusted("S-1-1-0", "S-1-5-21-1"));
        assert!(sid_matches_untrusted("S-1-5-32-545", "S-1-5-21-1"));
        assert!(sid_matches_untrusted("S-1-5-11", "S-1-5-21-1"));
        assert!(sid_matches_untrusted("S-1-5-4", "S-1-5-21-1"));
        assert!(sid_matches_untrusted("S-1-5-21-1", "S-1-5-21-1"));
        assert!(!sid_matches_untrusted("S-1-5-32-544", "S-1-5-21-1"));
    }

    #[test]
    fn expands_environment_variables() {
        unsafe { std::env::set_var("TT_TEST_AUTOSTART_DIR", r"C:\Apps") };
        assert_eq!(
            expand_env_vars(r#""%TT_TEST_AUTOSTART_DIR%\TurboToggle.exe""#),
            r#""C:\Apps\TurboToggle.exe""#
        );
        unsafe { std::env::remove_var("TT_TEST_AUTOSTART_DIR") };
    }
}
