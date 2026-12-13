use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_GEN_FAILURE, ERROR_INVALID_DATA,
    ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, ERROR_PATH_NOT_FOUND, WIN32_ERROR,
};
use windows::Win32::System::Registry::{
    HKEY, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_VALUE_TYPE,
    RegCloseKey, RegCreateKeyExW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::PCWSTR;

use crate::{CoreError, decode_utf16_nul};

pub(super) struct RegistryKey(pub(super) HKEY);

impl RegistryKey {
    pub(super) fn open(
        root: HKEY,
        path: PCWSTR,
        access: REG_SAM_FLAGS,
    ) -> Result<Option<Self>, CoreError> {
        let mut key = HKEY::default();
        // SAFETY: path is NUL-terminated; key is writable handle storage.
        let status = unsafe { RegOpenKeyExW(root, path, None, access, &mut key) };
        if is_missing(status) {
            return Ok(None);
        }
        status.ok().map_err(|_| error(status))?;
        Ok(Some(Self(key)))
    }

    pub(super) fn create(root: HKEY, path: PCWSTR) -> Result<Self, CoreError> {
        let mut key = HKEY::default();
        // SAFETY: path is NUL-terminated; key is writable handle storage.
        let status = unsafe {
            RegCreateKeyExW(
                root,
                path,
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_QUERY_VALUE | KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
        };
        status.ok().map_err(|_| error(status))?;
        Ok(Self(key))
    }

    pub(super) fn value(&self, name: &str) -> Result<Option<(REG_VALUE_TYPE, Vec<u8>)>, CoreError> {
        let name = wide_name(name)?;
        let mut data = vec![0u8; 256];
        loop {
            let mut length = data.len() as u32;
            let mut kind = REG_VALUE_TYPE::default();
            // SAFETY: name is NUL-terminated; all output buffers match their supplied sizes.
            let status = unsafe {
                RegQueryValueExW(
                    self.0,
                    PCWSTR(name.as_ptr()),
                    None,
                    Some(&mut kind),
                    Some(data.as_mut_ptr()),
                    Some(&mut length),
                )
            };
            if is_missing(status) {
                return Ok(None);
            }
            if status == ERROR_MORE_DATA && length as usize > data.len() {
                data.resize(length as usize, 0);
                continue;
            }
            status.ok().map_err(|_| error(status))?;
            if length as usize > data.len() {
                return Err(CoreError::Win32(ERROR_INVALID_DATA.0));
            }
            data.truncate(length as usize);
            return Ok(Some((kind, data)));
        }
    }

    pub(super) fn set_value(
        &self,
        name: &str,
        kind: REG_VALUE_TYPE,
        data: &[u8],
    ) -> Result<(), CoreError> {
        let name = wide_name(name)?;
        u32::try_from(data.len()).map_err(|_| CoreError::Win32(ERROR_INVALID_DATA.0))?;
        // SAFETY: name is NUL-terminated; data fits the API's byte count.
        let status =
            unsafe { RegSetValueExW(self.0, PCWSTR(name.as_ptr()), None, kind, Some(data)) };
        status.ok().map_err(|_| error(status))
    }
}

impl Drop for RegistryKey {
    fn drop(&mut self) {
        // SAFETY: this wrapper owns the opened key and closes it once.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

pub(super) fn wide_name(name: &str) -> Result<Vec<u16>, CoreError> {
    if name.contains('\0') {
        return Err(CoreError::Win32(ERROR_INVALID_PARAMETER.0));
    }
    Ok(crate::to_wide_null(name))
}

pub(super) fn decode_string(data: &[u8]) -> String {
    let units: Vec<_> = data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    decode_utf16_nul(&units)
}

pub(super) fn is_missing(status: WIN32_ERROR) -> bool {
    status == ERROR_FILE_NOT_FOUND || status == ERROR_PATH_NOT_FOUND
}

pub(super) fn error(status: WIN32_ERROR) -> CoreError {
    if status == ERROR_ACCESS_DENIED {
        CoreError::AccessDenied
    } else {
        CoreError::Win32(status.0)
    }
}

pub(super) fn io_error(error: std::io::Error) -> CoreError {
    self::error(WIN32_ERROR(
        error.raw_os_error().unwrap_or(ERROR_GEN_FAILURE.0 as i32) as u32,
    ))
}
