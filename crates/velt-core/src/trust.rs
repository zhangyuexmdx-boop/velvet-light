use std::ffi::c_void;
use std::io::Read;

use windows::Win32::Foundation::{HWND, INVALID_HANDLE_VALUE, TRUST_E_NOSIGNATURE};
use windows::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALGORITHM, BCryptCloseAlgorithmProvider,
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
    BCryptOpenAlgorithmProvider, CERT_FIND_SUBJECT_CERT, CERT_INFO, CERT_NAME_SIMPLE_DISPLAY_TYPE,
    CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED, CERT_QUERY_FORMAT_FLAG_BINARY,
    CERT_QUERY_OBJECT_FILE, CMSG_SIGNER_INFO, CMSG_SIGNER_INFO_PARAM, CertCloseStore,
    CertFindCertificateInStore, CertFreeCertificateContext, CertGetNameStringW, CryptMsgClose,
    CryptMsgGetParam, CryptQueryObject, HCERTSTORE, PKCS_7_ASN_ENCODING, X509_ASN_ENCODING,
};
use windows::Win32::Security::WinTrust::{
    WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO,
    WTD_CHOICE_FILE, WTD_REVOKE_NONE, WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
    WinVerifyTrust,
};
use windows::core::PCWSTR;

use crate::CoreError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignatureStatus {
    Verified,
    Unsigned,
    Invalid(String),
    Unknown,
}

#[derive(Debug, Clone)]
pub struct TrustReport {
    pub status: SignatureStatus,
    pub signer: Option<String>,
    pub path_anomaly: Option<String>,
}

const CORE_SYSTEM_BINARIES: &[&str] = &[
    "svchost.exe",
    "lsass.exe",
    "csrss.exe",
    "smss.exe",
    "wininit.exe",
    "winlogon.exe",
    "services.exe",
    "dwm.exe",
];

pub(crate) fn check_system_path_anomaly(exe_path: &str, process_name: &str) -> Option<String> {
    if exe_path.is_empty() {
        return None;
    }
    let pname = process_name.to_ascii_lowercase();
    if !CORE_SYSTEM_BINARIES.contains(&pname.as_str()) {
        return None;
    }
    let lower = exe_path.to_ascii_lowercase();
    if lower.starts_with("c:\\windows\\system32\\") || lower.starts_with("c:\\windows\\syswow64\\")
    {
        None
    } else {
        Some("非常规目录运行的系统同名进程".to_owned())
    }
}

pub fn verify_process_trust(exe_path: &str, process_name: &str) -> TrustReport {
    let path_anomaly = check_system_path_anomaly(exe_path, process_name);
    if exe_path.is_empty() {
        return TrustReport {
            status: SignatureStatus::Unknown,
            signer: None,
            path_anomaly,
        };
    }

    let wide = crate::to_wide_null(exe_path);
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(wide.as_ptr()),
        ..Default::default()
    };

    let mut action_guid = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 {
            pFile: &mut file_info,
        },
        dwStateAction: WTD_STATEACTION_VERIFY,
        ..Default::default()
    };

    // SAFETY: WinVerifyTrust validates the file signature without UI; state is closed below.
    let result = unsafe {
        WinVerifyTrust(
            HWND(INVALID_HANDLE_VALUE.0),
            &mut action_guid,
            (&mut data as *mut WINTRUST_DATA).cast::<c_void>(),
        )
    };

    data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: closing the verification state opened above.
    let _ = unsafe {
        WinVerifyTrust(
            HWND(INVALID_HANDLE_VALUE.0),
            &mut action_guid,
            (&mut data as *mut WINTRUST_DATA).cast::<c_void>(),
        )
    };

    let status = if result == 0 {
        SignatureStatus::Verified
    } else if result == TRUST_E_NOSIGNATURE.0 {
        SignatureStatus::Unsigned
    } else {
        SignatureStatus::Invalid(format!("0x{:08X}", result as u32))
    };

    let signer = if matches!(
        status,
        SignatureStatus::Verified | SignatureStatus::Invalid(_)
    ) {
        extract_embedded_signer(&wide)
    } else {
        None
    };

    TrustReport {
        status,
        signer,
        path_anomaly,
    }
}

