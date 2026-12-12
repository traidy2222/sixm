// Portions ported from GotTwoApples (https://github.com/TideOPL/GotTwoApples), mp/src/sync/players/looks.rs and crates/gottwoapples-game/src/ped/looks.rs, by TideOPL and contributors, GPL-3.0-or-later.
//! Pre-streaming and single-frame swap state machine for remote player model
//! changes, plus a bounded cache of invalid model hashes.

use std::collections::{HashSet, VecDeque};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use larp_mod_api::Mod;

use crate::world;

/// Maximum time to wait for a replacement ped model to finish streaming.
pub(crate) const MODEL_SWAP_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum invalid model hashes remembered by a [`BadModelCache`].
const BAD_MODEL_CAP: usize = 256;

/// Result of polling a target ped model for streaming readiness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelPoll {
    /// Model is resident in memory and ready to spawn.
    Ready,
    /// Model is valid and still streaming asynchronously.
    Loading,
    /// Model hash is not valid in this game build.
    InvalidModel,
}

/// Decision returned by [`ModelSwapTracker::evaluate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelSwapAction {
    /// Current copy already matches the desired model (or target is 0 / previously failed).
    KeepCurrent,
    /// Caller should poll/request `target_model` asynchronously.
    NeedPoll(u64),
    /// New model is still streaming; keep the existing copy alive and visible.
    Streaming,
    /// New model is loaded and ready — begin or complete the replacement swap.
    SwapNow { from_model: u64, to_model: u64 },
    /// New model is invalid or timed out — stay on the current copy and log once.
    Failed {
        target_model: u64,
        reason: &'static str,
    },
}

/// Bounded FIFO cache of model hashes known to fail `IS_MODEL_VALID`.
#[derive(Clone, Debug)]
pub(crate) struct BadModelCache {
    cap: usize,
    set: HashSet<u64>,
    order: VecDeque<u64>,
}

impl Default for BadModelCache {
    fn default() -> Self {
        Self::new(BAD_MODEL_CAP)
    }
}

impl BadModelCache {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            set: HashSet::new(),
            order: VecDeque::new(),
        }
    }

    pub(crate) fn contains(&self, model: u64) -> bool {
        model != 0 && self.set.contains(&model)
    }

    pub(crate) fn insert(&mut self, model: u64) -> bool {
        if model == 0 || self.set.contains(&model) {
            return false;
        }
        while self.order.len() >= self.cap {
            if let Some(oldest) = self.order.pop_front() {
                self.set.remove(&oldest);
            }
        }
        self.set.insert(model);
        self.order.push_back(model);
        true
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.set.len()
    }
}

static BAD_MODELS: LazyLock<Mutex<BadModelCache>> =
    LazyLock::new(|| Mutex::new(BadModelCache::default()));

/// Cached `IS_MODEL_VALID`: known bad hashes return `false` without another native call.
pub(crate) fn model_valid_cached(m: &Mod, model: u64) -> bool {
    if model == 0 {
        return false;
    }
    if BAD_MODELS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .contains(model)
    {
        return false;
    }
    if world::model_valid(m, model) {
        return true;
    }
    BAD_MODELS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(model);
    false
}

/// Polls or requests `model`, caching invalid hashes so they are not re-queried.
pub(crate) fn poll_model(m: &Mod, model: u64) -> ModelPoll {
    if !model_valid_cached(m, model) {
        return ModelPoll::InvalidModel;
    }
    if world::load_model(m, model) {
        ModelPoll::Ready
    } else {
        ModelPoll::Loading
    }
}

/// Tracks pre-streaming for a mid-session model change on a live remote player copy.
#[derive(Clone, Debug, Default)]
pub(crate) struct ModelSwapTracker {
    pending: Option<(u64, Instant)>,
    failed_model: Option<u64>,
    bad_hashes: BadModelCache,
}

impl ModelSwapTracker {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Resets transient swap progress while keeping known-invalid hashes cached.
    pub(crate) fn reset(&mut self) {
        self.pending = None;
        self.failed_model = None;
    }

    pub(crate) fn is_bad_hash(&self, model: u64) -> bool {
        self.bad_hashes.contains(model)
    }

