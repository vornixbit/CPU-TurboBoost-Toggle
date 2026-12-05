use std::time::{Duration, Instant};
use windows::Win32::Networking::WinHttp::{
    INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect,
    WinHttpOpen, WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption,
    WinHttpSetTimeouts,
};

use windows::core::PCWSTR;

use crate::win::{pcwstr, wide, wide_raw};

const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

struct Handle(*mut core::ffi::c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

pub fn get(host: &str, path: &str, user_agent: &str, accept: &str) -> Option<(u32, Vec<u8>)> {
    let agent = wide(user_agent);
    let session = unsafe {
        WinHttpOpen(
            pcwstr(&agent),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    let session = Handle(session);
    if session.0.is_null() {
        return None;
    }
    let _ = unsafe { WinHttpSetTimeouts(session.0, 5_000, 5_000, 5_000, 10_000) };

    let redirect = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP.to_le_bytes();
    let _ = unsafe {
        WinHttpSetOption(
            Some(session.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirect),
        )
    };

    let host_wide = wide(host);
    let connection = unsafe {
        WinHttpConnect(
            session.0,
            pcwstr(&host_wide),
            INTERNET_DEFAULT_HTTPS_PORT,
            0,
        )
    };
    let connection = Handle(connection);
    if connection.0.is_null() {
        return None;
    }

    let path_wide = wide(path);
    let request = unsafe {
        WinHttpOpenRequest(
            connection.0,
            pcwstr(&wide("GET")),
            pcwstr(&path_wide),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    let request = Handle(request);
    if request.0.is_null() {
        return None;
    }

    let headers = wide_raw(&format!("Accept: {accept}\r\nUser-Agent: {user_agent}\r\n"));
    if unsafe { WinHttpSendRequest(request.0, Some(&headers), None, 0, 0, 0) }.is_err() {
        return None;
    }
    if unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) }.is_err() {
        return None;
    }

    let mut status = 0u32;
    let mut length = std::mem::size_of::<u32>() as u32;
    if unsafe {
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut core::ffi::c_void),
            &mut length,
            std::ptr::null_mut(),
        )
    }
    .is_err()
    {
        return None;
    }

    let mut body = Vec::new();
    let started = Instant::now();
    loop {
        if started.elapsed() > Duration::from_secs(15) {
            return None;
        }
        let mut available = 0u32;
        if unsafe { WinHttpQueryDataAvailable(request.0, &mut available) }.is_err() {
            return None;
        }
        if available == 0 {
            break;
        }
        let to_read = (available as usize).min(MAX_RESPONSE_BYTES - body.len());
        let mut buffer = vec![0u8; to_read];
        let mut read = 0u32;
        if unsafe {
            WinHttpReadData(
                request.0,
                buffer.as_mut_ptr() as *mut core::ffi::c_void,
                to_read as u32,
                &mut read,
            )
        }
        .is_err()
        {
            return None;
        }
        if read == 0 {
            break;
        }
        body.extend_from_slice(&buffer[..read as usize]);
        if body.len() >= MAX_RESPONSE_BYTES {
            break;
        }
    }

    Some((status, body))
}