fn extract_embedded_signer(wide_path: &[u16]) -> Option<String> {
    struct QueryGuard {
        store: HCERTSTORE,
        msg: *mut c_void,
    }
    impl Drop for QueryGuard {
        fn drop(&mut self) {
            if !self.msg.is_null() {
                // SAFETY: msg was opened by CryptQueryObject and has not been closed yet.
                let _ = unsafe { CryptMsgClose(Some(self.msg)) };
            }
            if !self.store.0.is_null() {
                // SAFETY: store was opened by CryptQueryObject and has not been closed yet.
                let _ = unsafe { CertCloseStore(Some(self.store), 0) };
            }
        }
    }

    let mut store = HCERTSTORE::default();
    let mut msg: *mut c_void = std::ptr::null_mut();
    // SAFETY: wide_path is a NUL-terminated UTF-16 file path; store and msg receive handles
    // owned by QueryGuard for cleanup.
    let ok = unsafe {
        CryptQueryObject(
            CERT_QUERY_OBJECT_FILE,
            wide_path.as_ptr().cast::<c_void>(),
            CERT_QUERY_CONTENT_FLAG_PKCS7_SIGNED_EMBED,
            CERT_QUERY_FORMAT_FLAG_BINARY,
            0,
            None,
            None,
            None,
            Some(&mut store),
            Some(&mut msg),
            None,
        )
    };
    if ok.is_err() || msg.is_null() || store.0.is_null() {
        return None;
    }
    let _guard = QueryGuard { store, msg };

    let mut size = 0u32;
    // SAFETY: queries required byte size for CMSG_SIGNER_INFO_PARAM from valid msg handle.
    let size_ok = unsafe { CryptMsgGetParam(msg, CMSG_SIGNER_INFO_PARAM, 0, None, &mut size) };
    if size_ok.is_err() || size < size_of::<CMSG_SIGNER_INFO>() as u32 {
        return None;
    }

    let mut buf = vec![0u8; size as usize];
    // SAFETY: buf has at least `size` bytes allocated for CMSG_SIGNER_INFO_PARAM.
    let param_ok = unsafe {
        CryptMsgGetParam(
            msg,
            CMSG_SIGNER_INFO_PARAM,
            0,
            Some(buf.as_mut_ptr().cast::<c_void>()),
            &mut size,
        )
    };
    if param_ok.is_err() {
        return None;
    }

    // SAFETY: CryptMsgGetParam succeeded and wrote a CMSG_SIGNER_INFO struct at the start of buf.
    let signer_info = unsafe { &*(buf.as_ptr().cast::<CMSG_SIGNER_INFO>()) };
    let cert_info = CERT_INFO {
        Issuer: signer_info.Issuer,
        SerialNumber: signer_info.SerialNumber,
        ..Default::default()
    };

    // SAFETY: store is valid and cert_info points to valid Issuer/SerialNumber blobs in buf.
    let cert_ctx = unsafe {
        CertFindCertificateInStore(
            store,
            X509_ASN_ENCODING | PKCS_7_ASN_ENCODING,
            0,
            CERT_FIND_SUBJECT_CERT,
            Some((&cert_info as *const CERT_INFO).cast::<c_void>()),
            None,
        )
    };
    if cert_ctx.is_null() {
        return None;
    }

    let mut name_buf = [0u16; 256];
    // SAFETY: cert_ctx is a valid CERT_CONTEXT pointer and name_buf is stack-allocated.
    let len = unsafe {
        CertGetNameStringW(
            cert_ctx,
            CERT_NAME_SIMPLE_DISPLAY_TYPE,
            0,
            None,
            Some(&mut name_buf),
        )
    };
    // SAFETY: cert_ctx was returned by CertFindCertificateInStore and must be freed once.
    let _ = unsafe { CertFreeCertificateContext(Some(cert_ctx)) };

    if len <= 1 {
        return None;
    }
    let name = String::from_utf16_lossy(&name_buf[..(len as usize - 1)])
        .trim()
        .to_owned();
    if name.is_empty() { None } else { Some(name) }
}

