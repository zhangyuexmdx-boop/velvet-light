//! Honest power attribution for a runtime or project.
//!
//! No Windows counter reports board power per process. Velt therefore uses the
//! measured board power and splits it by the busiest-engine GPU share, falling
//! back to the VRAM share when only memory is visible. The UI labels the result
//! as an estimate; when the card exposes no power sensor the value is `None`.

use velt_core::GpuAdapterSample;

pub fn estimate_power(
    adapter: Option<&GpuAdapterSample>,
    members: &[(u32, i64)],
    snapshot_processes: &[velt_core::ProcessSample],
    member_vram_bytes: u64,
) -> Option<f32> {
    let adapter = adapter?;
    let board_watts = adapter.power_watts?;
    if !board_watts.is_finite() || board_watts <= 0.0 {
        return None;
    }

    let member_util: f32 = snapshot_processes
        .iter()
        .filter(|process| members.iter().any(|(pid, _)| *pid == process.pid))
        .map(|process| process.gpu_percent.clamp(0.0, 100.0))
        .sum();
    let total_util: f32 = snapshot_processes
        .iter()
        .map(|process| process.gpu_percent.clamp(0.0, 100.0))
        .sum();

    let share = if member_util > 0.0 {
        member_util
            / total_util
                .max(member_util)
                .max(adapter.utilization_percent)
                .max(1.0)
    } else if adapter.vram_used_bytes > 0 && member_vram_bytes > 0 {
        member_vram_bytes as f32 / adapter.vram_used_bytes as f32
    } else {
        return None;
    };
    let watts = (board_watts * share.clamp(0.0, 1.0) * 10.0).round() / 10.0;
    (watts > 0.0).then_some(watts)
}

pub fn primary_power_adapter(snapshot: &velt_core::SystemSnapshot) -> Option<&GpuAdapterSample> {
    snapshot
        .summary
        .gpus
        .iter()
        .find(|adapter| adapter.power_watts.is_some())
        .or_else(|| snapshot.summary.gpus.first())
}

#[cfg(test)]
mod tests {
    use super::*;
    use velt_core::GpuAdapterSample;

    fn adapter(power: Option<f32>, used: u64, util: f32) -> GpuAdapterSample {
        GpuAdapterSample {
            power_watts: power,
            vram_used_bytes: used,
            utilization_percent: util,
            ..GpuAdapterSample::default()
        }
    }

    fn process(pid: u32, gpu_percent: f32) -> velt_core::ProcessSample {
        let mut sample = crate::test_support::sample(pid, "p", "", "", 0, 0.0, 0);
        sample.gpu_percent = gpu_percent;
        sample
    }

    #[test]
    fn splits_board_power_by_engine_share() {
        let processes = vec![process(10, 60.0), process(20, 20.0)];
        let watts = estimate_power(
            Some(&adapter(Some(300.0), 10 << 30, 80.0)),
            &[(10, 100)],
            &processes,
            0,
        );
        assert_eq!(watts, Some(225.0));
    }

    #[test]
    fn falls_back_to_vram_share() {
        let processes = vec![process(10, 0.0)];
        let watts = estimate_power(
            Some(&adapter(Some(200.0), 8 << 30, 0.0)),
            &[(10, 100)],
            &processes,
            2 << 30,
        );
        assert_eq!(watts, Some(50.0));
    }

    #[test]
    fn missing_sensor_stays_missing() {
        let processes = vec![process(10, 50.0)];
        assert_eq!(
            estimate_power(Some(&adapter(None, 1, 50.0)), &[(10, 100)], &processes, 0),
            None
        );
    }
}
