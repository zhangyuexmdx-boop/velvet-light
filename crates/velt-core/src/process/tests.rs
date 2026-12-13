use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::{ProcessGroup, SystemCollector};

use super::*;

#[test]
fn minidump_paths_are_unique_for_concurrent_requests() {
    let workers: Vec<_> = (0..32)
        .map(|_| thread::spawn(|| default_minidump_path("test.exe", 42)))
        .collect();
    let paths: HashSet<_> = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .collect();
    assert_eq!(paths.len(), 32);
}

#[test]
fn minidump_never_truncates_an_existing_file() -> Result<(), Box<dyn std::error::Error>> {
    let path = default_minidump_path("no-overwrite", std::process::id());
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, b"existing dump")?;
    let result = write_minidump(std::process::id(), &path);
    let contents = std::fs::read(&path)?;
    std::fs::remove_file(path)?;
    assert!(result.is_err());
    assert_eq!(contents, b"existing dump");
    Ok(())
}

struct TestChild(Child);

impl TestChild {
    fn spawn() -> Result<Self, Box<dyn std::error::Error>> {
        let mut child = Self(
            Command::new(std::env::current_exe()?)
                .args(["--exact", "process::tests::controlled_child", "--nocapture"])
                .arg("--skip")
                .arg("unused-filter".repeat(64))
                .env("VELT_CORE_TEST_CHILD", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .creation_flags(0x08000000)
                .spawn()?,
        );
        let stdout = child.0.stdout.as_mut().unwrap();
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 {
                return Err("child exited before becoming ready".into());
            }
            if line.trim_end().ends_with("READY") {
                break;
            }
        }
        Ok(child)
    }

    fn pid(&self) -> u32 {
        self.0.id()
    }

