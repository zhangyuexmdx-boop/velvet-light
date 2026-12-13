//! Minimal synchronous HTTP client for loopback model servers.
//!
//! The updater has its own HTTPS path; this client is intentionally narrower:
//! plain HTTP to `127.0.0.1`/`localhost` only, a hard body cap, and short
//! timeouts so a hung daemon costs one probe round instead of the UI thread.

use std::ffi::c_void;

use windows::Win32::Foundation::GetLastError;
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::core::PCWSTR;

use crate::config::parse_loopback_port;

const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub status: u32,
    pub body: String,
}

impl HttpResponse {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

struct Handle(*mut c_void);

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the handle was returned by WinHTTP and is owned by this wrapper.
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn last_error() -> u32 {
    // SAFETY: GetLastError has no preconditions and reads thread-local state.
    unsafe { GetLastError() }.0
}

fn request(
    method: &str,
    base: &str,
    path: &str,
    body: Option<&str>,
    timeout_ms: u32,
) -> Result<HttpResponse, String> {
    let port = parse_loopback_port(base).ok_or_else(|| "仅允许本机回环地址".to_owned())?;
    if !path.starts_with('/') || path.contains(['\r', '\n']) {
        return Err("非法请求路径".to_owned());
    }
    let host = wide("127.0.0.1");
    let path = wide(path);
    let method = wide(method);
    let agent = wide(concat!("Velt/", env!("CARGO_PKG_VERSION")));
    // Strata content-negotiates: accepting text/plain yields Prometheus text
    // instead of its JSON statistics. Prometheus endpoints ignore this header.
    let headers: Vec<u16> = "Content-Type: application/json\r\nAccept: application/json\r\n"
        .encode_utf16()
        .collect();

    // SAFETY: All pointers below refer to live, NUL-terminated buffers or owned handles.
    unsafe {
        let session = Handle(WinHttpOpen(
            PCWSTR(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ));
        if session.0.is_null() {
            return Err(format!("WinHTTP 初始化失败 ({})", last_error()));
        }
        let timeout = timeout_ms.max(150).min(i32::MAX as u32) as i32;
        let _ = WinHttpSetTimeouts(session.0, timeout, timeout, timeout, timeout);

        let connect = Handle(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), port, 0));
        if connect.0.is_null() {
            return Err(format!("无法连接 127.0.0.1:{port}"));
        }

        let request = Handle(WinHttpOpenRequest(
            connect.0,
            PCWSTR(method.as_ptr()),
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            if base.starts_with("https://") {
                WINHTTP_FLAG_SECURE
            } else {
                Default::default()
            },
        ));
        if request.0.is_null() {
            return Err("无法创建 HTTP 请求".to_owned());
        }

        let (pointer, length) = body.map_or((None, 0), |text| {
            (Some(text.as_ptr().cast::<c_void>()), text.len() as u32)
        });
        if WinHttpSendRequest(
            request.0,
            Some(headers.as_slice()),
            pointer,
            length,
            length,
            0,
        )
        .is_err()
        {
            return Err(format!("请求发送失败 ({})", last_error()));
        }
        if WinHttpReceiveResponse(request.0, std::ptr::null_mut()).is_err() {
            return Err(format!("未收到响应 ({})", last_error()));
        }

        let mut status = 0u32;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        if WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status as *mut u32).cast::<c_void>()),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .is_err()
        {
            return Err("无法读取 HTTP 状态".to_owned());
        }

        let mut out: Vec<u8> = Vec::new();
        loop {
            let mut available = 0u32;
            if WinHttpQueryDataAvailable(request.0, &mut available).is_err() {
                return Err("读取响应失败".to_owned());
            }
            if available == 0 {
                break;
            }
            let remaining = MAX_BODY_BYTES.saturating_sub(out.len());
            if remaining == 0 {
                break;
            }
            let take = available.min(remaining as u32);
            let mut chunk = vec![0u8; take as usize];
            let mut read = 0u32;
            if WinHttpReadData(
                request.0,
                chunk.as_mut_ptr().cast::<c_void>(),
                take,
                &mut read,
            )
            .is_err()
            {
                return Err("读取响应失败".to_owned());
            }
            if read == 0 {
                break;
            }
            chunk.truncate(read as usize);
            out.extend_from_slice(&chunk);
        }
        Ok(HttpResponse {
            status,
            body: String::from_utf8_lossy(&out).into_owned(),
        })
    }
}

pub fn get(base: &str, path: &str, timeout_ms: u32) -> Result<HttpResponse, String> {
    request("GET", base, path, None, timeout_ms)
}

pub fn post(base: &str, path: &str, body: &str, timeout_ms: u32) -> Result<HttpResponse, String> {
    request("POST", base, path, Some(body), timeout_ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_guard_is_enforced_before_any_socket_call() {
        let error = get("http://192.168.1.10:8080", "/v1/models", 100).unwrap_err();
        assert!(error.contains("回环"));
        let error = get("http://127.0.0.1:1", "/v1/models", 100);
        // A closed loopback port is a normal probe failure, not a validation failure.
        assert!(error.is_err());
    }
}
