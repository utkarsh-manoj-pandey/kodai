//! Pure RAM Governor state machine (K1) with thresholds, hysteresis, adaptive sampling,
//! and a bounded sample ring buffer (`MAX_SAMPLE_HISTORY`).

use std::collections::VecDeque;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::source::{MemSnapshot, MemorySource};

/// Maximum historical samples retained in memory (strictly bounded ring buffer).
pub const MAX_SAMPLE_HISTORY: usize = 60;
/// Minimum floor for auto-computed RAM budget (512 MiB).
pub const MIN_AUTO_BUDGET_BYTES: u64 = 512 * 1024 * 1024;
/// Headroom reserved for the OS in auto-budget calculation (1 GiB).
pub const OS_HEADROOM_BYTES: u64 = 1024 * 1024 * 1024;
/// Hysteresis margin below the current tier threshold before stepping down.
const HYSTERESIS_MARGIN: f64 = 0.10;
/// Consecutive calm samples required to step down one pressure level.
const HYSTERESIS_SAMPLES: u8 = 3;

/// Memory pressure levels per `03c` K1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Pressure {
    /// `< 70%` of budget.
    Green,
    /// `70% .. < 85%` of budget.
    Yellow,
    /// `85% .. < 95%` of budget.
    Orange,
    /// `>= 95%` of budget or `< 5%` system RAM available.
    Red,
}

/// Target KV cache quantization level for `QuantizeKv`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KvType {
    /// Unquantized 16-bit KV cache.
    F16,
    /// 8-bit quantized KV cache.
    Q8_0,
    /// 4-bit quantized KV cache.
    Q4_0,
}

impl KvType {
    /// Engine CLI string value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::F16 => "f16",
            Self::Q8_0 => "q8_0",
            Self::Q4_0 => "q4_0",
        }
    }
}

/// Mitigation actions emitted by [`Governor::tick`] (03c K1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum GovAction {
    /// Reduce retrieved snippet budget.
    ShrinkRetrieval,
    /// Clear cached tool outputs.
    DropToolCache,
    /// Trigger early conversation compaction.
    CompactEarly,
    /// Lower inference batch size on next request/launch.
    LowerBatch,
    /// Request engine relaunch with quantized KV cache.
    QuantizeKv(KvType),
    /// Request engine relaunch with smaller context window.
    ReduceCtxNextLoad(u32),
    /// Pause background repository indexing.
    PauseIndexing,
    /// Save KV prefix snapshot and unload local engine.
    Hibernate,
    /// Wake/restore the local engine after returning from hibernation to Green pressure.
    Wake,
    /// Fall back to configured cloud provider (only if user opted in and not `local_only`).
    CloudFallback,
    /// Checkpoint workspace and pause execution with resume guidance.
    CheckpointAndPause,
}

/// Memory budget configuration for [`Governor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    /// Hard budget cap in bytes for `rss_agent + rss_engine`.
    pub ram_bytes: u64,
    /// Minimum context window allowed when emitting `ReduceCtxNextLoad`.
    pub min_ctx_size: u32,
    /// Whether `CloudFallback` may be emitted under `Red` pressure.
    pub allow_cloud_fallback: bool,
}

impl Budget {
    /// Compute `"auto"` budget per `03c` K1:
    /// `min(0.6 * total_ram, available_ram - 1 GiB)`, floored at [`MIN_AUTO_BUDGET_BYTES`].
    #[must_use]
    pub fn compute_auto(sys_total: u64, sys_available: u64, allow_cloud_fallback: bool) -> Self {
        let sixty_pct = (sys_total as f64 * 0.60) as u64;
        let avail_minus_headroom = sys_available.saturating_sub(OS_HEADROOM_BYTES);
        let raw = sixty_pct.min(avail_minus_headroom);
        let clamped = if sys_total == 0 {
            MIN_AUTO_BUDGET_BYTES
        } else {
            raw.max(MIN_AUTO_BUDGET_BYTES.min(sys_total))
        };
        Self {
            ram_bytes: clamped,
            min_ctx_size: 2048,
            allow_cloud_fallback,
        }
    }

