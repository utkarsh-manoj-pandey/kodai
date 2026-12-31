//! K1 RAM Governor: memory telemetry, pressure state machine with hysteresis,
//! auto-budget computation, and action executor seams.

#![forbid(unsafe_code)]

pub mod executor;
pub mod source;
pub mod state;

pub use executor::{
    dispatch_actions, plan_actions, ExecutionSummary, GovernorExecutor, RelaunchPlan,
};
pub use source::{MemSnapshot, MemorySource, SysinfoMemorySource};
pub use state::{
    classify_pressure, compute_ratio, Budget, GovAction, Governor, KvType, Pressure,
    MAX_SAMPLE_HISTORY, MIN_AUTO_BUDGET_BYTES, OS_HEADROOM_BYTES,
};

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::VecDeque;

    struct FakeSource {
        samples: VecDeque<MemSnapshot>,
        last: MemSnapshot,
    }

    impl FakeSource {
        fn new(samples: Vec<MemSnapshot>) -> Self {
            Self {
                samples: samples.into(),
                last: MemSnapshot::default(),
            }
        }
    }

    impl MemorySource for FakeSource {
        fn snapshot(&mut self) -> MemSnapshot {
            if let Some(s) = self.samples.pop_front() {
                self.last = s;
            }
            self.last
        }
    }

    fn snap(used_mb: u64, total_mb: u64, avail_mb: u64) -> MemSnapshot {
        MemSnapshot {
            rss_agent: used_mb * 1024 * 1024,
            rss_engine: 0,
            sys_total: total_mb * 1024 * 1024,
            sys_available: avail_mb * 1024 * 1024,
            rss_supported: true,
            engine_rss_ok: false,
        }
    }

    #[test]
    fn transitions_hysteresis_and_red_hibernate_restore_sequence() {
        let budget = Budget::from_mb(1000, false);
        let samples = vec![
            snap(500, 8000, 4000), // Green
            snap(720, 8000, 4000), // Yellow (escalates immediately)
            snap(880, 8000, 4000), // Orange
            snap(960, 8000, 4000), // Red -> Hibernate + CheckpointAndPause
            snap(400, 8000, 4000), // calm 1 (still Red)
            snap(400, 8000, 4000), // calm 2 (still Red)
            snap(400, 8000, 4000), // calm 3 -> Orange
            snap(400, 8000, 4000), // calm 1
            snap(400, 8000, 4000), // calm 2
            snap(400, 8000, 4000), // calm 3 -> Yellow
            snap(400, 8000, 4000), // calm 1
            snap(400, 8000, 4000), // calm 2
            snap(400, 8000, 4000), // calm 3 -> Green
        ];
        let mut gov = Governor::new(FakeSource::new(samples), budget, 8192);

        assert!(gov.tick().is_empty());
        assert_eq!(gov.state(), Pressure::Green);

        let y = gov.tick();
        assert_eq!(gov.state(), Pressure::Yellow);
        assert!(y.contains(&GovAction::CompactEarly));

        let o = gov.tick();
        assert_eq!(gov.state(), Pressure::Orange);
        assert!(o.contains(&GovAction::PauseIndexing));
        let plan = plan_actions(&o);
        assert!(plan.relaunch.is_some());

        let r = gov.tick();
        assert_eq!(gov.state(), Pressure::Red);
        assert!(r.contains(&GovAction::Hibernate));
        assert!(r.contains(&GovAction::CheckpointAndPause));

        // 2 calm samples do not step down yet
        gov.tick();
        gov.tick();
        assert_eq!(gov.state(), Pressure::Red);
        // 3rd calm sample steps down Red -> Orange
        gov.tick();
        assert_eq!(gov.state(), Pressure::Orange);
        // Next 5 calm samples stay Orange -> Yellow; 6th steps down to Green and emits Wake once.
        for _ in 0..5 {
            gov.tick();
        }
        let woke = gov.tick();
        assert_eq!(gov.state(), Pressure::Green);
        assert_eq!(woke, vec![GovAction::Wake]);
        assert!(gov.tick().is_empty());
    }

    #[test]
    fn suppresses_noop_relaunch_and_handles_nan_zero_budget() {
        let mut gov = Governor::new(
            FakeSource::new(vec![snap(880, 8000, 4000)]),
            Budget::from_mb(1000, false),
            2048,
        );
        gov.set_current_kv(KvType::Q4_0);
        let actions = gov.tick();
        assert!(!actions
            .iter()
            .any(|a| matches!(a, GovAction::QuantizeKv(_))));
        assert!(!actions
            .iter()
            .any(|a| matches!(a, GovAction::ReduceCtxNextLoad(_))));

        assert_eq!(classify_pressure(f64::NAN, 0, 0), Pressure::Green);
        assert_eq!(classify_pressure(f64::INFINITY, 0, 0), Pressure::Red);
        assert_eq!(compute_ratio(snap(100, 0, 0), 0), 0.0);
    }

    #[test]
    fn auto_budget_math_and_bounded_history() {
        let b = Budget::compute_auto(16 * 1024 * 1024 * 1024, 6 * 1024 * 1024 * 1024, true);
        // min(9.6 GiB, 5.0 GiB) = 5.0 GiB
        assert_eq!(b.ram_bytes, 5 * 1024 * 1024 * 1024);

        let mut gov = Governor::new(
            FakeSource::new(vec![snap(100, 8000, 6000)]),
            Budget::from_mb(1000, false),
            4096,
        );
        for _ in 0..200 {
            let _ = gov.tick();
        }
        assert_eq!(gov.history().len(), MAX_SAMPLE_HISTORY);
    }

    proptest! {
        #[test]
        fn green_never_emits_actions(used_pct in 0u64..69u64) {
            let budget = Budget::from_mb(1000, true);
            let mut gov = Governor::new(
                FakeSource::new(vec![snap(used_pct * 10, 16000, 12000)]),
                budget,
                4096,
            );
            let actions = gov.tick();
            prop_assert_eq!(gov.state(), Pressure::Green);
            prop_assert!(actions.is_empty());
        }
    }
}
