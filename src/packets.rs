use crate::{
    BridgeError, Result, Session,
    dispatch::Dispatcher,
    environment::{jstr, map_local_jni_error, msig},
    hooks::{
        Callback, HookTarget, InterceptKind, SessionHooks, SubEntry, Subscription, bootstrap_class,
    },
    mapped::Mapped,
    members::MemberCache,
    player::{Rotation, Vec3},
    session::Backend,
};
use jvm_link::jni::{
    objects::{JObject, JValue},
    refs::Global,
    signature::{JavaType, Primitive, ReturnType},
    sys,
};
use std::{
    collections::VecDeque,
    mem::ManuallyDrop,
    sync::{Arc, Mutex, Weak},
};

const VOID: ReturnType = ReturnType::Primitive(Primitive::Void);

/// Packet hook categories exposed by [`Session::subscribe_packets`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PacketKind {
    EntityMotion,
    EntityPosition,
    MovePlayer,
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

struct HeldPacket {
    packet_kind: PacketKind,
    intercept_kind: InterceptKind,
    listener: Global<JObject<'static>>,
    packet: Global<JObject<'static>>,
}

struct BypassEntry {
    kind: InterceptKind,
    listener: Global<JObject<'static>>,
    packet: Global<JObject<'static>>,
}

#[derive(Default)]
struct PacketState {
    held: VecDeque<HeldPacket>,
    bypass: Option<BypassEntry>,
}

pub(crate) struct SessionPackets {
    state: Mutex<PacketState>,
    backend: Weak<Backend>,
    members: Weak<MemberCache>,
    dispatcher: Weak<Dispatcher>,
    hooks: Weak<SessionHooks>,
}

