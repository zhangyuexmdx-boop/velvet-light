//! Domain-partitioned UI action dispatch for `VeltApp`.

mod memory;
mod models;
mod navigation;
mod process;
mod services;
mod settings;

use velt_ui::UiAction;
use windows::Win32::Foundation::HWND;

use crate::VeltApp;

pub(crate) use navigation::{open_pro_inspector, submit_run_modal};

#[inline(never)]
pub(crate) fn fmt_err(prefix: &str, err: &dyn std::fmt::Display) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(prefix.len() + 32);
    s.push_str(prefix);
    s.push_str(": ");
    let _ = write!(s, "{err}");
    s
}

#[inline(never)]
pub(crate) fn concat_str(a: &str, b: &str, c: &str) -> String {
    let mut s = String::with_capacity(a.len() + b.len() + c.len());
    s.push_str(a);
    s.push_str(b);
    s.push_str(c);
    s
}

#[inline(never)]
pub(crate) fn fmt_u64(prefix: &str, val: u64, suffix: &str) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(prefix.len() + suffix.len() + 12);
    s.push_str(prefix);
    let _ = write!(s, "{val}");
    s.push_str(suffix);
    s
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DispatchFlow {
    Continue,
    ReturnEarly,
}

pub(crate) fn dispatch(app: &mut VeltApp, hwnd: HWND, action: &UiAction) -> DispatchFlow {
    // Deliberately exhaustive: adding a UI intent must select one owning
    // domain in every build, not just trip a late debug assertion.
    let handled = match action {
        UiAction::None | UiAction::CloseContextMenu | UiAction::OpenContextSubmenu(..) => {
            return DispatchFlow::Continue;
        }
        UiAction::ToggleMessageDetails
        | UiAction::SelectTab(..)
        | UiAction::SelectMetric(..)
        | UiAction::TogglePerfCompact
        | UiAction::SelectNetAdapter(..)
        | UiAction::SelectGpu(..)
        | UiAction::SelectNpu(..)
        | UiAction::SelectDisk(..)
        | UiAction::SetDiskViewSmart(..)
        | UiAction::RefreshDiskSmart
        | UiAction::SetMode(..)
        | UiAction::SetFilter(..)
        | UiAction::ToggleTreeView
        | UiAction::ToggleCategory(..)
        | UiAction::ToggleCpuGrid
        | UiAction::SetCpuGrid(..)
        | UiAction::SelectCpuCore(..)
        | UiAction::DismissAnomalyBanner
        | UiAction::ZoomHistoryIn
        | UiAction::ZoomHistoryOut
        | UiAction::CycleSort
        | UiAction::SortBy(..)
        | UiAction::TogglePause
        | UiAction::CloseDrawer
        | UiAction::ToggleDrawer
        | UiAction::JumpSettingsSection(..)
        | UiAction::OpenProInspectorPid(..)
        | UiAction::ExportCsv(..)
        | UiAction::ToggleColMenu
        | UiAction::ToggleProcCol(..)
        | UiAction::OpenRunModal
        | UiAction::CloseRunModal
        | UiAction::SubmitRunModal
        | UiAction::ToggleRunAsAdmin
        | UiAction::FocusRunInput
        | UiAction::FocusSearch
        | UiAction::JumpPerfMetric(..)
        | UiAction::ClearSearch
        | UiAction::OpenPalette
        | UiAction::ClosePalette
        | UiAction::ClearPaletteInput
        | UiAction::ExecutePaletteIdx(..) => navigation::handle(app, hwnd, action),
        UiAction::ToggleLeakFilter
        | UiAction::RevealAnomaly(..)
        | UiAction::MuteAnomaly(..)
        | UiAction::IgnoreAnomalyProgram(..)
        | UiAction::EndSelected
        | UiAction::SelectProcess(..)
        | UiAction::ToggleExpandPid(..)
        | UiAction::SetDrawerTab(..)
        | UiAction::SuspendThread(..)
        | UiAction::ResumeThread(..)
        | UiAction::ToggleSuspendSelected
        | UiAction::OpenSelectedLocation
        | UiAction::EndTreeSelected
        | UiAction::JumpToPpid(..)
        | UiAction::SetPrioritySelected(..)
        | UiAction::CopyCommandLine
        | UiAction::EndProcessPid(..)
        | UiAction::KillProcessTreePid(..)
        | UiAction::ToggleSuspendPid(..)
        | UiAction::SetProcessPriorityPid(..)
        | UiAction::OpenProcessLocationPid(..)
        | UiAction::CopyProcessPathPid(..)
        | UiAction::CopyProcessCommandLinePid(..)
        | UiAction::CopyProcessSha256Pid(..)
        | UiAction::CopyProcessPid(..)
        | UiAction::CopyProcessNamePid(..)
        | UiAction::CopyProcessRowPid(..)
        | UiAction::SetEfficiencyModePid(..)
        | UiAction::EmptyWorkingSetPid(..)
        | UiAction::AddProcessRulePid(..)
        | UiAction::ConfirmEndProcess(..)
        | UiAction::ToggleWatchProcessPid(..) => process::handle(app, hwnd, action),
        UiAction::ToggleLeakDetection
        | UiAction::RestoreLeakIgnored(..)
        | UiAction::RestoreAllLeakIgnored
        | UiAction::SetFontScalePct(..)
        | UiAction::SetSampleInterval(..)
        | UiAction::SetCloseBehavior(..)
        | UiAction::ToggleEscClosesWindow
        | UiAction::RecordMemoryHotkey
        | UiAction::ClearMemoryHotkey
        | UiAction::RecordGlobalHotkey(..)
        | UiAction::ClearGlobalHotkey(..)
        | UiAction::FocusSettingsSearch
        | UiAction::ClearSettingsSearch
        | UiAction::SetFloatingPillSurface(..)
        | UiAction::SetFloatingPillDblClick(..)
        | UiAction::SetPillPreviewDark(..)
        | UiAction::ApplyMonitorPreset(..)
        | UiAction::SetCpuAlertThreshold(..)
        | UiAction::SetMemAlertThreshold(..)
        | UiAction::ToggleFullscreenThrottleSampling
        | UiAction::ToggleFullscreenSilenceAlerts
        | UiAction::RetrySettingsSave
        | UiAction::ExportSettingsJson
        | UiAction::ImportSettingsJson
        | UiAction::ResetSettingsDefault
        | UiAction::CloseModalCancel
        | UiAction::CloseModalToggleRemember
        | UiAction::CloseModalMinimizeToTray
        | UiAction::CloseModalExit
        | UiAction::ToggleFloatingPill
        | UiAction::SetFloatingPillStyle(..)
        | UiAction::SetFloatingPillOpacity(..)
        | UiAction::ToggleFloatingPillMetric(..)
        | UiAction::ToggleFloatingPillShowBars
        | UiAction::ToggleFloatingPillLocked
        | UiAction::ToggleFloatingPillSnapEdge
        | UiAction::ToggleFloatingPillAutoHide
        | UiAction::ToggleCpuUseUtility
        | UiAction::ToggleLaunchAtStartup
        | UiAction::ToggleTaskmgrTakeover
        | UiAction::ToggleLanguage
        | UiAction::ToggleAlwaysOnTop
        | UiAction::ToggleTrimOnTrayHide
        | UiAction::ToggleHardwareAcceleration
        | UiAction::CycleDefaultTab
        | UiAction::SetTrayIconStyle(..)
        | UiAction::TogglePillClickThrough
        | UiAction::OpenColPicker
        | UiAction::CloseColPicker
        | UiAction::ToggleExtraProcCol(..)
        | UiAction::ResetProcCols
        | UiAction::RequestElevation
        | UiAction::ToggleHoverPauseSort
        | UiAction::WinMinimize
        | UiAction::WinMaximize
        | UiAction::WinClose => settings::handle(app, hwnd, action),
        UiAction::FocusHunterInput
        | UiAction::RunHunterFileCheck
        | UiAction::ClearHunterFile
        | UiAction::PickHunterFiles
        | UiAction::PickHunterFolder
        | UiAction::RunHunterPortQuery
        | UiAction::SelectQuickPort(..)
        | UiAction::ClearHunterPort
        | UiAction::CopyHunterPortAddress(..)
        | UiAction::LocatePortPid(..)
        | UiAction::KillPortPid(..)
        | UiAction::CopyHunterPortName(..)
        | UiAction::CopyHunterPortRow(..)
        | UiAction::DisconnectHunterTcp(..)
        | UiAction::FlushDnsCache
        | UiAction::SetPortProtoFilter(..)
        | UiAction::SetPortStateFilter(..)
        | UiAction::TogglePortGroupByApp
        | UiAction::TogglePortGroup(..) => None,
        UiAction::AddStartupItem
        | UiAction::DeleteStartupItem(..)
        | UiAction::ToggleStartup(..)
        | UiAction::OpenStartupLocation(..)
        | UiAction::CopyStartupCommand(..)
        | UiAction::CopyStartupName(..)
        | UiAction::CopyStartupRow(..)
        | UiAction::RequestDeleteStartup(..)
        | UiAction::ConfirmDeleteStartup(..)
        | UiAction::CancelDeleteConfirm => services::handle(app, hwnd, action),
        UiAction::SetHistoryWindow7d(..)
        | UiAction::TogglePinHistoryPoint
        | UiAction::SetHistoryMetric(..)
        | UiAction::SetHistoryViewMode(..)
        | UiAction::ResetHistoryZoom
        | UiAction::JumpToHistoryRange(..)
        | UiAction::StopWatchProgram(..)
        | UiAction::RemoveWatchProgram(..)
        | UiAction::SelectWatchProgram(..)
        | UiAction::SelectWatchRun(..)
        | UiAction::SelectWatchCompareRun(..)
        | UiAction::SetWatchMetric(..)
        | UiAction::ToggleMemTarget(..)
        | UiAction::ApplyMemPreset(..)
        | UiAction::CleanMemoryCustom
        | UiAction::SetMemoryCleanMode(..)
        | UiAction::CleanSystemMemory
        | UiAction::SetAutoCleanThreshold(..)
        | UiAction::SetAutoCleanInterval(..) => memory::handle(app, hwnd, action),
        UiAction::AiUnloadModel { .. }
        | UiAction::AiPauseRuntime { .. }
        | UiAction::AiStopRuntime { .. }
        | UiAction::AiPauseProject { .. }
        | UiAction::AiStopProject { .. } => models::handle(app, hwnd, action),
    };
    handled.unwrap_or_else(|| {
        if let Some(ui) = &mut app.ui {
            ui.show_toast("当前操作未能由对应页面处理，请重新选择目标");
        }
        DispatchFlow::ReturnEarly
    })
}
