use super::*;

#[test]
fn approval_bytes_follow_windows_enabled_convention() {
    assert!(!approval_enabled(REG_BINARY, &[0x01, 0, 0]));
    assert!(!approval_enabled(REG_BINARY, &[0x03, 0, 0]));
    assert!(approval_enabled(REG_BINARY, &[0x02, 0, 0]));
    assert!(approval_enabled(REG_BINARY, &[]));
    assert!(approval_enabled(REG_SZ, &[0x03]));
}

#[test]
fn startup_items_sort_by_case_insensitive_name_then_id() {
    let mut items = vec![
        StartupItem {
            id: "z".to_owned(),
            name: "alpha".to_owned(),
            command: String::new(),
            source: StartupSource::StartupFolder,
            enabled: true,
        },
        StartupItem {
            id: "a".to_owned(),
            name: "Alpha".to_owned(),
            command: String::new(),
            source: StartupSource::StartupFolder,
            enabled: true,
        },
        StartupItem {
            id: "b".to_owned(),
            name: "beta".to_owned(),
            command: String::new(),
            source: StartupSource::StartupFolder,
            enabled: true,
        },
    ];
    sort_items(&mut items);
    assert_eq!(
        items
            .iter()
            .map(|item| item.id.as_str())
            .collect::<Vec<_>>(),
        ["a", "z", "b"]
    );
}

