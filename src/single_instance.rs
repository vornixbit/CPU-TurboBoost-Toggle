use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HLOCAL, LocalFree, WAIT_ABANDONED,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
use windows::core::BOOL;

use crate::win::{pcwstr, wide};

pub struct SingleInstance {
    handle: HANDLE,
}

impl SingleInstance {
    pub fn acquire() -> Option<Self> {
        let name = wide(r"Global\TurboToggle2Mutex");
        let sddl = wide("D:(A;;0x100001;;;AU)");
        let mut descriptor = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
        let mut attributes: Option<SECURITY_ATTRIBUTES> = None;
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                pcwstr(&sddl),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }
        .is_ok()
        {
            attributes = Some(SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: descriptor.0,
                bInheritHandle: BOOL(0),
            });
        } else {
            crate::log::error("failed to build the mutex security descriptor");
        }

        let handle_result = unsafe {
            CreateMutexW(
                attributes.as_ref().map(|value| value as *const _),
                false,
                pcwstr(&name),
            )
        };
        let last_error = unsafe { GetLastError() };
        let handle = match handle_result {
            Ok(handle) => handle,
            Err(error) => {
                if !descriptor.0.is_null() {
                    let _ = unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
                }
                crate::log::error(format!("CreateMutexW failed: {error}"));
                return None;
            }
        };
        if !descriptor.0.is_null() {
            let _ = unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
        }
        if last_error == ERROR_ALREADY_EXISTS {
            let _ = unsafe { CloseHandle(handle) };
            return None;
        }
        match unsafe { WaitForSingleObject(handle, 0) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Some(Self { handle }),
            WAIT_TIMEOUT => {
                let _ = unsafe { CloseHandle(handle) };
                None
            }
            _ => {
                let _ = unsafe { CloseHandle(handle) };
                None
            }
        }
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.handle) };
    }
}
