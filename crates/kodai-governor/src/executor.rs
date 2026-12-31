//! Action executor seam and engine relaunch plan emitted by the RAM Governor (M05 §3).

use serde::{Deserialize, Serialize};

use crate::state::{GovAction, KvType};

/// Relaunch plan executed when KV quantization or context size must change:
/// `save snapshot -> stop -> relaunch with new params -> restore if compatible`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelaunchPlan {
    /// Save prefix KV snapshot before stopping the sidecar.
    pub save_snapshot: bool,
    /// Target KV cache quantization (if changed).
    pub kv_type: Option<KvType>,
    /// Target reduced context size (if changed).
    pub ctx_size: Option<u32>,
    /// Attempt KV snapshot restore after restart when compatible.
    pub restore_if_compatible: bool,
}

/// Summary of actions applied by a [`GovernorExecutor`] implementation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecutionSummary {
    /// True if indexing should stay paused.
    pub pause_indexing: bool,
    /// True if engine should hibernate (save snapshot + unload).
    pub hibernate: bool,
    /// True if hibernated engine should wake/restore now that pressure returned to Green.
    pub wake: bool,
    /// True if execution should escalate to cloud fallback (only when allowed).
    pub cloud_fallback: bool,
    /// True if run should checkpoint and pause with resume guidance.
    pub checkpoint_and_pause: bool,
    /// True if early compaction / cache clearing was requested.
    pub shrink_context: bool,
    /// Optional engine relaunch plan if `QuantizeKv` / `ReduceCtxNextLoad` fired.
    pub relaunch: Option<RelaunchPlan>,
    /// Human-readable notes for logs/UI.
    pub notes: Vec<String>,
}

/// Sink trait allowing `kodai-core`, `kodai-index`, and `kodai-engine` to react to
/// [`GovAction`] values without introducing circular crate dependencies.
pub trait GovernorExecutor {
    /// Shrink retrieved snippet caps.
    fn shrink_retrieval(&mut self);
    /// Drop cached tool outputs.
    fn drop_tool_cache(&mut self);
    /// Trigger early conversation compaction.
    fn compact_early(&mut self);
    /// Lower inference batch size.
    fn lower_batch(&mut self);
    /// Pause background indexing.
    fn pause_indexing(&mut self);
    /// Schedule engine relaunch with new KV type / context size.
    fn schedule_relaunch(&mut self, plan: RelaunchPlan);
    /// Save snapshot and hibernate the local engine.
    fn hibernate(&mut self);
    /// Wake/restore the local engine after returning from hibernation to Green pressure.
    fn wake(&mut self) {}
    /// Switch to cloud fallback (caller enforces `local_only` / opt-in).
    fn cloud_fallback(&mut self);
    /// Save checkpoint and pause run with resume instructions.
    fn checkpoint_and_pause(&mut self);
}

/// Fold a batch of [`GovAction`]s into an [`ExecutionSummary`] and optional [`RelaunchPlan`].
#[must_use]
pub fn plan_actions(actions: &[GovAction]) -> ExecutionSummary {
    let mut summary = ExecutionSummary::default();
    let mut relaunch_kv: Option<KvType> = None;
    let mut relaunch_ctx: Option<u32> = None;

    for action in actions {
        match action {
            GovAction::ShrinkRetrieval => {
                summary.shrink_context = true;
                summary
                    .notes
                    .push(String::from("shrinking retrieval budget"));
            }
            GovAction::DropToolCache => {
                summary.shrink_context = true;
                summary
                    .notes
                    .push(String::from("dropping cached tool outputs"));
            }
            GovAction::CompactEarly => {
                summary.shrink_context = true;
                summary
                    .notes
                    .push(String::from("triggering early compaction"));
            }
            GovAction::LowerBatch => {
                summary.notes.push(String::from("lowering batch size"));
            }
            GovAction::QuantizeKv(kv) => {
                relaunch_kv = Some(*kv);
                summary
                    .notes
                    .push(format!("planning KV quantization to {}", kv.as_str()));
            }
            GovAction::ReduceCtxNextLoad(ctx) => {
                relaunch_ctx = Some(*ctx);
                summary
                    .notes
                    .push(format!("planning context reduction to {ctx}"));
            }
            GovAction::PauseIndexing => {
                summary.pause_indexing = true;
                summary
                    .notes
                    .push(String::from("pausing background indexing"));
            }
            GovAction::Hibernate => {
                summary.hibernate = true;
                summary.notes.push(String::from(
                    "hibernating local engine (saving snapshot + unloading)",
                ));
            }
            GovAction::Wake => {
                summary.wake = true;
                summary
                    .notes
                    .push(String::from("waking local engine after RAM recovery"));
            }
            GovAction::CloudFallback => {
                summary.cloud_fallback = true;
                summary
                    .notes
                    .push(String::from("requesting cloud fallback"));
            }
            GovAction::CheckpointAndPause => {
                summary.checkpoint_and_pause = true;
                summary.notes.push(String::from(
                    "checkpointing and pausing; free RAM then resume with `kodai session resume`",
                ));
            }
        }
    }

    if relaunch_kv.is_some() || relaunch_ctx.is_some() {
        summary.relaunch = Some(RelaunchPlan {
            save_snapshot: true,
            kv_type: relaunch_kv,
            ctx_size: relaunch_ctx,
            restore_if_compatible: true,
        });
    }
    summary
}

/// Dispatch `actions` through a concrete [`GovernorExecutor`].
pub fn dispatch_actions(actions: &[GovAction], exec: &mut dyn GovernorExecutor) {
    let summary = plan_actions(actions);
    for a in actions {
        match a {
            GovAction::ShrinkRetrieval => exec.shrink_retrieval(),
            GovAction::DropToolCache => exec.drop_tool_cache(),
            GovAction::CompactEarly => exec.compact_early(),
            GovAction::LowerBatch => exec.lower_batch(),
            GovAction::PauseIndexing => exec.pause_indexing(),
            GovAction::Hibernate => exec.hibernate(),
            GovAction::Wake => exec.wake(),
            GovAction::CloudFallback => exec.cloud_fallback(),
            GovAction::CheckpointAndPause => exec.checkpoint_and_pause(),
            GovAction::QuantizeKv(_) | GovAction::ReduceCtxNextLoad(_) => {}
        }
    }
    if let Some(plan) = summary.relaunch {
        exec.schedule_relaunch(plan);
    }
}