#[test]
fn format_startup_command_quotes_paths_with_spaces_once() {
    assert_eq!(
        format_startup_command(r"C:\Tools\app.exe"),
        r"C:\Tools\app.exe"
    );
    assert_eq!(
        format_startup_command(r"  C:\Program Files\My App\app.exe  "),
        r#""C:\Program Files\My App\app.exe""#
    );
    assert_eq!(
        format_startup_command(r#""C:\Program Files\My App\app.exe""#),
        r#""C:\Program Files\My App\app.exe""#
    );
}

#[test]
fn startup_name_from_path_strips_extension_and_handles_edge_cases() {
    assert_eq!(
        startup_name_from_path(r"C:\Program Files\MyApp\launcher.exe"),
        "launcher"
    );
    assert_eq!(startup_name_from_path(r#""D:\Scripts\sync.ps1""#), "sync");
    assert_eq!(startup_name_from_path("   "), "StartupApp");
}

#[test]
fn startup_deletion_propagates_failure_without_touching_real_run_keys() {
    let hklm = StartupItem {
        id: "hklm".to_owned(),
        name: "Sys".to_owned(),
        command: r"C:\Windows\sys.exe".to_owned(),
        source: StartupSource::RegistryLocalMachine,
        enabled: true,
    };
    let mut called = false;
    let result = remove_startup_item_with(&hklm, |item| {
        called = true;
        assert_eq!(item.source, StartupSource::RegistryLocalMachine);
        Err(CoreError::AccessDenied)
    });
    assert!(called);
    assert!(matches!(result, Err(CoreError::AccessDenied)));
}

#[test]
fn recycle_cancellation_and_failures_are_not_success() {
    assert!(matches!(
        recycle_result(0, true),
        Err(CoreError::Win32(1223))
    ));
    assert!(matches!(recycle_result(5, false), Err(CoreError::Win32(5))));
    assert!(recycle_result(0, false).is_ok());
}

#[test]
fn decode_string_handles_odd_byte_lengths_empty_and_invalid_utf16() {
    assert_eq!(decode_string(&[]), "");
    assert_eq!(decode_string(&[0x00]), "");
    assert_eq!(decode_string(&[b'C', 0, b':', 0, 0]), "C:");
    assert_eq!(decode_string(&[b'a', 0, b'b', 0, 0xFF]), "ab");
    assert_eq!(decode_string(&[0x00, 0xD8, 0x00, 0x00]), "\u{FFFD}");
}

#[test]
fn collect_registry_items_handles_odd_reg_sz_non_string_types_and_corrupt_approvals() {
    use windows::Win32::System::Registry::{REG_DWORD, RegDeleteTreeW};

    struct TempRegKey(Vec<u16>);
    impl Drop for TempRegKey {
        fn drop(&mut self) {
            // SAFETY: self.0 is NUL-terminated UTF-16 subkey path under HKCU.
            let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(self.0.as_ptr())) };
        }
    }

    let base = format!("Software\\VeltTestStartup_{}", std::process::id());
    let run_path = format!("{base}\\Run");
    let approved_path = format!("{base}\\Approved");
    let _guard = TempRegKey(crate::to_wide_null(&base));

    let run_wide = crate::to_wide_null(&run_path);
    let approved_wide = crate::to_wide_null(&approved_path);

    let run_create = RegistryKey::create(HKEY_CURRENT_USER, PCWSTR(run_wide.as_ptr()))
        .expect("create temp Run key");
    let approved_create = RegistryKey::create(HKEY_CURRENT_USER, PCWSTR(approved_wide.as_ptr()))
        .expect("create temp Approved key");

    let utf16_bytes = |s: &str| -> Vec<u8> {
        s.encode_utf16()
            .chain(Some(0))
            .flat_map(u16::to_le_bytes)
            .collect()
    };

    run_create
        .set_value("ValidSz", REG_SZ, &utf16_bytes(r"C:\Tools\app.exe"))
        .expect("write ValidSz");
    run_create
        .set_value(
            "ValidExpandSz",
            REG_EXPAND_SZ,
            &utf16_bytes(r"%SystemRoot%\System32\notepad.exe"),
        )
        .expect("write ValidExpandSz");
    run_create
        .set_value("OddLengthSz", REG_SZ, &[b'D', 0, b':', 0, 0])
        .expect("write OddLengthSz");
    run_create
        .set_value("OneByteSz", REG_SZ, &[0x00])
        .expect("write OneByteSz");
    run_create
        .set_value("DwordEntry", REG_DWORD, &1u32.to_le_bytes())
        .expect("write DwordEntry");
    run_create
        .set_value("BinaryEntry", REG_BINARY, &[1, 2, 3])
        .expect("write BinaryEntry");

    approved_create
        .set_value("ValidSz", REG_BINARY, &[0x03, 0, 0, 0])
        .expect("write ValidSz approval");
    approved_create
        .set_value("ValidExpandSz", REG_BINARY, &[])
        .expect("write ValidExpandSz empty approval");
    approved_create
        .set_value("OddLengthSz", REG_DWORD, &1u32.to_le_bytes())
        .expect("write OddLengthSz non-binary approval");

    drop(run_create);
    drop(approved_create);

    let run_query = RegistryKey::open(
        HKEY_CURRENT_USER,
        PCWSTR(run_wide.as_ptr()),
        KEY_QUERY_VALUE,
    )
    .expect("open temp Run key")
    .expect("temp Run key exists");
    let approved_query = RegistryKey::open(
        HKEY_CURRENT_USER,
        PCWSTR(approved_wide.as_ptr()),
        KEY_QUERY_VALUE,
    )
    .expect("open temp Approved key");

    let mut items = Vec::new();
    collect_registry_items(
        &run_query,
        approved_query.as_ref(),
        StartupSource::RegistryCurrentUser,
        &mut items,
    )
    .expect("enumeration should not fail with error 13");
    sort_items(&mut items);

    let summary: Vec<(&str, &str, bool)> = items
        .iter()
        .map(|i| (i.name.as_str(), i.command.as_str(), i.enabled))
        .collect();
    assert_eq!(
        summary,
        vec![
            ("OddLengthSz", "D:", true),
            ("OneByteSz", "", true),
            ("ValidExpandSz", r"%SystemRoot%\System32\notepad.exe", true),
            ("ValidSz", r"C:\Tools\app.exe", false),
        ]
    );
}

#[test]
fn protected_startup_entries_are_detected() {
    let normal = StartupItem {
        id: "hkcu".to_owned(),
        name: "MyApp".to_owned(),
        command: r"C:\Tools\myapp.exe --tray".to_owned(),
        source: StartupSource::RegistryCurrentUser,
        enabled: true,
    };
    assert!(!is_protected_startup_item(&normal));

    let packaged = StartupItem {
        id: "pkg".to_owned(),
        name: "AppPkg".to_owned(),
        command: r"C:\Program Files\WindowsApps\Vendor.App_1.0\app.exe".to_owned(),
        source: StartupSource::RegistryCurrentUser,
        enabled: true,
    };
    assert!(is_protected_startup_item(&packaged));
    assert!(matches!(
        remove_startup_item_with(&packaged, |_| panic!("protected entry reached deletion")),
        Err(CoreError::AccessDenied)
    ));
}