impl SessionPackets {
    pub(crate) fn new(
        backend: &Arc<Backend>,
        members: Option<&Arc<MemberCache>>,
        dispatcher: &Arc<Dispatcher>,
        hooks: &Arc<SessionHooks>,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(PacketState::default()),
            backend: Arc::downgrade(backend),
            members: members.map(Arc::downgrade).unwrap_or_default(),
            dispatcher: Arc::downgrade(dispatcher),
            hooks: Arc::downgrade(hooks),
        })
    }

    pub(crate) fn discard_all(&self, backend: &Backend) {
        let has_refs = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            !state.held.is_empty() || state.bypass.is_some()
        };
        if !has_refs {
            return;
        }
        let _ = backend.with_env(|_| {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.held.clear();
            state.bypass = None;
            Ok(())
        });
    }

    fn drain_held(&self, filter: Option<PacketKind>) -> Vec<HeldPacket> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(kind) = filter else {
            return state.held.drain(..).collect();
        };
        let mut matched = Vec::new();
        let mut kept = VecDeque::with_capacity(state.held.len());
        while let Some(item) = state.held.pop_front() {
            if item.packet_kind == kind {
                matched.push(item);
            } else {
                kept.push_back(item);
            }
        }
        state.held = kept;
        matched
    }

    fn deliver_held_arc(
        self: &Arc<Self>,
        dispatcher: &Arc<Dispatcher>,
        backend: &Arc<Backend>,
        members: &Arc<MemberCache>,
        items: Vec<HeldPacket>,
    ) -> Result<()> {
        if items.is_empty() {
            return Ok(());
        }
        let this = self.clone();
        let pending = Arc::new(Mutex::new(items));
        let pending_task = pending.clone();
        let res = dispatcher.run_internal(backend, members, move |env, members, client| {
            let mut game = Mapped { env, members };
            let active_conn = game.call_object(client, "minecraft.client.get_connection")?;
            let mut items =
                std::mem::take(&mut *pending_task.lock().unwrap_or_else(|e| e.into_inner()));
            if active_conn.is_null() {
                drop(items);
                this.purge_stale_held(&mut game, &active_conn)?;
                return Ok(());
            }
            this.purge_stale_held(&mut game, &active_conn)?;
            for item in items.drain(..) {
                let listener_local = game
                    .env
                    .new_local_ref(&item.listener)
                    .map_err(|e| map_local_jni_error(game.env, e))?;
                let same_listener = game.same_object(&active_conn, &listener_local)?;
                game.env.delete_local_ref(listener_local);
                if !same_listener {
                    drop(item);
                    continue;
                }
                let packet_local = game
                    .env
                    .new_local_ref(&item.packet)
                    .map_err(|e| map_local_jni_error(game.env, e))?;
                {
                    let mut state = this.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.bypass = Some(BypassEntry {
                        kind: item.intercept_kind,
                        listener: item.listener,
                        packet: item.packet,
                    });
                }
                let _clear_bypass = ClearBypassGuard(&this);
                let call_res = game.call(
                    &active_conn,
                    item.intercept_kind.symbol(),
                    &[JavaType::Object],
                    VOID,
                    &[JValue::from(&packet_local).as_jni()],
                );
                game.env.delete_local_ref(packet_local);
                call_res?;
            }
            Ok(())
        });
        if res.is_err() {
            let leftover = std::mem::take(&mut *pending.lock().unwrap_or_else(|e| e.into_inner()));
            if !leftover.is_empty() {
                let _ = backend.with_env(|_| {
                    drop(leftover);
                    Ok(())
                });
            }
        }
        res
    }

    fn purge_stale_held(&self, game: &mut Mapped<'_, '_>, active_conn: &JObject<'_>) -> Result<()> {
        let drained: Vec<HeldPacket> = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.held.is_empty() {
                return Ok(());
            }
            state.held.drain(..).collect()
        };
        if active_conn.is_null() {
            drop(drained);
            return Ok(());
        }
        let mut kept = VecDeque::new();
        for item in drained {
            let listener_local = game
                .env
                .new_local_ref(&item.listener)
                .map_err(|e| map_local_jni_error(game.env, e))?;
            let same = game.same_object(active_conn, &listener_local)?;
            game.env.delete_local_ref(listener_local);
            if same {
                kept.push_back(item);
            } else {
                drop(item);
            }
        }
        if !kept.is_empty() {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            for item in state.held.drain(..) {
                kept.push_back(item);
            }
            state.held = kept;
        }
        Ok(())
    }

    fn take_bypass_if_matches(
        &self,
        game: &mut Mapped<'_, '_>,
        kind: InterceptKind,
        receiver: &JObject<'_>,
        packet: &JObject<'_>,
    ) -> Result<bool> {
        let bypass = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            match state.bypass.as_ref() {
                Some(entry) if entry.kind == kind => state.bypass.take(),
                _ => return Ok(false),
            }
        };
        let Some(entry) = bypass else {
            return Ok(false);
        };
        let listener_local = game
            .env
            .new_local_ref(&entry.listener)
            .map_err(|e| map_local_jni_error(game.env, e))?;
        let packet_local = game
            .env
            .new_local_ref(&entry.packet)
            .map_err(|e| map_local_jni_error(game.env, e))?;
        let matches = game.same_object(receiver, &listener_local)?
            && game.same_object(packet, &packet_local)?;
        game.env.delete_local_ref(packet_local);
        game.env.delete_local_ref(listener_local);
        if matches {
            drop(entry);
            Ok(true)
        } else {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).bypass = Some(entry);
            Ok(false)
        }
    }
}

struct ClearBypassGuard<'a>(&'a SessionPackets);

impl Drop for ClearBypassGuard<'_> {
    fn drop(&mut self) {
        self.0
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .bypass = None;
    }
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
                PacketKind::EntityMotion => {
                    targets.push(HookTarget::Intercept(InterceptKind::EntityMotion));
                }
                PacketKind::EntityPosition => {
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
        let items = self.packets.drain_held(Some(kind));
        if items.is_empty() {
            let any_other_held = !self
                .packets
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .held
                .is_empty();
            if any_other_held {
                let packets = self.packets.clone();
                return self.with_game_thread(move |env, members, client| {
                    let mut game = Mapped { env, members };
                    let conn = game.call_object(client, "minecraft.client.get_connection")?;
                    packets.purge_stale_held(&mut game, &conn)
                });
            }
            return Ok(());
        }
        self.packets
            .deliver_held_arc(&self.dispatcher, &self.backend, members, items)
    }
}

