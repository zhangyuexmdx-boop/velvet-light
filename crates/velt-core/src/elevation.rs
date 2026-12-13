//! Current-process elevation check.

use std::os::windows::io::AsRawHandle;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Security::{TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::GetCurrentProcess;

use crate::process::{open_process_token, query_token_buffer};

pub fn is_elevated() -> bool {
    // SAFETY: the current-process pseudo-handle is always valid.
    let Ok(token) = open_process_token(unsafe { GetCurrentProcess() }, TOKEN_QUERY) else {
        return false;
    };
    let Ok(data) = query_token_buffer(HANDLE(token.as_raw_handle()), TokenElevation) else {
        return false;
    };
    if std::mem::size_of_val(data.as_slice()) < size_of::<TOKEN_ELEVATION>() {
        return false;
    }
    // SAFETY: query_token_buffer returned an aligned buffer at least TOKEN_ELEVATION in size.
    let elevation = unsafe { &*data.as_ptr().cast::<TOKEN_ELEVATION>() };
    elevation.TokenIsElevated != 0
}
