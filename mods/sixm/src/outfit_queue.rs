// Portions ported from GotTwoApples (https://github.com/TideOPL/GotTwoApples), mp/src/sync/players/looks.rs and crates/gottwoapples-game/src/ped/looks.rs, by TideOPL and contributors, GPL-3.0-or-later.
//! Bounded, non-blocking per-ped MetaPed item apply queue.
//!
//! The game's MetaPed apply core rejects requests when `>= 24` are pending on
//! one ped or `>= 256` globally. [`MetaPedItemQueue`] paces `PUT_ON` calls
//! strictly below those limits (`20` per ped, `128` globally), commits at most
//! one item per tick, and enforces a `4`-tick cooldown between consecutive
//! commits on the same ped.

use std::collections::{HashMap, VecDeque};

use larp_mod_api::Guid;

/// Maximum equipped removable clothing items captured/applied per ped.
pub(crate) const MAX_LOOKS_ITEMS: usize = 48;

/// Strict per-ped cap on queued MetaPed item requests (engine limit is 24).
pub(crate) const MAX_PENDING_PER_PED: usize = 20;

/// Strict global cap on queued MetaPed item requests across all puppets (engine limit is 256).
pub(crate) const MAX_PENDING_GLOBAL: usize = 128;

/// Minimum tick gap between consecutive `PUT_ON` commits on the same ped.
pub(crate) const APPLY_COOLDOWN_TICKS: u64 = 4;

/// Result of calling [`MetaPedItemQueue::enqueue`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EnqueueResult {
    Queued,
    Duplicate,
    PedLimitReached,
    GlobalLimitReached,
    Invalid,
}

/// Outcome of one dequeued item in [`MetaPedItemQueue::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApplyOutcome {
    Applied,
    Rejected,
    PedGone,
    LocalPlayerBlocked,
}

/// Completed item step returned by [`MetaPedItemQueue::step`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ApplyStep {
    pub(crate) ped: Guid,
    pub(crate) item: u32,
    pub(crate) outcome: ApplyOutcome,
}

/// Game-thread operations abstracted so [`MetaPedItemQueue`] is unit-tested
/// headlessly without a live game.
pub(crate) trait MetaPedOps {
    /// Returns `true` if `ped` is the local player's ped (must never be dressed here).
    fn is_local_player(&mut self, ped: Guid) -> bool;
    /// Returns `true` if `ped` still exists in the world.
    fn is_ped_live(&mut self, ped: Guid) -> bool;
    /// Submits `(item, keyed)` onto `ped` via the title's `PUT_ON` path.
    fn put_on(&mut self, ped: Guid, item: u32, keyed: Option<(u32, u32)>) -> bool;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QueuedItem {
    ped: Guid,
    item: u32,
    keyed: Option<(u32, u32)>,
}

/// Non-blocking per-ped MetaPed clothing apply queue.
#[derive(Debug)]
pub(crate) struct MetaPedItemQueue {
    entries: VecDeque<QueuedItem>,
    ped_cooldown_until: HashMap<Guid, u64>,
    max_per_ped: usize,
    max_global: usize,
    cooldown_ticks: u64,
}

impl Default for MetaPedItemQueue {
    fn default() -> Self {
        Self::new(
            MAX_PENDING_PER_PED,
            MAX_PENDING_GLOBAL,
            APPLY_COOLDOWN_TICKS,
        )
    }
}

impl MetaPedItemQueue {
    /// Creates a queue with explicit caps clamped strictly below engine limits (`< 24` / `< 256`).
    pub(crate) fn new(max_per_ped: usize, max_global: usize, cooldown_ticks: u64) -> Self {
        Self {
            entries: VecDeque::new(),
            ped_cooldown_until: HashMap::new(),
            max_per_ped: max_per_ped.clamp(1, 23),
            max_global: max_global.clamp(1, 255),
            cooldown_ticks,
        }
    }

    /// Configured per-ped pending limit (guaranteed `< 24`).
    #[inline]
    pub(crate) const fn max_per_ped(&self) -> usize {
        self.max_per_ped
    }

    /// Configured global pending limit (guaranteed `< 256`).
    #[inline]
    pub(crate) const fn max_global(&self) -> usize {
        self.max_global
    }

    /// Configured minimum ticks between commits on the same ped.
    #[inline]
    pub(crate) const fn cooldown_ticks(&self) -> u64 {
        self.cooldown_ticks
    }