pub(crate) fn release_all_on_disconnect(
    packets: &Arc<SessionPackets>,
    dispatcher: &Arc<Dispatcher>,
    backend: &Arc<Backend>,
    members: &Arc<MemberCache>,
) -> Result<()> {
    let items = packets.drain_held(None);
    packets.deliver_held_arc(dispatcher, backend, members, items)
}

pub(crate) fn release_unsubscribed_packets(
    packets: &Arc<SessionPackets>,
    kinds: &[PacketKind],
) -> Result<()> {
    let (Some(dispatcher), Some(backend), Some(members), Some(hooks)) = (
        packets.dispatcher.upgrade(),
        packets.backend.upgrade(),
        packets.members.upgrade(),
        packets.hooks.upgrade(),
    ) else {
        return Ok(());
    };
    for &kind in kinds {
        if hooks.has_active_packet_kind(kind) {
            continue;
        }
        let items = packets.drain_held(Some(kind));
        if !items.is_empty() {
            packets.deliver_held_arc(&dispatcher, &backend, &members, items)?;
        }
    }
    Ok(())
}

pub(crate) extern "system" fn native_intercept(
    _: *mut sys::JNIEnv,
    _: sys::jclass,
    generation: sys::jlong,
    kind_code: sys::jint,
    raw_receiver: sys::jobject,
    raw_packet: sys::jobject,
) -> sys::jint {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(kind) = InterceptKind::from_code(kind_code) else {
            return 0;
        };
        let subs = SubEntry::snapshot_target(generation, HookTarget::Intercept(kind));
        if subs.is_empty() {
            return 0;
        }
        handle_intercept(kind, subs, raw_receiver, raw_packet)
    }));
    outcome.unwrap_or(0)
}