    /// Evaluates whether a live copy with `current_model` should pre-stream or swap
    /// to `desired_model`.
    ///
    /// Pass `poll = None` to ask whether a model poll is needed; if
    /// [`ModelSwapAction::NeedPoll`] is returned, poll the model and call `evaluate`
    /// again with `Some(poll_result)`.
    pub(crate) fn evaluate(
        &mut self,
        current_model: u64,
        desired_model: u64,
        poll: Option<ModelPoll>,
        now: Instant,
    ) -> ModelSwapAction {
        if desired_model == 0 || desired_model == current_model {
            self.pending = None;
            self.failed_model = None;
            return ModelSwapAction::KeepCurrent;
        }
        if self.failed_model == Some(desired_model) || self.bad_hashes.contains(desired_model) {
            self.pending = None;
            return ModelSwapAction::KeepCurrent;
        }
        let requested_at = match self.pending {
            Some((m, t)) if m == desired_model => t,
            _ => {
                self.pending = Some((desired_model, now));
                now
            }
        };
        match poll {
            None => ModelSwapAction::NeedPoll(desired_model),
            Some(ModelPoll::Ready) => {
                self.pending = None;
                self.failed_model = None;
                ModelSwapAction::SwapNow {
                    from_model: current_model,
                    to_model: desired_model,
                }
            }
            Some(ModelPoll::InvalidModel) => {
                self.pending = None;
                self.failed_model = Some(desired_model);
                self.bad_hashes.insert(desired_model);
                ModelSwapAction::Failed {
                    target_model: desired_model,
                    reason: "invalid model hash",
                }
            }
            Some(ModelPoll::Loading) => {
                if now.saturating_duration_since(requested_at) >= MODEL_SWAP_TIMEOUT {
                    self.pending = None;
                    self.failed_model = Some(desired_model);
                    ModelSwapAction::Failed {
                        target_model: desired_model,
                        reason: "model stream timed out",
                    }
                } else {
                    ModelSwapAction::Streaming
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prestreams_without_retiring_then_swaps_once_ready() {
        let mut tracker = ModelSwapTracker::new();
        let t0 = Instant::now();
        let model_a = 0x6b13_b6b4_3f95_9856u64;
        let model_b = 0xfbf1_dae4_1545_b75du64;

        // Same model or zero stays on current copy.
        assert_eq!(
            tracker.evaluate(model_a, model_a, None, t0),
            ModelSwapAction::KeepCurrent
        );
        assert_eq!(
            tracker.evaluate(model_a, 0, None, t0),
            ModelSwapAction::KeepCurrent
        );

        // Switching to model_b requests a poll and streams while keeping model_a alive.
        assert_eq!(
            tracker.evaluate(model_a, model_b, None, t0),
            ModelSwapAction::NeedPoll(model_b)
        );
        assert_eq!(
            tracker.evaluate(
                model_a,
                model_b,
                Some(ModelPoll::Loading),
                t0 + Duration::from_millis(50)
            ),
            ModelSwapAction::Streaming
        );
        assert_eq!(
            tracker.evaluate(model_a, model_b, None, t0 + Duration::from_secs(5)),
            ModelSwapAction::NeedPoll(model_b)
        );
        assert_eq!(
            tracker.evaluate(
                model_a,
                model_b,
                Some(ModelPoll::Loading),
                t0 + Duration::from_secs(5)
            ),
            ModelSwapAction::Streaming
        );

        // Ready triggers single-frame swap.
        assert_eq!(
            tracker.evaluate(
                model_a,
                model_b,
                Some(ModelPoll::Ready),
                t0 + Duration::from_secs(6)
            ),
            ModelSwapAction::SwapNow {
                from_model: model_a,
                to_model: model_b
            }
        );
    }

    #[test]
    fn stream_timeout_fails_once_and_recovers_when_desired_model_changes() {
        let mut tracker = ModelSwapTracker::new();
        let t0 = Instant::now();
        let model_a = 0x1111u64;
        let model_b = 0x2222u64;

        assert_eq!(
            tracker.evaluate(model_a, model_b, None, t0),
            ModelSwapAction::NeedPoll(model_b)
        );
        assert_eq!(
            tracker.evaluate(
                model_a,
                model_b,
                Some(ModelPoll::Loading),
                t0 + MODEL_SWAP_TIMEOUT - Duration::from_millis(1)
            ),
            ModelSwapAction::Streaming
        );
        assert_eq!(
            tracker.evaluate(
                model_a,
                model_b,
                Some(ModelPoll::Loading),
                t0 + MODEL_SWAP_TIMEOUT
            ),
            ModelSwapAction::Failed {
                target_model: model_b,
                reason: "model stream timed out"
            }
        );
        // Does not keep polling the timed-out target while desired stays the same.
        assert_eq!(
            tracker.evaluate(
                model_a,
                model_b,
                None,
                t0 + MODEL_SWAP_TIMEOUT + Duration::from_secs(1)
            ),
            ModelSwapAction::KeepCurrent
        );
        // Transient timeout is NOT cached as permanently invalid: returning to A and retrying B works.
        assert!(!tracker.is_bad_hash(model_b));
        assert_eq!(
            tracker.evaluate(model_a, model_a, None, t0 + Duration::from_secs(12)),
            ModelSwapAction::KeepCurrent
        );
        assert_eq!(
            tracker.evaluate(model_a, model_b, None, t0 + Duration::from_secs(13)),
            ModelSwapAction::NeedPoll(model_b)
        );
    }

    #[test]
    fn invalid_model_hash_is_cached_and_never_polled_again() {
        let mut tracker = ModelSwapTracker::new();
        let t0 = Instant::now();
        let model_a = 0x1111u64;
        let model_b = 0x2222u64;
        let bad = 0xbad0_0001u64;

        assert_eq!(
            tracker.evaluate(model_a, bad, None, t0),
            ModelSwapAction::NeedPoll(bad)
        );
        assert_eq!(
            tracker.evaluate(model_a, bad, Some(ModelPoll::InvalidModel), t0),
            ModelSwapAction::Failed {
                target_model: bad,
                reason: "invalid model hash"
            }
        );
        assert!(tracker.is_bad_hash(bad));
        assert_eq!(
            tracker.evaluate(model_a, bad, None, t0 + Duration::from_secs(1)),
            ModelSwapAction::KeepCurrent
        );

        // Even after switching to another model and resetting, the bad hash stays cached.
        assert_eq!(
            tracker.evaluate(
                model_a,
                model_b,
                Some(ModelPoll::Ready),
                t0 + Duration::from_secs(2)
            ),
            ModelSwapAction::SwapNow {
                from_model: model_a,
                to_model: model_b
            }
        );
        tracker.reset();
        assert_eq!(
            tracker.evaluate(model_b, bad, None, t0 + Duration::from_secs(3)),
            ModelSwapAction::KeepCurrent
        );
    }

    #[test]
    fn switching_target_mid_stream_resets_timeout_window() {
        let mut tracker = ModelSwapTracker::new();
        let t0 = Instant::now();
        let model_a = 0x10u64;
        let model_b = 0x20u64;
        let model_c = 0x30u64;

        assert_eq!(
            tracker.evaluate(model_a, model_b, Some(ModelPoll::Loading), t0),
            ModelSwapAction::Streaming
        );
        let t_switch = t0 + MODEL_SWAP_TIMEOUT - Duration::from_secs(1);
        assert_eq!(
            tracker.evaluate(model_a, model_c, Some(ModelPoll::Loading), t_switch),
            ModelSwapAction::Streaming
        );
        // Past model_b's original deadline, model_c is still within its own window.
        assert_eq!(
            tracker.evaluate(
                model_a,
                model_c,
                Some(ModelPoll::Loading),
                t0 + MODEL_SWAP_TIMEOUT + Duration::from_secs(2)
            ),
            ModelSwapAction::Streaming
        );
        assert_eq!(
            tracker.evaluate(
                model_a,
                model_c,
                Some(ModelPoll::Loading),
                t_switch + MODEL_SWAP_TIMEOUT
            ),
            ModelSwapAction::Failed {
                target_model: model_c,
                reason: "model stream timed out"
            }
        );
    }

    #[test]
    fn bad_model_cache_is_bounded_and_evicts_oldest() {
        let mut cache = BadModelCache::new(3);
        assert!(!cache.insert(0));
        assert!(cache.insert(1));
        assert!(!cache.insert(1));
        assert!(cache.insert(2));
        assert!(cache.insert(3));
        assert_eq!(cache.len(), 3);
        assert!(cache.insert(4));
        assert_eq!(cache.len(), 3);
        assert!(!cache.contains(1));
        assert!(cache.contains(2) && cache.contains(3) && cache.contains(4));
    }
}