    /// Total queued items across all peds.
    #[inline]
    pub(crate) fn total_pending(&self) -> usize {
        self.entries.len()
    }

    /// Pending items currently targeting `ped`.
    pub(crate) fn pending_for_ped(&self, ped: Guid) -> usize {
        self.entries.iter().filter(|e| e.ped == ped).count()
    }

    /// Returns `true` if `ped` has any queued items waiting.
    #[inline]
    pub(crate) fn has_pending_for(&self, ped: Guid) -> bool {
        self.entries.iter().any(|e| e.ped == ped)
    }

    /// Returns `true` when there is no queued work.
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Enqueues `(item, keyed)` for `ped`, enforcing deduplication and per-ped/global caps.
    pub(crate) fn enqueue(
        &mut self,
        ped: Guid,
        item: u32,
        keyed: Option<(u32, u32)>,
    ) -> EnqueueResult {
        if ped == Guid::NONE || item == 0 {
            return EnqueueResult::Invalid;
        }
        if self
            .entries
            .iter()
            .any(|e| e.ped == ped && e.item == item && e.keyed == keyed)
        {
            return EnqueueResult::Duplicate;
        }
        if self.pending_for_ped(ped) >= self.max_per_ped {
            return EnqueueResult::PedLimitReached;
        }
        if self.total_pending() >= self.max_global {
            return EnqueueResult::GlobalLimitReached;
        }
        self.entries.push_back(QueuedItem { ped, item, keyed });
        EnqueueResult::Queued
    }

    /// Cancels all pending items and cooldown state for `ped` (called on retire or model swap).
    pub(crate) fn cancel_ped(&mut self, ped: Guid) {
        self.entries.retain(|e| e.ped != ped);
        self.ped_cooldown_until.remove(&ped);
    }

    /// Clears all queued state (disconnect / session reset).
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.ped_cooldown_until.clear();
    }