fn handle_intercept(
    kind: InterceptKind,
    subs: Vec<Arc<SubEntry>>,
    raw_receiver: sys::jobject,
    raw_packet: sys::jobject,
) -> sys::jint {
    // Group active admitted subs; currently each session shares one SessionPackets.
    let mut active_subs = Vec::new();
    let mut guards = Vec::new();
    for sub in subs {
        if !sub.is_active() {
            continue;
        }
        let Ok(op_guard) = sub.lifecycle.admit() else {
            continue;
        };
        let (Some(backend), Some(members), Some(packets)) = (
            sub.backend.upgrade(),
            sub.members.upgrade(),
            sub.packets.as_ref().and_then(Weak::upgrade),
        ) else {
            continue;
        };
        guards.push(op_guard);
        active_subs.push((sub, backend, members, packets));
    }
    let Some((_, first_backend, first_members, first_packets)) = active_subs.first().cloned()
    else {
        return 0;
    };

    enum Prep {
        PassThrough,
        Decoded {
            orig_event: PacketEvent,
            move_player_flags: (bool, bool),
        },
    }

    let prep = first_backend.with_env(|env| {
        Ok((|| -> Result<Prep> {
            let receiver = ManuallyDrop::new(unsafe { JObject::from_raw(env, raw_receiver) });
            let packet = ManuallyDrop::new(unsafe { JObject::from_raw(env, raw_packet) });
            if receiver.is_null() || packet.is_null() {
                return Ok(Prep::PassThrough);
            }
            let mut game = Mapped {
                env,
                members: &first_members,
            };
            let client = game.client()?;
            if !game.on_game_thread(&client)? {
                return Ok(Prep::PassThrough);
            }
            let active_conn = game.call_object(&client, "minecraft.client.get_connection")?;
            let mut any_bypass = false;
            for (_, _, _, packets) in &active_subs {
                packets.purge_stale_held(&mut game, &active_conn)?;
                if packets.take_bypass_if_matches(&mut game, kind, &receiver, &packet)? {
                    any_bypass = true;
                }
            }
            if active_conn.is_null() || !game.same_object(&receiver, &active_conn)? || any_bypass {
                return Ok(Prep::PassThrough);
            }
            if kind == InterceptKind::MovePlayerSend
                && !game.is_instance(&packet, "minecraft.move_player_packet")?
            {
                return Ok(Prep::PassThrough);
            }
            let decoded = decode_packet(&mut game, &client, kind, &packet)?;
            Ok(match decoded {
                Some((orig_event, move_player_flags)) => Prep::Decoded {
                    orig_event,
                    move_player_flags,
                },
                None => Prep::PassThrough,
            })
        })())
    });

    let (orig_event, move_player_flags) = match prep {
        Ok(Ok(Prep::Decoded {
            orig_event,
            move_player_flags,
        })) => (orig_event, move_player_flags),
        Ok(Ok(Prep::PassThrough)) => return 0,
        Ok(Err(err)) | Err(err) => {
            for (sub, _, _, _) in &active_subs {
                sub.push_error(err.clone());
            }
            return 0;
        }
    };

    let mut working_event = orig_event.clone();
    let mut final_decision = PacketDecision::Pass;
    let mut hold_packets: Option<Arc<SessionPackets>> = None;
    let mut invalid_mutation = false;

    for (sub, _, _, packets) in &active_subs {
        let Some(_cb_guard) = sub.enter_callback() else {
            continue;
        };
        let before_event = working_event.clone();
        match sub.invoke_packet(&mut working_event) {
            Ok(decision) => {
                if let Err(err) = validate_mutation(&orig_event, &working_event) {
                    sub.push_error(err);
                    working_event = before_event;
                    invalid_mutation = true;
                } else {
                    if decision == PacketDecision::Hold && hold_packets.is_none() {
                        hold_packets = Some(packets.clone());
                    }
                    final_decision = combine_decision(final_decision, decision);
                }
            }
            Err(()) => {
                working_event = before_event;
            }
        }
    }

    if invalid_mutation {
        return 0;
    }

    if final_decision == PacketDecision::Drop {
        return 1;
    }

    let changed = working_event != orig_event;
    if !changed && final_decision == PacketDecision::Pass {
        return 0;
    }

    let apply_res = first_backend.with_env(|env| {
        Ok((|| -> Result<sys::jint> {
            let receiver = ManuallyDrop::new(unsafe { JObject::from_raw(env, raw_receiver) });
            let packet = ManuallyDrop::new(unsafe { JObject::from_raw(env, raw_packet) });
            let mut game = Mapped {
                env,
                members: &first_members,
            };

            let replacement = if changed {
                apply_mutation(
                    &mut game,
                    &packet,
                    &orig_event,
                    &working_event,
                    move_player_flags,
                )?
            } else {
                None
            };

            if final_decision == PacketDecision::Hold {
                let held_packet = replacement.as_ref().unwrap_or(&*packet);
                let listener_global = game
                    .env
                    .new_global_ref(&*receiver)
                    .map_err(|e| map_local_jni_error(game.env, e))?;
                let packet_global = game
                    .env
                    .new_global_ref(held_packet)
                    .map_err(|e| map_local_jni_error(game.env, e))?;
                if let Some(obj) = replacement {
                    game.env.delete_local_ref(obj);
                }
                hold_packets
                    .as_ref()
                    .unwrap_or(&first_packets)
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .held
                    .push_back(HeldPacket {
                        packet_kind: kind.packet_kind(),
                        intercept_kind: kind,
                        listener: listener_global,
                        packet: packet_global,
                    });
                return Ok(1);
            }

            if let Some(new_pkt) = replacement {
                let hooks_cls = bootstrap_class(
                    game.env,
                    c"java/lang/McBridgeHooks",
                    include_bytes!("McBridgeHooks.class"),
                )?;
                let res = game
                    .env
                    .call_static_method(
                        &hooks_cls,
                        jstr(c"setReplacement"),
                        msig("(Ljava/lang/Object;)V").method_signature(),
                        &[(&new_pkt).into()],
                    )
                    .map(|_| 2)
                    .map_err(|e| map_local_jni_error(game.env, e));
                game.env.delete_local_ref(new_pkt);
                game.env.delete_local_ref(hooks_cls);
                return res;
            }
            Ok(0)
        })())
    });

    match apply_res {
        Ok(Ok(code)) => code,
        Ok(Err(err)) | Err(err) => {
            for (sub, _, _, _) in &active_subs {
                sub.push_error(err.clone());
            }
            0
        }
    }
}

fn combine_decision(a: PacketDecision, b: PacketDecision) -> PacketDecision {
    match (a, b) {
        (PacketDecision::Drop, _) | (_, PacketDecision::Drop) => PacketDecision::Drop,
        (PacketDecision::Hold, _) | (_, PacketDecision::Hold) => PacketDecision::Hold,
        _ => PacketDecision::Pass,
    }
}