    fn wait_for_exit(&mut self) -> Result<std::process::ExitStatus, Box<dyn std::error::Error>> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.0.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err("child did not exit".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for TestChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn controlled_child() {
    if std::env::var_os("VELT_CORE_TEST_CHILD").is_none() {
        return;
    }
    println!("READY");
    std::io::stdout().flush().unwrap();
    let mut input = Vec::new();
    std::io::stdin().read_to_end(&mut input).unwrap();
}

fn process(pid: u32, ppid: u32) -> ProcessSample {
    ProcessSample {
        pid,
        ppid,
        name: "test".to_owned(),
        group: ProcessGroup::App,
        cpu_percent: 0.0,
        private_working_set: 0,
        working_set_size: 0,
        disk_bytes_per_sec: 0,
        net_bps: 0,
        threads: 1,
        handles: 1,
        priority_base: 8,
        is_suspended: false,
        session_id: 1,
        commit_bytes: 0,
        kernel_percent: 0.0,
        user_percent: 0.0,
        read_total_bytes: 0,
        write_total_bytes: 0,
        create_time: 0,
        exe_path: Default::default(),
        file_description: Default::default(),
        window_title: String::new(),
        subprocess_role: String::new(),
        semantic_tag: String::new(),
        user: Default::default(),
        arch: String::new(),
        integrity: String::new(),
        is_efficiency_mode: false,
        is_hung: false,
        has_visible_window: false,
        category: crate::ProcessCategory::Background,
        gpu_percent: 0.0,
        context_switches: 0,
        hard_faults: 0,
        paged_pool_bytes: 0,
        non_paged_pool_bytes: 0,
        gpu_dedicated_bytes: 0,
        gpu_shared_bytes: 0,
        command_line: Arc::from(""),
        file_version: Arc::from(""),
    }
}

#[test]
fn split_command_and_args_handles_quoted_and_unquoted_inputs() {
    assert_eq!(split_command_and_args("   "), None);
    assert_eq!(
        split_command_and_args("\"C:\\Program Files\\App\\app.exe\" --flag 1"),
        Some((
            "C:\\Program Files\\App\\app.exe".to_owned(),
            "--flag 1".to_owned()
        ))
    );
    assert_eq!(
        split_command_and_args("notepad.exe readme.txt"),
        Some(("notepad.exe".to_owned(), "readme.txt".to_owned()))
    );
    assert_eq!(
        split_command_and_args("cmd.exe"),
        Some(("cmd.exe".to_owned(), String::new()))
    );
}

#[test]
fn inspects_current_process_threads_modules_and_handles() -> Result<(), CoreError> {
    let pid = std::process::id();
    let threads = inspect_process_threads(pid)?;
    assert!(!threads.is_empty());
    let modules = inspect_process_modules(pid)?;
    assert!(!modules.is_empty());
    let handles = inspect_process_handles(pid, &[])?;
    assert!(!handles.is_empty());
    Ok(())
}

#[test]
fn empty_working_set_and_minidump_work_on_current_process() -> Result<(), CoreError> {
    let pid = std::process::id();
    empty_working_set(pid)?;
    assert!(matches!(empty_working_set(0), Err(CoreError::AccessDenied)));
    assert!(matches!(
        set_efficiency_mode(pid, true),
        Err(CoreError::AccessDenied)
    ));
    let dump_path = default_minidump_path("velt-test", pid);
    write_minidump(pid, &dump_path)?;
    assert!(dump_path.exists());
    let _ = std::fs::remove_file(&dump_path);
    Ok(())
}

#[test]
fn controls_refuse_system_and_current_processes_and_zero_affinity() {
    for pid in [0, 4, std::process::id()] {
        for result in [
            suspend_process(pid),
            resume_process(pid),
            set_process_priority(pid, PriorityClass::Normal),
            set_process_affinity(pid, 1),
            terminate_process_tree(pid, &[]).map(|_| ()),
        ] {
            assert!(matches!(result, Err(CoreError::AccessDenied)));
        }
    }
    for pid in [0, 4, std::process::id(), u32::MAX] {
        assert!(matches!(
            set_process_affinity(pid, 0),
            Err(CoreError::Win32(87))
        ));
    }
}

#[test]
fn critical_process_names_are_case_insensitive_and_path_aware() {
    for name in [
        "LSASS.EXE",
        r"C:\Windows\System32\csrss.exe",
        "services.exe",
        "smss.exe",
        "svchost.exe",
    ] {
        assert!(is_core_process_name(name));
    }
    assert!(!is_core_process_name("example.exe"));
}

#[test]
fn suspend_thread_refuses_other_threads_in_our_process() {
    let (tx, rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let worker = thread::spawn(move || {
        // SAFETY: GetCurrentThreadId takes no arguments and has no preconditions.
        tx.send(unsafe { windows::Win32::System::Threading::GetCurrentThreadId() })
            .unwrap();
        done_rx.recv().unwrap();
    });
    let result = suspend_thread(rx.recv().unwrap());
    done_tx.send(()).unwrap();
    worker.join().unwrap();
    assert!(matches!(result, Err(CoreError::AccessDenied)));
}

#[test]
fn destructive_actions_reject_a_reused_pid_on_the_target_handle()
-> Result<(), Box<dyn std::error::Error>> {
    let mut child = TestChild::spawn()?;
    let handle = open_process(child.pid(), PROCESS_QUERY_LIMITED_INFORMATION)?;
    let created = process_create_time_from_handle(HANDLE(handle.as_raw_handle()))?;
    for result in [
        terminate_process_for_instance(child.pid(), Some(created + 1)),
        suspend_process_for_instance(child.pid(), Some(created + 1)),
        resume_process_for_instance(child.pid(), Some(created + 1)),
        set_process_priority_for_instance(child.pid(), Some(created + 1), PriorityClass::Normal),
        set_process_io_priority_for_instance(child.pid(), Some(created + 1), IoPriority::Normal),
        set_process_memory_priority_for_instance(child.pid(), Some(created + 1), 5),
        set_process_affinity_for_instance(child.pid(), Some(created + 1), 1),
        set_efficiency_mode_for_instance(child.pid(), Some(created + 1), true),
        empty_working_set_for_instance(child.pid(), Some(created + 1)),
        attach_debugger_for_instance(child.pid(), Some(created + 1)),
        write_minidump_for_instance(
            child.pid(),
            Some(created + 1),
            &default_minidump_path("stale", child.pid()),
        ),
    ] {
        assert!(matches!(result, Err(CoreError::NotFound)));
    }
    let mut sample = process(child.pid(), 0);
    sample.create_time = created + 1;
    let priority = inspect_process(child.pid())?.priority_class;
    let efficiency = query_efficiency_mode(child.pid(), None);
    let changed = if priority == PriorityClass::Idle {
        PriorityClass::Normal
    } else {
        PriorityClass::Idle
    };
    let rules = [
        crate::WatchdogRule {
            id: 1,
            process_pattern: sample.name.clone(),
            action: crate::RuleAction::Priority(changed),
            enabled: true,
        },
        crate::WatchdogRule {
            id: 2,
            process_pattern: sample.name.clone(),
            action: crate::RuleAction::EcoQoS(!efficiency),
            enabled: true,
        },
    ];
    crate::RuleEvaluator::new().evaluate(&rules, std::slice::from_ref(&sample));
    assert_eq!(inspect_process(child.pid())?.priority_class, priority);
    assert_eq!(query_efficiency_mode(child.pid(), None), efficiency);
    assert!(matches!(
        terminate_process_tree(child.pid(), &[sample]),
        Err(CoreError::NotFound)
    ));
    assert!(child.0.try_wait()?.is_none());
    Ok(())
}

#[test]
fn explorer_validation_rejects_a_non_shell_child_without_terminating_it()
-> Result<(), Box<dyn std::error::Error>> {
    let mut child = TestChild::spawn()?;
    assert!(matches!(
        restart_explorer(&[child.pid()]),
        Err(CoreError::NotFound)
    ));
    assert!(child.0.try_wait()?.is_none());
    Ok(())
}

#[test]
fn aedebug_expands_environment_without_consuming_placeholders() {
    let template = r#""%SystemRoot%\System32\debugger.exe" -p %p -e %ld"#;
    let expanded = expand_debugger_environment(template).unwrap();
    assert!(!expanded.contains("%SystemRoot%"));
    let (exe, args) = format_aedebug_command(&expanded, 42).unwrap();
    assert!(exe.ends_with(r"\System32\debugger.exe"));
    assert_eq!(args, "-p 42 -e 0");
    assert_eq!(
        format_aedebug_command("debugger.exe -p %p", 42).unwrap().1,
        "-p 42"
    );
}

#[test]
fn controls_report_missing_processes() {
    for result in [
        suspend_process(u32::MAX),
        resume_process(u32::MAX),
        set_process_priority(u32::MAX, PriorityClass::Normal),
        set_process_affinity(u32::MAX, 1),
        inspect_process(u32::MAX).map(|_| ()),
        terminate_process_tree(u32::MAX, &[]).map(|_| ()),
    ] {
        assert!(matches!(result, Err(CoreError::NotFound)));
    }
}

#[test]
fn all_priority_classes_round_trip_and_invalid_values_are_rejected() {
    for class in [
        PriorityClass::Idle,
        PriorityClass::BelowNormal,
        PriorityClass::Normal,
        PriorityClass::AboveNormal,
        PriorityClass::High,
        PriorityClass::Realtime,
    ] {
        assert_eq!(
            PriorityClass::from_windows(class.windows_value().0).unwrap(),
            class
        );
    }
    for value in [0, 1, u32::MAX] {
        assert!(matches!(
            PriorityClass::from_windows(value),
            Err(CoreError::Win32(13))
        ));
    }
}

#[test]
fn inspects_current_process_path_command_line_and_masks() -> Result<(), Box<dyn std::error::Error>>
{
    let detail = inspect_process(std::process::id())?;
    assert_eq!(detail.pid, std::process::id());
    assert!(std::path::Path::new(&detail.exe_path).is_absolute());
    let exe = std::env::current_exe()?;
    let name = exe.file_name().unwrap().to_string_lossy();
    assert!(detail.exe_path.ends_with(name.as_ref()));
    assert!(detail.command_line.contains(name.as_ref()));
    assert_ne!(detail.affinity_mask, 0);
    assert_eq!(
        detail.affinity_mask & detail.system_affinity_mask,
        detail.affinity_mask
    );
    Ok(())
}

#[test]
fn sibling_metadata_shares_paths_descriptions_and_users() -> Result<(), Box<dyn std::error::Error>>
{
    let child = TestChild::spawn()?;
    let mut descriptions = HashMap::new();
    let mut sids = HashMap::new();
    let mut users = HashSet::new();
    let parent = query_process_meta(
        std::process::id(),
        None,
        &mut descriptions,
        &mut sids,
        &mut users,
    );
    let sibling = query_process_meta(child.pid(), None, &mut descriptions, &mut sids, &mut users);
    assert!(!parent.exe_path.is_empty());
    assert!(!parent.user.is_empty());
    assert!(Arc::ptr_eq(&parent.exe_path, &sibling.exe_path));
    assert!(Arc::ptr_eq(
        &parent.file_description,
        &sibling.file_description
    ));
    assert!(Arc::ptr_eq(&parent.user, &sibling.user));
    Ok(())
}

#[test]
fn suspends_and_resumes_a_live_child() -> Result<(), Box<dyn std::error::Error>> {
    let mut child = TestChild::spawn()?;
    let mut collector = SystemCollector::new()?;
    suspend_process(child.pid())?;
    // Release the synchronous read so its thread can enter the suspend wait.
    drop(child.0.stdin.take());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snapshot = collector.collect()?;
        if snapshot
            .processes
            .iter()
            .any(|p| p.pid == child.pid() && p.is_suspended)
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "child never entered suspended state"
        );
        thread::sleep(Duration::from_millis(10));
    }
    thread::sleep(Duration::from_millis(30));
    assert!(child.0.try_wait()?.is_none());
    resume_process(child.pid())?;
    assert!(child.wait_for_exit()?.success());
    Ok(())
}

#[test]
fn updates_live_child_priority_and_affinity() -> Result<(), Box<dyn std::error::Error>> {
    let child = TestChild::spawn()?;
    let original = inspect_process(child.pid())?;
    assert!(original.command_line.contains(&"unused-filter".repeat(64)));
    for class in [
        PriorityClass::Idle,
        PriorityClass::BelowNormal,
        PriorityClass::Normal,
        PriorityClass::AboveNormal,
        PriorityClass::High,
    ] {
        set_process_priority(child.pid(), class)?;
        assert_eq!(inspect_process(child.pid())?.priority_class, class);
    }
    set_process_priority(child.pid(), original.priority_class)?;
    let mask = original.affinity_mask & original.affinity_mask.wrapping_neg();
    set_process_affinity(child.pid(), mask)?;
    assert_eq!(inspect_process(child.pid())?.affinity_mask, mask);
    assert!(matches!(
        set_process_affinity(child.pid(), 0),
        Err(CoreError::Win32(87))
    ));
    let invalid = !original.system_affinity_mask;
    if invalid != 0 {
        assert!(matches!(
            set_process_affinity(child.pid(), invalid),
            Err(CoreError::Win32(87))
        ));
    }
    set_process_affinity(child.pid(), original.affinity_mask)?;
    assert_eq!(
        inspect_process(child.pid())?.affinity_mask,
        original.affinity_mask
    );
    Ok(())
}

#[test]
fn termination_order_is_postorder_and_handles_duplicates_and_cycles() {
    let root = u32::MAX;
    let a = root - 1;
    let b = root - 2;
    let grandchild = root - 3;
    let processes = [
        process(root, grandchild),
        process(a, root),
        process(b, root),
        process(grandchild, a),
        process(a, root),
        process(root - 4, 0),
    ];
    assert_eq!(
        termination_order(root, &processes).unwrap(),
        vec![grandchild, a, b, root]
    );
    assert_eq!(termination_order(root, &[]).unwrap(), vec![root]);
    assert_eq!(
        termination_order(root, &[process(root, root)]).unwrap(),
        vec![root]
    );
}

#[test]
fn termination_checks_the_whole_tree_before_killing() -> Result<(), Box<dyn std::error::Error>> {
    let mut child = TestChild::spawn()?;
    for protected in [0, 4, std::process::id()] {
        let processes = [process(u32::MAX, child.pid()), process(protected, u32::MAX)];
        assert!(matches!(
            terminate_process_tree(child.pid(), &processes),
            Err(CoreError::AccessDenied)
        ));
        assert!(child.0.try_wait()?.is_none());
    }
    Ok(())
}

#[test]
fn terminates_only_supplied_descendants_and_ignores_missing_children()
-> Result<(), Box<dyn std::error::Error>> {
    let mut root = TestChild::spawn()?;
    let mut child = TestChild::spawn()?;
    let mut grandchild = TestChild::spawn()?;
    let mut unrelated = TestChild::spawn()?;
    let mut processes = [
        process(root.pid(), 0),
        process(child.pid(), root.pid()),
        process(grandchild.pid(), child.pid()),
        process(u32::MAX, root.pid()),
        process(unrelated.pid(), 0),
    ];
    for sample in &mut processes {
        sample.create_time = if sample.pid == u32::MAX {
            i64::MAX
        } else {
            let handle = open_process(sample.pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
            process_create_time_from_handle(HANDLE(handle.as_raw_handle()))?
        };
    }
    assert_eq!(terminate_process_tree(root.pid(), &processes)?, 3);
    for process in [&mut root, &mut child, &mut grandchild] {
        assert_eq!(process.wait_for_exit()?.code(), Some(1));
    }
    assert!(unrelated.0.try_wait()?.is_none());
    Ok(())
}

#[test]
fn classify_subprocess_role_identifies_chromium_and_edge_subprocesses() {
    assert_eq!(
        classify_subprocess_role(
            r#""C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe" --type=gpu-process --no-sandbox"#
        ),
        Some("GPU 进程")
    );
    assert_eq!(
        classify_subprocess_role(
            r#"msedge.exe --type=utility --utility-sub-type=network.mojom.NetworkService"#
        ),
        Some("网络服务")
    );
    assert_eq!(
        classify_subprocess_role(
            r#"msedge.exe --type=utility --utility-sub-type=audio.mojom.AudioService"#
        ),
        Some("音频服务")
    );
    assert_eq!(
        classify_subprocess_role(r#"msedge.exe --type=renderer --lang=zh-CN"#),
        Some("渲染进程")
    );
    assert_eq!(
        classify_subprocess_role(r#"msedge.exe --type=crashpad-handler"#),
        Some("崩溃报告")
    );
    assert_eq!(classify_subprocess_role(r#"msedge.exe"#), None);
}

#[test]
fn select_best_window_title_prefers_unowned_main_window_over_noise() {
    let candidates = vec![
        (10, "Default IME".to_owned()),
        (20, "Chrome Legacy Window".to_owned()),
        (60, "GitHub - 个人 - Microsoft Edge".to_owned()),
        (10, "Tool".to_owned()),
    ];
    assert_eq!(
        select_best_window_title(&candidates),
        "GitHub - 个人 - Microsoft Edge"
    );

    let multi = vec![
        (60, "GitHub - 个人 - Microsoft Edge".to_owned()),
        (60, "设置 - Microsoft Edge".to_owned()),
    ];
    assert_eq!(
        select_best_window_title(&multi),
        "GitHub - 个人 - Microsoft Edge (+1 窗口)"
    );
}

#[test]
fn suspend_thread_refuses_zero_and_current_thread() {
    assert!(matches!(suspend_thread(0), Err(CoreError::AccessDenied)));
    // SAFETY: GetCurrentThreadId has no pointer arguments or preconditions.
    let current_tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    assert!(matches!(
        suspend_thread(current_tid),
        Err(CoreError::AccessDenied)
    ));
    assert!(matches!(resume_thread(0), Err(CoreError::AccessDenied)));
}

#[test]
fn process_instance_create_time_verification_rejects_pid_reuse()
-> Result<(), Box<dyn std::error::Error>> {
    let pid = std::process::id();
    // SAFETY: GetCurrentProcess returns a pseudo-handle valid for the current process.
    let actual_create_time = process_create_time_from_handle(unsafe {
        windows::Win32::System::Threading::GetCurrentProcess()
    })?;
    let wrong_create_time = actual_create_time.wrapping_add(1);

    assert!(inspect_process_for_instance(pid, Some(actual_create_time)).is_ok());
    assert!(matches!(
        inspect_process_for_instance(pid, Some(wrong_create_time)),
        Err(CoreError::NotFound)
    ));

    assert!(inspect_process_modules_for_instance(pid, Some(actual_create_time)).is_ok());
    assert!(matches!(
        inspect_process_modules_for_instance(pid, Some(wrong_create_time)),
        Err(CoreError::NotFound)
    ));

    assert!(inspect_process_threads_for_instance(pid, Some(actual_create_time)).is_ok());
    assert!(matches!(
        inspect_process_threads_for_instance(pid, Some(wrong_create_time)),
        Err(CoreError::NotFound)
    ));

    assert!(inspect_process_handles_for_instance(pid, Some(actual_create_time), &[]).is_ok());
    assert!(matches!(
        inspect_process_handles_for_instance(pid, Some(wrong_create_time), &[]),
        Err(CoreError::NotFound)
    ));
    Ok(())
}

#[test]
fn io_priority_memory_priority_and_aedebug_formatting_work() -> Result<(), CoreError> {
    let mut child = Command::new("cmd.exe")
        .args(["/c", "ping -n 30 127.0.0.1 >nul"])
        .spawn()
        .expect("spawn child");
    let pid = child.id();

    let res = (|| -> Result<(), CoreError> {
        let initial_io = get_process_io_priority(pid)?;
        assert!(matches!(
            initial_io,
            IoPriority::VeryLow | IoPriority::Low | IoPriority::Normal | IoPriority::High
        ));
        set_process_io_priority(pid, IoPriority::Low)?;
        assert_eq!(get_process_io_priority(pid)?, IoPriority::Low);
        set_process_io_priority(pid, IoPriority::VeryLow)?;
        assert_eq!(get_process_io_priority(pid)?, IoPriority::VeryLow);
        if initial_io == IoPriority::Normal {
            set_process_io_priority(pid, IoPriority::Normal)?;
            assert_eq!(get_process_io_priority(pid)?, IoPriority::Normal);
        }

        let initial_mp = get_process_memory_priority(pid)?;
        assert!((1..=5).contains(&initial_mp));
        set_process_memory_priority(pid, 2)?;
        assert_eq!(get_process_memory_priority(pid)?, 2);
        assert!(matches!(
            set_process_memory_priority(pid, 6),
            Err(CoreError::Win32(87))
        ));
        Ok(())
    })();

    let _ = child.kill();
    let _ = child.wait();
    res?;

    let dump_path = default_minidump_path("sample app", 1234);
    let dump_str = dump_path.to_string_lossy();
    assert!(dump_str.contains("Velt\\dumps") || dump_str.contains("Velt/dumps"));
    assert!(dump_str.ends_with(".dmp"));

    let (exe, args) = format_aedebug_command(
        r#""C:\Program Files\WinDbg\windbg.exe" -p %ld -e %ld -g"#,
        4321,
    )
    .expect("format aedebug");
    assert_eq!(exe, r"C:\Program Files\WinDbg\windbg.exe");
    assert_eq!(args, "-p 4321 -e 0 -g");

    let (exe2, args2) = format_aedebug_command("x64dbg.exe", 999).expect("format bare exe");
    assert_eq!(exe2, "x64dbg.exe");
    assert_eq!(args2, "999");
    Ok(())
}

#[test]
fn foreground_window_filter_accepts_borderless_apps_and_rejects_tool_or_hidden_windows() {
    use crate::{ProcessCategory, classify_process_category};
    use windows::Win32::UI::WindowsAndMessaging::{
        WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    };

    let velt_main = is_foreground_app_window(
        true,
        false,
        0,
        false,
        1240,
        780,
        "Velt",
        "VeltMainWindowClass",
    );
    assert!(velt_main);
    assert_eq!(
        classify_process_category(4242, "velt.exe", r"D:\Project\pulse\velt.exe", velt_main),
        ProcessCategory::App
    );

    assert!(is_foreground_app_window(
        true,
        false,
        WS_EX_APPWINDOW.0,
        true,
        800,
        600,
        "App Dialog",
        "CustomAppWindow",
    ));

    let pill_only = is_foreground_app_window(
        true,
        false,
        WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_LAYERED.0,
        false,
        240,
        36,
        "VeltPill",
        "VeltFloatingPillClass",
    );
    assert!(!pill_only);
    assert_eq!(
        classify_process_category(4242, "velt.exe", r"D:\Project\pulse\velt.exe", pill_only),
        ProcessCategory::Background
    );

    assert!(!is_foreground_app_window(
        false,
        false,
        0,
        false,
        1240,
        780,
        "Velt",
        "VeltMainWindowClass",
    ));
    assert!(!is_foreground_app_window(
        true,
        true,
        0,
        false,
        1240,
        780,
        "Settings",
        "ApplicationFrameWindow",
    ));
    assert!(!is_foreground_app_window(
        true,
        false,
        0,
        false,
        400,
        300,
        "",
        "HiddenHelperWnd",
    ));
    assert!(!is_foreground_app_window(
        true,
        false,
        0,
        false,
        400,
        300,
        "Default IME",
        "IME",
    ));
    assert!(!is_foreground_app_window(
        true,
        false,
        0,
        false,
        0,
        0,
        "TrayMsg",
        "TrayDummyWnd",
    ));
    assert!(!is_foreground_app_window(
        true,
        false,
        0,
        true,
        320,
        200,
        "Popup",
        "OwnedPopup",
    ));
    assert!(!is_foreground_app_window(
        true,
        false,
        0,
        false,
        1920,
        1080,
        "Program Manager",
        "Progman",
    ));
    assert_eq!(
        classify_process_category(
            900,
            "svchost.exe",
            r"C:\Windows\System32\svchost.exe",
            false
        ),
        ProcessCategory::Windows
    );
}