    /// Advances the queue by at most one non-blocking apply step on `tick`.
    pub(crate) fn step(&mut self, tick: u64, ops: &mut impl MetaPedOps) -> Option<ApplyStep> {
        // Prune expired cooldown entries that no longer have queued work.
        self.ped_cooldown_until
            .retain(|&ped, &mut until| tick < until || self.entries.iter().any(|e| e.ped == ped));

        let ready_idx = self.entries.iter().position(|e| {
            let until = self.ped_cooldown_until.get(&e.ped).copied().unwrap_or(0);
            tick >= until
        })?;
        let item = self.entries.remove(ready_idx)?;

        if ops.is_local_player(item.ped) {
            self.cancel_ped(item.ped);
            return Some(ApplyStep {
                ped: item.ped,
                item: item.item,
                outcome: ApplyOutcome::LocalPlayerBlocked,
            });
        }
        if !ops.is_ped_live(item.ped) {
            self.cancel_ped(item.ped);
            return Some(ApplyStep {
                ped: item.ped,
                item: item.item,
                outcome: ApplyOutcome::PedGone,
            });
        }
        if ops.put_on(item.ped, item.item, item.keyed) {
            self.ped_cooldown_until
                .insert(item.ped, tick.saturating_add(self.cooldown_ticks));
            Some(ApplyStep {
                ped: item.ped,
                item: item.item,
                outcome: ApplyOutcome::Applied,
            })
        } else {
            Some(ApplyStep {
                ped: item.ped,
                item: item.item,
                outcome: ApplyOutcome::Rejected,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guid(n: u64) -> Guid {
        Guid { low: 1, high: n }
    }

    struct FakeOps {
        local: Guid,
        live: Vec<Guid>,
        refuse: Vec<u32>,
        applied: Vec<(Guid, u32, Option<(u32, u32)>)>,
    }

    impl FakeOps {
        fn new(live: &[Guid]) -> Self {
            Self {
                local: guid(999),
                live: live.to_vec(),
                refuse: Vec::new(),
                applied: Vec::new(),
            }
        }
    }

    impl MetaPedOps for FakeOps {
        fn is_local_player(&mut self, ped: Guid) -> bool {
            ped == self.local
        }
        fn is_ped_live(&mut self, ped: Guid) -> bool {
            self.live.contains(&ped)
        }
        fn put_on(&mut self, ped: Guid, item: u32, keyed: Option<(u32, u32)>) -> bool {
            if self.refuse.contains(&item) {
                return false;
            }
            self.applied.push((ped, item, keyed));
            true
        }
    }

    #[test]
    fn caps_are_clamped_strictly_below_engine_limits() {
        let default_q = MetaPedItemQueue::default();
        assert_eq!(MAX_LOOKS_ITEMS, 48);
        assert_eq!(default_q.max_per_ped(), 20);
        assert_eq!(default_q.max_global(), 128);
        assert_eq!(default_q.cooldown_ticks(), 4);
        assert!(default_q.max_per_ped() < 24);
        assert!(default_q.max_global() < 256);

        let clamped = MetaPedItemQueue::new(100, 1000, 4);
        assert_eq!(clamped.max_per_ped(), 23);
        assert_eq!(clamped.max_global(), 255);

        let floor = MetaPedItemQueue::new(0, 0, 0);
        assert_eq!(floor.max_per_ped(), 1);
        assert_eq!(floor.max_global(), 1);
    }

    #[test]
    fn enforces_per_ped_and_global_limits_and_deduplicates() {
        let mut q = MetaPedItemQueue::default();
        let ped_a = guid(1);
        let ped_b = guid(2);

        assert_eq!(q.enqueue(Guid::NONE, 1, None), EnqueueResult::Invalid);
        assert_eq!(q.enqueue(ped_a, 0, None), EnqueueResult::Invalid);
        assert_eq!(q.enqueue(ped_a, 100, None), EnqueueResult::Queued);
        assert_eq!(q.enqueue(ped_a, 100, None), EnqueueResult::Duplicate);
        // Same item with a different explicit variant is distinct.
        assert_eq!(
            q.enqueue(ped_a, 100, Some((1, 0x55))),
            EnqueueResult::Queued
        );

        // Fill ped_a to 20 (already has 2).
        for i in 2..MAX_PENDING_PER_PED {
            assert_eq!(
                q.enqueue(ped_a, 100 + i as u32, None),
                EnqueueResult::Queued
            );
        }
        assert_eq!(q.pending_for_ped(ped_a), MAX_PENDING_PER_PED);
        assert_eq!(q.enqueue(ped_a, 999, None), EnqueueResult::PedLimitReached);
        // Another ped can still enqueue independently.
        assert_eq!(q.enqueue(ped_b, 500, None), EnqueueResult::Queued);

        // Global cap of 128 across 7 peds (6 * 20 + 8 = 128).
        let mut global = MetaPedItemQueue::default();
        for p in 1..=6u64 {
            for i in 1..=MAX_PENDING_PER_PED as u32 {
                assert_eq!(global.enqueue(guid(p), i, None), EnqueueResult::Queued);
            }
        }
        for i in 1..=8u32 {
            assert_eq!(global.enqueue(guid(7), i, None), EnqueueResult::Queued);
        }
        assert_eq!(global.total_pending(), MAX_PENDING_GLOBAL);
        assert_eq!(
            global.enqueue(guid(7), 9, None),
            EnqueueResult::GlobalLimitReached
        );
        assert_eq!(
            global.enqueue(guid(8), 1, None),
            EnqueueResult::GlobalLimitReached
        );
    }

    #[test]
    fn paces_commits_with_four_tick_cooldown_and_interleaves_other_peds() {
        let ped_a = guid(10);
        let ped_b = guid(20);
        let mut ops = FakeOps::new(&[ped_a, ped_b]);
        let mut q = MetaPedItemQueue::default();

        assert_eq!(q.enqueue(ped_a, 0x11, None), EnqueueResult::Queued);
        assert_eq!(
            q.enqueue(ped_a, 0x12, Some((0, 0x99))),
            EnqueueResult::Queued
        );
        assert_eq!(q.enqueue(ped_b, 0x21, None), EnqueueResult::Queued);

        // Tick 1: ped_a commits 0x11, enters 4-tick cooldown until tick 5.
        assert_eq!(
            q.step(1, &mut ops),
            Some(ApplyStep {
                ped: ped_a,
                item: 0x11,
                outcome: ApplyOutcome::Applied
            })
        );
        // Tick 2: ped_a is on cooldown, so ped_b interleaves immediately.
        assert_eq!(
            q.step(2, &mut ops),
            Some(ApplyStep {
                ped: ped_b,
                item: 0x21,
                outcome: ApplyOutcome::Applied
            })
        );
        // Ticks 3 and 4: ped_a is still on cooldown.
        assert_eq!(q.step(3, &mut ops), None);
        assert_eq!(q.step(4, &mut ops), None);
        // Tick 5: cooldown elapsed -> ped_a commits 0x12.
        assert_eq!(
            q.step(5, &mut ops),
            Some(ApplyStep {
                ped: ped_a,
                item: 0x12,
                outcome: ApplyOutcome::Applied
            })
        );
        assert!(q.is_empty());
        assert_eq!(
            ops.applied,
            vec![
                (ped_a, 0x11, None),
                (ped_b, 0x21, None),
                (ped_a, 0x12, Some((0, 0x99)))
            ]
        );
    }

    #[test]
    fn blocks_local_player_cancels_gone_ped_and_handles_rejections() {
        let ped_a = guid(30);
        let gone = guid(40);
        let mut ops = FakeOps::new(&[ped_a]);
        ops.live.push(ops.local);
        ops.refuse.push(0xdead);
        let mut q = MetaPedItemQueue::default();

        // Local player is blocked and drained without calling put_on.
        assert_eq!(q.enqueue(ops.local, 1, None), EnqueueResult::Queued);
        assert_eq!(q.enqueue(ops.local, 2, None), EnqueueResult::Queued);
        assert_eq!(
            q.step(1, &mut ops),
            Some(ApplyStep {
                ped: ops.local,
                item: 1,
                outcome: ApplyOutcome::LocalPlayerBlocked
            })
        );
        assert!(!q.has_pending_for(ops.local));
        assert!(ops.applied.is_empty());

        // Gone ped returns PedGone and clears its remaining queued entries.
        assert_eq!(q.enqueue(gone, 10, None), EnqueueResult::Queued);
        assert_eq!(q.enqueue(gone, 11, None), EnqueueResult::Queued);
        assert_eq!(
            q.step(2, &mut ops),
            Some(ApplyStep {
                ped: gone,
                item: 10,
                outcome: ApplyOutcome::PedGone
            })
        );
        assert!(!q.has_pending_for(gone));

        // Rejected item does not impose a cooldown on the next item.
        assert_eq!(q.enqueue(ped_a, 0xdead, None), EnqueueResult::Queued);
        assert_eq!(q.enqueue(ped_a, 0xbeef, None), EnqueueResult::Queued);
        assert_eq!(
            q.step(3, &mut ops),
            Some(ApplyStep {
                ped: ped_a,
                item: 0xdead,
                outcome: ApplyOutcome::Rejected
            })
        );
        assert_eq!(
            q.step(4, &mut ops),
            Some(ApplyStep {
                ped: ped_a,
                item: 0xbeef,
                outcome: ApplyOutcome::Applied
            })
        );

        // cancel_ped clears pending work and cooldown.
        assert_eq!(q.enqueue(ped_a, 0xfeed, None), EnqueueResult::Queued);
        q.cancel_ped(ped_a);
        assert!(q.is_empty());
        assert_eq!(q.enqueue(ped_a, 0xfeed, None), EnqueueResult::Queued);
        assert_eq!(
            q.step(5, &mut ops),
            Some(ApplyStep {
                ped: ped_a,
                item: 0xfeed,
                outcome: ApplyOutcome::Applied
            })
        );
    }

    #[test]
    fn forty_eight_item_wardrobe_drains_across_bounded_batches() {
        let ped = guid(77);
        let mut ops = FakeOps::new(&[ped]);
        let mut q = MetaPedItemQueue::default();
        let wardrobe: Vec<u32> = (1..=MAX_LOOKS_ITEMS as u32).collect();

        let mut next_idx = 0usize;
        let mut tick = 1u64;
        while next_idx < wardrobe.len() || !q.is_empty() {
            while next_idx < wardrobe.len() {
                match q.enqueue(ped, wardrobe[next_idx], None) {
                    EnqueueResult::Queued => next_idx += 1,
                    EnqueueResult::PedLimitReached => break,
                    other => panic!("unexpected enqueue result: {other:?}"),
                }
            }
            assert!(q.pending_for_ped(ped) <= MAX_PENDING_PER_PED);
            q.step(tick, &mut ops);
            tick += 1;
        }
        assert_eq!(ops.applied.len(), MAX_LOOKS_ITEMS);
        let applied_ids: Vec<u32> = ops.applied.iter().map(|(_, id, _)| *id).collect();
        assert_eq!(applied_ids, wardrobe);
    }
}