fn validate_mutation(orig: &PacketEvent, mutated: &PacketEvent) -> Result<()> {
    match (orig, mutated) {
        (PacketEvent::EntityMotion { .. }, PacketEvent::EntityMotion { velocity, .. }) => {
            if !velocity.x.is_finite() || !velocity.y.is_finite() || !velocity.z.is_finite() {
                return Err(BridgeError::InvalidArgument {
                    argument: "velocity",
                    reason: "must be finite",
                });
            }
            Ok(())
        }
        (PacketEvent::EntityPosition { .. }, PacketEvent::EntityPosition { .. }) => Ok(()),
        (
            PacketEvent::MovePlayer { .. },
            PacketEvent::MovePlayer {
                position, rotation, ..
            },
        ) => {
            if let Some(pos) = position
                && (!pos.x.is_finite() || !pos.y.is_finite() || !pos.z.is_finite())
            {
                return Err(BridgeError::InvalidArgument {
                    argument: "position",
                    reason: "must be finite",
                });
            }
            if let Some(rot) = rotation
                && (!rot.yaw.is_finite() || !rot.pitch.is_finite())
            {
                return Err(BridgeError::InvalidArgument {
                    argument: "rotation",
                    reason: "angles must be finite",
                });
            }
            Ok(())
        }
        _ => Err(BridgeError::InvalidArgument {
            argument: "event",
            reason: "packet event variant cannot be changed",
        }),
    }
}

fn apply_mutation<'local>(
    game: &mut Mapped<'_, 'local>,
    packet: &JObject<'_>,
    orig: &PacketEvent,
    mutated: &PacketEvent,
    (has_pos, has_rot): (bool, bool),
) -> Result<Option<JObject<'local>>> {
    match (orig, mutated) {
        (
            PacketEvent::EntityMotion {
                entity_id,
                velocity: orig_vel,
            },
            PacketEvent::EntityMotion { velocity, .. },
        ) => {
            if velocity == orig_vel {
                return Ok(None);
            }
            let vec_args = [
                JValue::Double(velocity.x).as_jni(),
                JValue::Double(velocity.y).as_jni(),
                JValue::Double(velocity.z).as_jni(),
            ];
            let vec = game.construct(
                "minecraft.vec3.new",
                &[JavaType::Primitive(Primitive::Double); 3],
                &vec_args,
            )?;
            let pkt_args = [
                JValue::Int(*entity_id).as_jni(),
                JValue::Object(&vec).as_jni(),
            ];
            let new_pkt = game.construct(
                "minecraft.set_entity_motion_packet.new",
                &[JavaType::Primitive(Primitive::Int), JavaType::Object],
                &pkt_args,
            );
            game.env.delete_local_ref(vec);
            new_pkt.map(Some)
        }
        (
            PacketEvent::MovePlayer {
                position: orig_pos,
                rotation: orig_rot,
                on_ground: orig_ground,
            },
            PacketEvent::MovePlayer {
                position,
                rotation,
                on_ground,
            },
        ) => {
            if has_pos
                && let Some(pos) = position
                && Some(*pos) != *orig_pos
            {
                game.write_fields(
                    packet,
                    Primitive::Double,
                    [
                        ("minecraft.move_player_packet.x", pos.x.into()),
                        ("minecraft.move_player_packet.y", pos.y.into()),
                        ("minecraft.move_player_packet.z", pos.z.into()),
                    ],
                )?;
            }
            if has_rot
                && let Some(rot) = rotation
                && Some(*rot) != *orig_rot
            {
                game.write_fields(
                    packet,
                    Primitive::Float,
                    [
                        ("minecraft.move_player_packet.y_rot", rot.yaw.into()),
                        ("minecraft.move_player_packet.x_rot", rot.pitch.into()),
                    ],
                )?;
            }
            if on_ground != orig_ground {
                game.write_fields(
                    packet,
                    Primitive::Boolean,
                    [(
                        "minecraft.move_player_packet.on_ground",
                        (*on_ground).into(),
                    )],
                )?;
            }
            Ok(None)
        }
        _ => Ok(None),
    }
}

