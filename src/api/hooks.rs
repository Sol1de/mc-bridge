use crate::{
    BridgeError, PacketKind, Result, Session,
    runtime::{
        hooks::registry::{Callback, HookTarget, ObserveKind, SubEntry},
        packets::state::SessionPackets,
    },
};
use std::sync::{Arc, Weak};

/// Tick notification emitted at the normal end of `Minecraft.tick()`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameTick {
    pub index: u64,
}

/// Frame notification emitted at the normal return of `GameRenderer.pick(float)` during rendering
/// (`pick(1.0F)` calls originating from `Minecraft.tick()` are ignored).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub partial_tick: f32,
}

/// Handle for an active hook subscription. Dropping it unsubscribes on a best-effort basis.
#[derive(Debug)]
pub struct Subscription {
    entry: Arc<SubEntry>,
}

impl Subscription {
    pub(crate) fn new(entry: Arc<SubEntry>) -> Self {
        Self { entry }
    }

    /// Stops delivering callbacks, waits for any in-flight callback on another thread to finish,
    /// releases any held packets whose kinds no longer have active subscribers, and restores
    /// hooked methods when no subscribers remain. Idempotent and retryable.
    pub fn unsubscribe(&self) -> Result<()> {
        self.entry.unsubscribe()
    }

    /// Returns `true` while this subscription is active and can still deliver callbacks.
    pub fn is_active(&self) -> bool {
        self.entry.is_active()
    }

    /// Pops the oldest error recorded by this subscription (for example a callback panic).
    pub fn take_error(&self) -> Option<BridgeError> {
        self.entry.take_error()
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let _ = self.unsubscribe();
    }
}

impl Session {
    /// Subscribes to `LocalPlayer.sendPosition()` entry (after tick movement, before packet send).
    pub fn subscribe_pre_tick(&self, cb: impl FnMut() + Send + 'static) -> Result<Subscription> {
        self.subscribe_targets(
            vec![HookTarget::Observe(ObserveKind::PreTick)],
            Vec::new(),
            None,
            Callback::PreTick(Box::new(cb)),
        )
    }

    /// Subscribes to normal returns of `Minecraft.tick()` (including on the title screen).
    pub fn subscribe_ticks(
        &self,
        cb: impl FnMut(GameTick) + Send + 'static,
    ) -> Result<Subscription> {
        self.subscribe_targets(
            vec![HookTarget::Observe(ObserveKind::Tick)],
            Vec::new(),
            None,
            Callback::Tick {
                next_index: 0,
                cb: Box::new(cb),
            },
        )
    }

    /// Subscribes to normal returns of `GameRenderer.pick(float)` during frame rendering
    /// (ignoring `pick(1.0F)` calls from `Minecraft.tick()`).
    pub fn subscribe_frames(&self, cb: impl FnMut(Frame) + Send + 'static) -> Result<Subscription> {
        self.subscribe_targets(
            vec![
                HookTarget::Observe(ObserveKind::Frame),
                HookTarget::FrameTickGuard,
            ],
            Vec::new(),
            None,
            Callback::Frame(Box::new(cb)),
        )
    }

    pub(crate) fn subscribe_packet_targets(
        &self,
        targets: Vec<HookTarget>,
        packet_kinds: Vec<PacketKind>,
        callback: Callback,
    ) -> Result<Subscription> {
        self.subscribe_targets(
            targets,
            packet_kinds,
            Some(Arc::downgrade(&self.packets)),
            callback,
        )
    }

    fn subscribe_targets(
        &self,
        targets: Vec<HookTarget>,
        packet_kinds: Vec<PacketKind>,
        packets: Option<Weak<SessionPackets>>,
        callback: Callback,
    ) -> Result<Subscription> {
        let entry = self
            .hooks
            .subscribe_targets(self, targets, packet_kinds, packets, callback)?;
        Ok(Subscription::new(entry))
    }
}
