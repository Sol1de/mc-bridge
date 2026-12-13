use crate::{
    BridgeError, Result, Rotation, Session, Subscription, Vec3,
    runtime::hooks::registry::{Callback, HookTarget, InterceptKind},
};

/// Packet hook categories exposed by [`Session::subscribe_packets`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PacketKind {
    EntityMotion,
    EntityPosition,
    MovePlayer,
}

impl PacketKind {
    pub(crate) const fn index(self) -> usize {
        match self {
            Self::EntityMotion => 0,
            Self::EntityPosition => 1,
            Self::MovePlayer => 2,
        }
    }
}

/// Decoded packet payload passed to a [`Session::subscribe_packets`] callback.
#[derive(Debug, Clone, PartialEq)]
pub enum PacketEvent {
    EntityMotion {
        entity_id: i32,
        velocity: Vec3,
    },
    EntityPosition {
        entity_id: i32,
        position: Vec3,
        rotation: Rotation,
        on_ground: bool,
        teleport: bool,
    },
    MovePlayer {
        position: Option<Vec3>,
        rotation: Option<Rotation>,
        on_ground: bool,
    },
}

/// Action returned by a packet subscription callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketDecision {
    Pass,
    Drop,
    Hold,
}

impl Session {
    /// Subscribes to incoming/outgoing packet events for the given [`PacketKind`]s.
    pub fn subscribe_packets(
        &self,
        kinds: &[PacketKind],
        cb: impl FnMut(&mut PacketEvent) -> PacketDecision + Send + 'static,
    ) -> Result<Subscription> {
        if kinds.is_empty() {
            return Err(BridgeError::InvalidArgument {
                argument: "kinds",
                reason: "must specify at least one packet kind",
            });
        }
        let mut unique_kinds = Vec::with_capacity(kinds.len());
        for &kind in kinds {
            if !unique_kinds.contains(&kind) {
                unique_kinds.push(kind);
            }
        }
        let Some(members) = self.members_arc() else {
            return Err(BridgeError::Disconnected);
        };
        let mut targets = Vec::new();
        for &kind in &unique_kinds {
            match kind {
                // 1.8.9 and older map no velocity or position getters on these packets.
                PacketKind::EntityMotion => {
                    if !members
                        .is_symbol_in_version("minecraft.set_entity_motion_packet.get_movement")
                    {
                        members.require_method("minecraft.set_entity_motion_packet.get_xa")?;
                    }
                    targets.push(HookTarget::Intercept(InterceptKind::EntityMotion));
                }
                PacketKind::EntityPosition => {
                    members.require_method("minecraft.move_entity_packet.get_xa")?;
                    targets.push(HookTarget::Intercept(InterceptKind::TeleportEntity));
                    targets.push(HookTarget::Intercept(InterceptKind::MoveEntity));
                    if members.is_symbol_in_version(InterceptKind::EntityPositionSync.symbol()) {
                        targets.push(HookTarget::Intercept(InterceptKind::EntityPositionSync));
                    }
                }
                PacketKind::MovePlayer => {
                    targets.push(HookTarget::Intercept(InterceptKind::MovePlayerSend));
                }
            }
        }
        self.subscribe_packet_targets(targets, unique_kinds, Callback::Packet(Box::new(cb)))
    }

    /// Delivers all held packets of `kind` in arrival order on the game thread.
    pub fn release_held(&self, kind: PacketKind) -> Result<()> {
        let _admit = self.admit()?;
        let Some(members) = self.members_arc() else {
            return Err(BridgeError::Disconnected);
        };
        self.packets
            .deliver_held_arc(&self.dispatcher, &self.backend, members, Some(kind), false)
    }
}