fn decode_packet(
    game: &mut Mapped<'_, '_>,
    client: &JObject<'_>,
    kind: InterceptKind,
    packet: &JObject<'_>,
) -> Result<Option<(PacketEvent, (bool, bool))>> {
    match kind {
        InterceptKind::EntityMotion => {
            let entity_id = game.call_int(packet, "minecraft.set_entity_motion_packet.get_id")?;
            let velocity = if game
                .members
                .is_symbol_in_version("minecraft.set_entity_motion_packet.get_movement")
            {
                let mov =
                    game.call_object(packet, "minecraft.set_entity_motion_packet.get_movement")?;
                read_vec3(game, &mov)?
            } else {
                Vec3 {
                    x: game.call_double(packet, "minecraft.set_entity_motion_packet.get_xa")?,
                    y: game.call_double(packet, "minecraft.set_entity_motion_packet.get_ya")?,
                    z: game.call_double(packet, "minecraft.set_entity_motion_packet.get_za")?,
                }
            };
            Ok(Some((
                PacketEvent::EntityMotion {
                    entity_id,
                    velocity,
                },
                (false, false),
            )))
        }
        InterceptKind::TeleportEntity => {
            let entity_id = game.call_int(packet, "minecraft.teleport_entity_packet.get_id")?;
            let on_ground =
                game.call_bool(packet, "minecraft.teleport_entity_packet.is_on_ground")?;
            let (position, rotation) = if game
                .members
                .is_symbol_in_version("minecraft.teleport_entity_packet.change")
            {
                let change = game.call_object(packet, "minecraft.teleport_entity_packet.change")?;
                let pos_obj =
                    game.call_object(&change, "minecraft.position_move_rotation.position")?;
                let mut pos = read_vec3(game, &pos_obj)?;
                let mut yaw = game.call_float(&change, "minecraft.position_move_rotation.y_rot")?;
                let mut pitch =
                    game.call_float(&change, "minecraft.position_move_rotation.x_rot")?;
                let relatives =
                    game.call_object(packet, "minecraft.teleport_entity_packet.relatives")?;
                if !relatives.is_null() {
                    let level = game.field_object(client, "minecraft.client.level")?;
                    if !level.is_null() {
                        let entity = game
                            .call(
                                &level,
                                "minecraft.client_level.get_entity",
                                &[JavaType::Primitive(Primitive::Int)],
                                ReturnType::Object,
                                &[JValue::Int(entity_id).as_jni()],
                            )?
                            .l()
                            .map_err(|e| map_local_jni_error(game.env, e))?;
                        if !entity.is_null() {
                            game.each(&relatives, 8, |game, rel| {
                                let name =
                                    game.external_object(rel, c"name", "()Ljava/lang/String;")?;
                                match game.string(name)?.as_str() {
                                    "X" => {
                                        pos.x +=
                                            game.call_double(&entity, "minecraft.entity.get_x")?
                                    }
                                    "Y" => {
                                        pos.y +=
                                            game.call_double(&entity, "minecraft.entity.get_y")?
                                    }
                                    "Z" => {
                                        pos.z +=
                                            game.call_double(&entity, "minecraft.entity.get_z")?
                                    }
                                    "Y_ROT" => {
                                        yaw +=
                                            game.call_float(&entity, "minecraft.entity.get_y_rot")?;
                                    }
                                    "X_ROT" => {
                                        pitch +=
                                            game.call_float(&entity, "minecraft.entity.get_x_rot")?;
                                    }
                                    _ => {}
                                }
                                Ok(())
                            })?;
                        }
                    }
                }
                (pos, Rotation { yaw, pitch })
            } else {
                let pos = Vec3 {
                    x: game.call_double(packet, "minecraft.teleport_entity_packet.get_x")?,
                    y: game.call_double(packet, "minecraft.teleport_entity_packet.get_y")?,
                    z: game.call_double(packet, "minecraft.teleport_entity_packet.get_z")?,
                };
                let yaw = crate::members::unpack_packet_degrees(
                    game.call_byte(packet, "minecraft.teleport_entity_packet.get_y_rot")?,
                );
                let pitch = crate::members::unpack_packet_degrees(
                    game.call_byte(packet, "minecraft.teleport_entity_packet.get_x_rot")?,
                );
                (pos, Rotation { yaw, pitch })
            };
            Ok(Some((
                PacketEvent::EntityPosition {
                    entity_id,
                    position,
                    rotation,
                    on_ground,
                    teleport: true,
                },
                (false, false),
            )))
        }
        InterceptKind::MoveEntity => {
            let level = game.field_object(client, "minecraft.client.level")?;
            if level.is_null() {
                return Ok(None);
            }
            let entity = game
                .call(
                    packet,
                    "minecraft.move_entity_packet.get_entity",
                    &[JavaType::Object],
                    ReturnType::Object,
                    &[JValue::from(&level).as_jni()],
                )?
                .l()
                .map_err(|e| map_local_jni_error(game.env, e))?;
            if entity.is_null() {
                return Ok(None);
            }
            let entity_id = game.call_int(&entity, "minecraft.entity.get_id")?;
            let has_pos = game.call_bool(packet, "minecraft.move_entity_packet.has_position")?;
            let position = if has_pos {
                let codec = game.call_object(&entity, "minecraft.entity.get_position_codec")?;
                let xa = i64::from(game.call_short(packet, "minecraft.move_entity_packet.get_xa")?);
                let ya = i64::from(game.call_short(packet, "minecraft.move_entity_packet.get_ya")?);
                let za = i64::from(game.call_short(packet, "minecraft.move_entity_packet.get_za")?);
                let decoded = game
                    .call(
                        &codec,
                        "minecraft.vec_delta_codec.decode",
                        &[JavaType::Primitive(Primitive::Long); 3],
                        ReturnType::Object,
                        &[
                            JValue::Long(xa).as_jni(),
                            JValue::Long(ya).as_jni(),
                            JValue::Long(za).as_jni(),
                        ],
                    )?
                    .l()
                    .map_err(|e| map_local_jni_error(game.env, e))?;
                read_vec3(game, &decoded)?
            } else {
                Vec3 {
                    x: game.call_double(&entity, "minecraft.entity.get_x")?,
                    y: game.call_double(&entity, "minecraft.entity.get_y")?,
                    z: game.call_double(&entity, "minecraft.entity.get_z")?,
                }
            };
            let has_rot = game.call_bool(packet, "minecraft.move_entity_packet.has_rotation")?;
            let rotation = if has_rot {
                Rotation {
                    yaw: game
                        .members
                        .call_move_entity_packet_y_rot(game.env, packet)?,
                    pitch: game
                        .members
                        .call_move_entity_packet_x_rot(game.env, packet)?,
                }
            } else {
                Rotation {
                    yaw: game.call_float(&entity, "minecraft.entity.get_y_rot")?,
                    pitch: game.call_float(&entity, "minecraft.entity.get_x_rot")?,
                }
            };
            let on_ground = game.call_bool(packet, "minecraft.move_entity_packet.is_on_ground")?;
            Ok(Some((
                PacketEvent::EntityPosition {
                    entity_id,
                    position,
                    rotation,
                    on_ground,
                    teleport: false,
                },
                (false, false),
            )))
        }
        InterceptKind::EntityPositionSync => {
            let entity_id = game.call_int(packet, "minecraft.entity_position_sync_packet.id")?;
            let values =
                game.call_object(packet, "minecraft.entity_position_sync_packet.values")?;
            let pos_obj = game.call_object(&values, "minecraft.position_move_rotation.position")?;
            let position = read_vec3(game, &pos_obj)?;
            let rotation = Rotation {
                yaw: game.call_float(&values, "minecraft.position_move_rotation.y_rot")?,
                pitch: game.call_float(&values, "minecraft.position_move_rotation.x_rot")?,
            };
            let on_ground =
                game.call_bool(packet, "minecraft.entity_position_sync_packet.on_ground")?;
            Ok(Some((
                PacketEvent::EntityPosition {
                    entity_id,
                    position,
                    rotation,
                    on_ground,
                    teleport: true,
                },
                (false, false),
            )))
        }
        InterceptKind::MovePlayerSend => {
            let has_pos = game.field_bool(packet, "minecraft.move_player_packet.has_pos")?;
            let has_rot = game.field_bool(packet, "minecraft.move_player_packet.has_rot")?;
            let position = if has_pos {
                Some(Vec3 {
                    x: game.field_double(packet, "minecraft.move_player_packet.x")?,
                    y: game.field_double(packet, "minecraft.move_player_packet.y")?,
                    z: game.field_double(packet, "minecraft.move_player_packet.z")?,
                })
            } else {
                None
            };
            let rotation = if has_rot {
                Some(Rotation {
                    yaw: game.field_float(packet, "minecraft.move_player_packet.y_rot")?,
                    pitch: game.field_float(packet, "minecraft.move_player_packet.x_rot")?,
                })
            } else {
                None
            };
            let on_ground = game.field_bool(packet, "minecraft.move_player_packet.on_ground")?;
            Ok(Some((
                PacketEvent::MovePlayer {
                    position,
                    rotation,
                    on_ground,
                },
                (has_pos, has_rot),
            )))
        }
    }
}