    /// Construct from explicit `budget.ram_mb` override.
    #[must_use]
    pub const fn from_mb(ram_mb: u64, allow_cloud_fallback: bool) -> Self {
        Self {
            ram_bytes: ram_mb.saturating_mul(1024 * 1024),
            min_ctx_size: 2048,
            allow_cloud_fallback,
        }
    }
}

/// Pure RAM Governor with hysteresis and bounded sample history.
pub struct Governor<S: MemorySource> {
    src: S,
    budget: Budget,
    state: Pressure,
    calm_streak: u8,
    current_ctx: u32,
    current_kv: KvType,
    hibernated: bool,
    history: VecDeque<MemSnapshot>,
}

impl<S: MemorySource> Governor<S> {
    /// Create a new [`Governor`] starting in [`Pressure::Green`].
    #[must_use]
    pub fn new(src: S, budget: Budget, initial_ctx: u32) -> Self {
        Self {
            src,
            budget,
            state: Pressure::Green,
            calm_streak: 0,
            current_ctx: initial_ctx.max(budget.min_ctx_size),
            current_kv: KvType::F16,
            hibernated: false,
            history: VecDeque::with_capacity(MAX_SAMPLE_HISTORY),
        }
    }

    /// Notify governor of the currently active engine KV type so `QuantizeKv` steps down cleanly.
    pub fn set_current_kv(&mut self, kv: KvType) {
        self.current_kv = kv;
    }

    /// Notify governor of the currently active context window size.
    pub fn set_current_ctx(&mut self, ctx: u32) {
        self.current_ctx = ctx.max(self.budget.min_ctx_size);
    }

    /// Current pressure tier.
    #[must_use]
    pub const fn state(&self) -> Pressure {
        self.state
    }

    /// Configured budget.
    #[must_use]
    pub const fn budget(&self) -> Budget {
        self.budget
    }

    /// Mutable access to underlying [`MemorySource`] (e.g. to update engine PID).
    pub fn source_mut(&mut self) -> &mut S {
        &mut self.src
    }

    /// Adaptive sampling interval per `03c` K1 (`2 s` Green/Yellow, `500 ms` Orange/Red).
    #[must_use]
    pub const fn sample_interval(&self) -> Duration {
        match self.state {
            Pressure::Green | Pressure::Yellow => Duration::from_secs(2),
            Pressure::Orange | Pressure::Red => Duration::from_millis(500),
        }
    }

    /// Bounded recent snapshot history (at most [`MAX_SAMPLE_HISTORY`] entries).
    #[must_use]
    pub fn history(&self) -> &VecDeque<MemSnapshot> {
        &self.history
    }

    /// Sample memory, update state with hysteresis, and emit mitigation actions.
    ///
    /// Never emits any actions when remaining in [`Pressure::Green`].
    pub fn tick(&mut self) -> Vec<GovAction> {
        let snap = self.src.snapshot();
        if self.history.len() == MAX_SAMPLE_HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(snap);

        let ratio = compute_ratio(snap, self.budget.ram_bytes);
        let raw_level = classify_pressure(ratio, snap.sys_total, snap.sys_available);

        let prev = self.state;
        if raw_level > self.state {
            // Escalate immediately to protect the machine.
            self.state = raw_level;
            self.calm_streak = 0;
        } else if raw_level < self.state {
            // Step down only after 3 consecutive samples >= 10% below current threshold.
            let step_down_ceiling = threshold_for(self.state) - HYSTERESIS_MARGIN;
            let avail_ok =
                snap.sys_total == 0 || (snap.sys_available as f64 / snap.sys_total as f64) >= 0.08;
            if ratio < step_down_ceiling && avail_ok {
                self.calm_streak = self.calm_streak.saturating_add(1);
                if self.calm_streak >= HYSTERESIS_SAMPLES {
                    self.state = step_down(self.state);
                    self.calm_streak = 0;
                }
            } else {
                self.calm_streak = 0;
            }
        } else {
            self.calm_streak = 0;
        }

        // When transitioning back to Green after hibernating, emit Wake once.
        if self.state == Pressure::Green {
            if prev > Pressure::Green && self.hibernated {
                self.hibernated = false;
                return vec![GovAction::Wake];
            }
            return Vec::new();
        }
        if self.state <= prev {
            return Vec::new();
        }
        self.actions_for_state(self.state)
    }