pub fn virustotal_file_url(sha256: &str) -> String {
    format!("https://www.virustotal.com/gui/file/{sha256}")
}

pub fn compute_file_sha256(path: &str) -> Result<String, CoreError> {
    if path.trim().is_empty() {
        return Err(CoreError::NotFound);
    }
    let mut file = std::fs::File::open(path).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound => CoreError::NotFound,
        std::io::ErrorKind::PermissionDenied => CoreError::AccessDenied,
        _ => CoreError::Win32(err.raw_os_error().unwrap_or(1) as u32),
    })?;

    struct AlgGuard(BCRYPT_ALG_HANDLE);
    impl Drop for AlgGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: algorithm handle was opened by BCryptOpenAlgorithmProvider.
                let _ = unsafe { BCryptCloseAlgorithmProvider(self.0, 0) };
            }
        }
    }
    struct HashGuard(BCRYPT_HASH_HANDLE);
    impl Drop for HashGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                // SAFETY: hash handle was created by BCryptCreateHash.
                let _ = unsafe { BCryptDestroyHash(self.0) };
            }
        }
    }

    let mut alg = BCRYPT_ALG_HANDLE::default();
    // SAFETY: BCRYPT_SHA256_ALGORITHM is a static CNG algorithm identifier.
    let status = unsafe {
        BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_SHA256_ALGORITHM, None, Default::default())
    };
    if status.is_err() {
        return Err(CoreError::Win32(status.0 as u32));
    }
    let _alg_guard = AlgGuard(alg);

    let mut hash = BCRYPT_HASH_HANDLE::default();
    // SAFETY: alg is a valid SHA-256 algorithm provider handle.
    let status = unsafe { BCryptCreateHash(alg, &mut hash, None, None, 0) };
    if status.is_err() {
        return Err(CoreError::Win32(status.0 as u32));
    }
    let _hash_guard = HashGuard(hash);

    let mut chunk = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut chunk)
            .map_err(|err| CoreError::Win32(err.raw_os_error().unwrap_or(1) as u32))?;
        if n == 0 {
            break;
        }
        // SAFETY: hash is a valid CNG hash handle and &chunk[..n] is valid for n bytes.
        let status = unsafe { BCryptHashData(hash, &chunk[..n], 0) };
        if status.is_err() {
            return Err(CoreError::Win32(status.0 as u32));
        }
    }

    let mut digest = [0u8; 32];
    // SAFETY: hash is valid and digest is 32 bytes for SHA-256.
    let status = unsafe { BCryptFinishHash(hash, &mut digest, 0) };
    if status.is_err() {
        return Err(CoreError::Win32(status.0 as u32));
    }

    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_system_binary_outside_system32() {
        assert!(
            check_system_path_anomaly("C:\\Windows\\System32\\svchost.exe", "svchost.exe")
                .is_none()
        );
        assert!(check_system_path_anomaly("C:\\Temp\\svchost.exe", "svchost.exe").is_some());
        assert!(check_system_path_anomaly("C:\\Temp\\notepad.exe", "notepad.exe").is_none());
    }

    #[test]
    fn verifies_signed_windows_binary_and_handles_missing_path() {
        let missing = verify_process_trust("", "test.exe");
        assert_eq!(missing.status, SignatureStatus::Unknown);

        let sys_dll = "C:\\Windows\\System32\\kernel32.dll";
        if std::path::Path::new(sys_dll).exists() {
            let report = verify_process_trust(sys_dll, "kernel32.dll");
            assert_eq!(report.status, SignatureStatus::Verified);
            assert!(report.signer.is_some());
        }
    }

    #[test]
    fn computes_sha256_and_formats_virustotal_url() {
        let dir = std::env::temp_dir().join("velt_sha256_test");
        let _ = std::fs::create_dir_all(&dir);
        let empty_path = dir.join("empty.bin");
        std::fs::write(&empty_path, b"").unwrap();
        let digest = compute_file_sha256(&empty_path.to_string_lossy()).unwrap();
        assert_eq!(
            digest,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            virustotal_file_url(&digest),
            "https://www.virustotal.com/gui/file/e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let _ = std::fs::remove_file(&empty_path);
        assert!(compute_file_sha256("").is_err());
    }
}