fn read_vec3(game: &mut Mapped<'_, '_>, vec: &JObject<'_>) -> Result<Vec3> {
    Ok(Vec3 {
        x: game.field_double(vec, "minecraft.vec3.x")?,
        y: game.field_double(vec, "minecraft.vec3.y")?,
        z: game.field_double(vec, "minecraft.vec3.z")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_types_are_send_and_sync() {
        fn check<T: Send + Sync>() {}
        check::<PacketKind>();
        check::<PacketEvent>();
        check::<PacketDecision>();
    }

    #[test]
    fn mutation_validation_rejects_non_finite_and_variant_change() {
        let orig_motion = PacketEvent::EntityMotion {
            entity_id: 1,
            velocity: Vec3 {
                x: 0.0,
                y: 0.0,
                z: 0.0,
            },
        };
        assert!(validate_mutation(&orig_motion, &orig_motion).is_ok());
        assert!(matches!(
            validate_mutation(
                &orig_motion,
                &PacketEvent::EntityMotion {
                    entity_id: 1,
                    velocity: Vec3 {
                        x: f64::NAN,
                        y: 0.0,
                        z: 0.0
                    }
                }
            ),
            Err(BridgeError::InvalidArgument {
                argument: "velocity",
                ..
            })
        ));
        assert!(matches!(
            validate_mutation(
                &orig_motion,
                &PacketEvent::MovePlayer {
                    position: None,
                    rotation: None,
                    on_ground: true
                }
            ),
            Err(BridgeError::InvalidArgument {
                argument: "event",
                ..
            })
        ));

        let orig_move = PacketEvent::MovePlayer {
            position: Some(Vec3 {
                x: 1.0,
                y: 2.0,
                z: 3.0,
            }),
            rotation: Some(Rotation {
                yaw: 0.0,
                pitch: 0.0,
            }),
            on_ground: false,
        };
        assert!(matches!(
            validate_mutation(
                &orig_move,
                &PacketEvent::MovePlayer {
                    position: Some(Vec3 {
                        x: f64::INFINITY,
                        y: 2.0,
                        z: 3.0
                    }),
                    rotation: None,
                    on_ground: false
                }
            ),
            Err(BridgeError::InvalidArgument {
                argument: "position",
                ..
            })
        ));
        assert!(matches!(
            validate_mutation(
                &orig_move,
                &PacketEvent::MovePlayer {
                    position: None,
                    rotation: Some(Rotation {
                        yaw: f32::NAN,
                        pitch: 0.0
                    }),
                    on_ground: false
                }
            ),
            Err(BridgeError::InvalidArgument {
                argument: "rotation",
                ..
            })
        ));
    }

    #[test]
    fn decision_priority_drops_then_holds_then_passes() {
        assert_eq!(
            combine_decision(PacketDecision::Pass, PacketDecision::Hold),
            PacketDecision::Hold
        );
        assert_eq!(
            combine_decision(PacketDecision::Hold, PacketDecision::Drop),
            PacketDecision::Drop
        );
        assert_eq!(
            combine_decision(PacketDecision::Drop, PacketDecision::Pass),
            PacketDecision::Drop
        );
    }
}