    fn actions_for_state(&mut self, state: Pressure) -> Vec<GovAction> {
        match state {
            Pressure::Green => Vec::new(),
            Pressure::Yellow => vec![
                GovAction::ShrinkRetrieval,
                GovAction::DropToolCache,
                GovAction::CompactEarly,
            ],
            Pressure::Orange => {
                let mut actions = vec![GovAction::PauseIndexing, GovAction::LowerBatch];
                let next_kv = match self.current_kv {
                    KvType::F16 => KvType::Q8_0,
                    KvType::Q8_0 | KvType::Q4_0 => KvType::Q4_0,
                };
                if next_kv != self.current_kv {
                    self.current_kv = next_kv;
                    actions.push(GovAction::QuantizeKv(next_kv));
                }
                let next_ctx = (self.current_ctx / 2).max(self.budget.min_ctx_size);
                if next_ctx < self.current_ctx {
                    self.current_ctx = next_ctx;
                    actions.push(GovAction::ReduceCtxNextLoad(next_ctx));
                }
                actions
            }
            Pressure::Red => {
                self.hibernated = true;
                let mut actions = vec![GovAction::PauseIndexing, GovAction::Hibernate];
                if self.budget.allow_cloud_fallback {
                    actions.push(GovAction::CloudFallback);
                } else {
                    actions.push(GovAction::CheckpointAndPause);
                }
                actions
            }
        }
    }
}

/// Compute effective utilization ratio (`0.0..`).
/// When `rss_supported` is false or `budget_bytes == 0`, falls back to system RAM consumption ratio.
#[must_use]
pub fn compute_ratio(snap: MemSnapshot, budget_bytes: u64) -> f64 {
    let raw = if snap.rss_supported && budget_bytes > 0 {
        snap.used_managed() as f64 / budget_bytes as f64
    } else if snap.sys_total > 0 {
        snap.sys_total.saturating_sub(snap.sys_available) as f64 / snap.sys_total as f64
    } else {
        0.0
    };
    if raw.is_finite() {
        raw.max(0.0)
    } else {
        0.0
    }
}

/// Classify raw pressure level from utilization ratio and system free-RAM ratio.
/// Handles `NaN`, non-finite ratios, and `sys_total == 0` safely.
#[must_use]
pub fn classify_pressure(ratio: f64, sys_total: u64, sys_available: u64) -> Pressure {
    let safe_ratio = if ratio.is_nan() || ratio.is_sign_negative() {
        0.0
    } else if ratio.is_infinite() {
        1.0
    } else {
        ratio
    };
    let low_sys = sys_total > 0 && (sys_available as f64 / sys_total as f64) < 0.05;
    if safe_ratio >= 0.95 || low_sys {
        Pressure::Red
    } else if safe_ratio >= 0.85 {
        Pressure::Orange
    } else if safe_ratio >= 0.70 {
        Pressure::Yellow
    } else {
        Pressure::Green
    }
}

const fn threshold_for(p: Pressure) -> f64 {
    match p {
        Pressure::Green => 0.0,
        Pressure::Yellow => 0.70,
        Pressure::Orange => 0.85,
        Pressure::Red => 0.95,
    }
}

const fn step_down(p: Pressure) -> Pressure {
    match p {
        Pressure::Red => Pressure::Orange,
        Pressure::Orange => Pressure::Yellow,
        Pressure::Yellow | Pressure::Green => Pressure::Green,
    }
}
