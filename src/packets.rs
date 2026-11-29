use crate::{
    BridgeError, Result, Session,
    dispatch::Dispatcher,
    environment::{jstr, map_local_jni_error, msig},
    hooks::{Callback, HookTarget, InterceptKind, SessionHooks, SubEntry, Subscription},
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
    sync::{
        Arc, LazyLock, Mutex, Weak,
        atomic::{AtomicU64, Ordering},
    },
};

const VOID: ReturnType = ReturnType::Primitive(Primitive::Void);
static ACTIVE_BYPASS: LazyLock<Mutex<Option<BypassEntry>>> = LazyLock::new(Mutex::default);
static NEXT_HELD_SEQ: AtomicU64 = AtomicU64::new(1);

/// Packet hook categories exposed by [`Session::subscribe_packets`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PacketKind {
    EntityMotion,
    EntityPosition,
    MovePlayer,
}

impl PacketKind {
    const fn index(self) -> usize {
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

struct HeldPacket {
    seq: u64,
    packet_kind: PacketKind,
    intercept_kind: InterceptKind,
    packet: Global<JObject<'static>>,
    next_holders: Vec<(Weak<SessionPackets>, u64)>,
}

struct BypassEntry {
    kind: InterceptKind,
    listener: Global<JObject<'static>>,
    packet: Global<JObject<'static>>,
}

#[derive(Default)]
struct PacketState {
    closed: bool,
    release_epochs: [u64; 3],
    listener: Option<Global<JObject<'static>>>,
    held: VecDeque<HeldPacket>,
}

impl PacketState {
    fn insert_sorted(&mut self, item: HeldPacket) {
        let pos = self
            .held
            .binary_search_by_key(&item.seq, |existing| existing.seq)
            .unwrap_or_else(|p| p);
        self.held.insert(pos, item);
    }

    fn bump_release_epoch(&mut self, filter: Option<PacketKind>) {
        match filter {
            Some(kind) => {
                let slot = &mut self.release_epochs[kind.index()];
                *slot = slot.wrapping_add(1);
            }
            None => {
                for slot in &mut self.release_epochs {
                    *slot = slot.wrapping_add(1);
                }
            }
        }
    }

    fn has_held(&self, filter: Option<PacketKind>) -> bool {
        match filter {
            None => !self.held.is_empty(),
            Some(kind) => self.held.iter().any(|item| item.packet_kind == kind),
        }
    }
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
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            !state.held.is_empty() || state.listener.is_some()
        };
        if !has_refs {
            return;
        }
        let _ = backend.with_env(|_| {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.held.clear();
            state.listener = None;
            Ok(())
        });
    }

    fn release_epoch(&self, kind: PacketKind) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .release_epochs[kind.index()]
    }

    fn prepare_release(&self, filter: Option<PacketKind>, close: bool) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if close {
            state.closed = true;
        }
        if !state.has_held(filter) {
            state.bump_release_epoch(filter);
            return false;
        }
        true
    }

    fn push_held(
        &self,
        game: &mut Mapped<'_, '_>,
        listener: &JObject<'_>,
        expected_epoch: u64,
        item: HeldPacket,
    ) -> Result<Option<HeldPacket>> {
        let kind_idx = item.packet_kind.index();
        let (rejected, needs_listener) = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (
                state.closed || state.release_epochs[kind_idx] != expected_epoch,
                state.listener.is_none(),
            )
        };
        if rejected {
            return Ok(Some(item));
        }
        let new_listener = if needs_listener {
            Some(
                game.env
                    .new_global_ref(listener)
                    .map_err(|e| map_local_jni_error(game.env, e))?,
            )
        } else {
            None
        };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || state.release_epochs[kind_idx] != expected_epoch {
            return Ok(Some(item));
        }
        if state.listener.is_none() {
            state.listener = new_listener;
        }
        state.insert_sorted(item);
        Ok(None)
    }

    fn drain_held(&self, filter: Option<PacketKind>) -> VecDeque<HeldPacket> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.bump_release_epoch(filter);
        let drained = match filter {
            None => std::mem::take(&mut state.held),
            Some(kind) => {
                let mut matched = VecDeque::new();
                let mut kept = VecDeque::with_capacity(state.held.len());
                while let Some(item) = state.held.pop_front() {
                    if item.packet_kind == kind {
                        matched.push_back(item);
                    } else {
                        kept.push_back(item);
                    }
                }
                state.held = kept;
                matched
            }
        };
        if state.held.is_empty() {
            state.listener = None;
        }
        drained
    }

    fn deliver_held_arc(
        self: &Arc<Self>,
        dispatcher: &Arc<Dispatcher>,
        backend: &Arc<Backend>,
        members: &Arc<MemberCache>,
        filter: Option<PacketKind>,
        close: bool,
    ) -> Result<()> {
        if !self.prepare_release(filter, close) {
            return Ok(());
        }
        let this = self.clone();
        dispatcher.run_internal(backend, members, move |env, members, client| {
            let mut game = Mapped { env, members };
            let active_conn = game.call_object(client, "minecraft.client.get_connection")?;
            this.purge_stale_held(&mut game, &active_conn)?;
            if active_conn.is_null() {
                this.state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .bump_release_epoch(filter);
                return Ok(());
            }
            let mut items = this.drain_held(filter);
            let delivered = (|| {
                while let Some(item) = items.pop_front() {
                    let Some(item) = transfer_to_next_holder(&mut game, &active_conn, item)? else {
                        continue;
                    };
                    let listener_global = game
                        .env
                        .new_global_ref(&active_conn)
                        .map_err(|e| map_local_jni_error(game.env, e))?;
                    let packet_local = game
                        .env
                        .new_local_ref(&item.packet)
                        .map_err(|e| map_local_jni_error(game.env, e))?;
                    {
                        *ACTIVE_BYPASS.lock().unwrap_or_else(|e| e.into_inner()) =
                            Some(BypassEntry {
                                kind: item.intercept_kind,
                                listener: listener_global,
                                packet: item.packet,
                            });
                    }
                    let _clear_bypass = ClearBypassGuard;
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
            })();
            // The failing packet is lost; keep the rest held for the next release.
            if delivered.is_err() && !items.is_empty() {
                let rest_listener = game.env.new_global_ref(&active_conn).ok();
                let mut state = this.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.listener.is_none() {
                    state.listener = rest_listener;
                }
                while let Some(remaining) = items.pop_front() {
                    state.insert_sorted(remaining);
                }
            }
            delivered
        })
    }

    fn purge_stale_held(&self, game: &mut Mapped<'_, '_>, active_conn: &JObject<'_>) -> Result<()> {
        let listener_local = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.held.is_empty() && state.listener.is_none() {
                return Ok(());
            }
            if active_conn.is_null() {
                state.held.clear();
                state.listener = None;
                return Ok(());
            }
            let Some(listener) = state.listener.as_ref() else {
                state.held.clear();
                return Ok(());
            };
            game.env
                .new_local_ref(listener)
                .map_err(|e| map_local_jni_error(game.env, e))?
        };
        let same = game.same_object(active_conn, &listener_local);
        game.env.delete_local_ref(listener_local);
        if !same? {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.held.clear();
            state.listener = None;
        }
        Ok(())
    }
}

fn transfer_to_next_holder(
    game: &mut Mapped<'_, '_>,
    active_conn: &JObject<'_>,
    mut item: HeldPacket,
) -> Result<Option<HeldPacket>> {
    while !item.next_holders.is_empty() {
        let (next, saved_epoch) = item.next_holders.remove(0);
        let Some(target) = next.upgrade() else {
            continue;
        };
        {
            let state = target.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.closed || state.release_epochs[item.packet_kind.index()] != saved_epoch {
                continue;
            }
        }
        let still_active = target
            .hooks
            .upgrade()
            .is_some_and(|hooks| hooks.has_active_packet_kind(item.packet_kind));
        if !still_active {
            continue;
        }
        target.purge_stale_held(game, active_conn)?;
        match target.push_held(game, active_conn, saved_epoch, item)? {
            None => return Ok(None),
            Some(returned) => item = returned,
        }
    }
    Ok(Some(item))
}

fn take_bypass_if_matches(
    game: &mut Mapped<'_, '_>,
    kind: InterceptKind,
    receiver: &JObject<'_>,
    packet: &JObject<'_>,
) -> Result<bool> {
    let bypass = {
        let mut slot = ACTIVE_BYPASS.lock().unwrap_or_else(|e| e.into_inner());
        match slot.as_ref() {
            Some(entry) if entry.kind == kind => slot.take(),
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
    let matches =
        game.same_object(receiver, &listener_local)? && game.same_object(packet, &packet_local)?;
    game.env.delete_local_ref(packet_local);
    game.env.delete_local_ref(listener_local);
    if matches {
        drop(entry);
        Ok(true)
    } else {
        *ACTIVE_BYPASS.lock().unwrap_or_else(|e| e.into_inner()) = Some(entry);
        Ok(false)
    }
}

struct ClearBypassGuard;

impl Drop for ClearBypassGuard {
    fn drop(&mut self) {
        *ACTIVE_BYPASS.lock().unwrap_or_else(|e| e.into_inner()) = None;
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
        self.packets
            .deliver_held_arc(&self.dispatcher, &self.backend, members, Some(kind), false)
    }
}

pub(crate) fn release_all_on_disconnect(
    packets: &Arc<SessionPackets>,
    dispatcher: &Arc<Dispatcher>,
    backend: &Arc<Backend>,
    members: &Arc<MemberCache>,
) -> Result<()> {
    packets.deliver_held_arc(dispatcher, backend, members, None, true)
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
        packets.deliver_held_arc(&dispatcher, &backend, &members, Some(kind), false)?;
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
    let Some((_, first_backend, first_members, _)) = active_subs.first().cloned() else {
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
            if kind == InterceptKind::MovePlayerSend
                && !game.is_instance(&packet, "minecraft.move_player_packet")?
            {
                return Ok(Prep::PassThrough);
            }
            let active_conn = game.call_object(&client, "minecraft.client.get_connection")?;
            let mut checked_packets: Vec<&Arc<SessionPackets>> = Vec::new();
            for (_, _, _, packets) in &active_subs {
                if checked_packets
                    .iter()
                    .any(|seen| Arc::ptr_eq(seen, packets))
                {
                    continue;
                }
                checked_packets.push(packets);
                packets.purge_stale_held(&mut game, &active_conn)?;
            }
            if active_conn.is_null()
                || !game.same_object(&receiver, &active_conn)?
                || take_bypass_if_matches(&mut game, kind, &receiver, &packet)?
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
    let mut hold_targets: Vec<(Arc<SessionPackets>, u64)> = Vec::new();
    let mut invalid_mutation = false;
    // Keep in-flight guards until apply_res completes so foreign-thread unsubscribe cannot
    // drain an empty queue before a newly held packet is pushed, while clearing `in_callback`
    // immediately after each callback so nested packets from later subscribers still fire.
    let mut cb_guards = Vec::with_capacity(active_subs.len());

    for (sub, _, _, packets) in &active_subs {
        let Some(mut cb_guard) = sub.enter_callback() else {
            continue;
        };
        let before_event = working_event.clone();
        let outcome = sub.invoke_packet(&mut working_event);
        cb_guard.finish_callback();
        cb_guards.push(cb_guard);
        match outcome {
            Ok(decision) => {
                if let Err(err) = validate_mutation(&orig_event, &working_event) {
                    sub.push_error(err);
                    working_event = before_event;
                    invalid_mutation = true;
                } else {
                    if decision == PacketDecision::Hold {
                        let epoch = packets.release_epoch(kind.packet_kind());
                        if let Some((_, saved)) = hold_targets
                            .iter_mut()
                            .find(|(seen, _)| Arc::ptr_eq(seen, packets))
                        {
                            *saved = epoch;
                        } else {
                            hold_targets.push((packets.clone(), epoch));
                        }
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

    let active_holders: Vec<(Arc<SessionPackets>, u64)> = if final_decision == PacketDecision::Hold
    {
        hold_targets
            .into_iter()
            .filter(|(packets, _)| {
                packets
                    .hooks
                    .upgrade()
                    .is_some_and(|hooks| hooks.has_active_packet_kind(kind.packet_kind()))
            })
            .collect()
    } else {
        Vec::new()
    };
    let still_held = !active_holders.is_empty();

    let changed = !same_event(&orig_event, &working_event);
    if !changed && !still_held {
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

            if still_held {
                let held_packet = replacement.as_ref().unwrap_or(&*packet);
                let packet_global = game
                    .env
                    .new_global_ref(held_packet)
                    .map_err(|e| map_local_jni_error(game.env, e))?;
                let item = HeldPacket {
                    seq: NEXT_HELD_SEQ.fetch_add(1, Ordering::Relaxed),
                    packet_kind: kind.packet_kind(),
                    intercept_kind: kind,
                    packet: packet_global,
                    next_holders: active_holders
                        .iter()
                        .map(|(p, epoch)| (Arc::downgrade(p), *epoch))
                        .collect(),
                };
                if transfer_to_next_holder(&mut game, &receiver, item)?.is_none() {
                    if let Some(obj) = replacement {
                        game.env.delete_local_ref(obj);
                    }
                    return Ok(1);
                }
            }

            if let Some(new_pkt) = replacement {
                let hooks_cls = game
                    .env
                    .find_class(jstr(c"java/lang/McBridgeHooks"))
                    .map_err(|e| map_local_jni_error(game.env, e))?;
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

fn vec_bits(v: &Vec3) -> [u64; 3] {
    [v.x, v.y, v.z].map(f64::to_bits)
}

fn rot_bits(r: &Rotation) -> [u32; 2] {
    [r.yaw, r.pitch].map(f32::to_bits)
}

/// Bitwise equality so a server-sent `NaN` left untouched by callbacks counts as unchanged.
fn same_event(a: &PacketEvent, b: &PacketEvent) -> bool {
    match (a, b) {
        (
            PacketEvent::EntityMotion {
                entity_id: id_a,
                velocity: vel_a,
            },
            PacketEvent::EntityMotion {
                entity_id: id_b,
                velocity: vel_b,
            },
        ) => id_a == id_b && vec_bits(vel_a) == vec_bits(vel_b),
        (
            PacketEvent::EntityPosition {
                entity_id: id_a,
                position: pos_a,
                rotation: rot_a,
                on_ground: g_a,
                teleport: tp_a,
            },
            PacketEvent::EntityPosition {
                entity_id: id_b,
                position: pos_b,
                rotation: rot_b,
                on_ground: g_b,
                teleport: tp_b,
            },
        ) => {
            (id_a, vec_bits(pos_a), rot_bits(rot_a), g_a, tp_a)
                == (id_b, vec_bits(pos_b), rot_bits(rot_b), g_b, tp_b)
        }
        (
            PacketEvent::MovePlayer {
                position: pos_a,
                rotation: rot_a,
                on_ground: g_a,
            },
            PacketEvent::MovePlayer {
                position: pos_b,
                rotation: rot_b,
                on_ground: g_b,
            },
        ) => {
            pos_a.as_ref().map(vec_bits) == pos_b.as_ref().map(vec_bits)
                && rot_a.as_ref().map(rot_bits) == rot_b.as_ref().map(rot_bits)
                && g_a == g_b
        }
        _ => false,
    }
}

fn validate_mutation(orig: &PacketEvent, mutated: &PacketEvent) -> Result<()> {
    // apply_mutation writes only the mutable parts; anything else would reach later
    // subscribers but never the game. Floats compare bitwise so a NaN sent by the server and
    // left alone by the callback still counts as unchanged.
    match (orig, mutated) {
        (
            PacketEvent::EntityMotion {
                entity_id: id,
                velocity: orig_vel,
            },
            PacketEvent::EntityMotion {
                entity_id,
                velocity,
            },
        ) => {
            if vec_bits(velocity) != vec_bits(orig_vel)
                && (!velocity.x.is_finite() || !velocity.y.is_finite() || !velocity.z.is_finite())
            {
                return Err(BridgeError::InvalidArgument {
                    argument: "velocity",
                    reason: "must be finite",
                });
            }
            if entity_id != id {
                return Err(BridgeError::invalid("entity_id", "is read-only"));
            }
            Ok(())
        }
        (
            PacketEvent::EntityPosition {
                entity_id: id,
                position: pos,
                rotation: rot,
                on_ground: ground,
                teleport: tp,
            },
            PacketEvent::EntityPosition {
                entity_id,
                position,
                rotation,
                on_ground,
                teleport,
            },
        ) => {
            if (id, vec_bits(pos), rot_bits(rot), ground, tp)
                != (
                    entity_id,
                    vec_bits(position),
                    rot_bits(rotation),
                    on_ground,
                    teleport,
                )
            {
                return Err(BridgeError::invalid(
                    "event",
                    "entity position is read-only",
                ));
            }
            Ok(())
        }
        (
            PacketEvent::MovePlayer {
                position: orig_pos,
                rotation: orig_rot,
                ..
            },
            PacketEvent::MovePlayer {
                position, rotation, ..
            },
        ) => {
            if let Some(pos) = position
                && orig_pos.as_ref().map(vec_bits) != Some(vec_bits(pos))
                && (!pos.x.is_finite() || !pos.y.is_finite() || !pos.z.is_finite())
            {
                return Err(BridgeError::InvalidArgument {
                    argument: "position",
                    reason: "must be finite",
                });
            }
            if let Some(rot) = rotation
                && orig_rot.as_ref().map(rot_bits) != Some(rot_bits(rot))
                && (!rot.yaw.is_finite() || !rot.pitch.is_finite())
            {
                return Err(BridgeError::InvalidArgument {
                    argument: "rotation",
                    reason: "angles must be finite",
                });
            }
            if orig_pos.is_some() != position.is_some() || orig_rot.is_some() != rotation.is_some()
            {
                return Err(BridgeError::invalid(
                    "event",
                    "absent parts must stay absent",
                ));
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
            if vec_bits(velocity) == vec_bits(orig_vel) {
                return Ok(None);
            }
            let vec = crate::world::new_vec3(game, *velocity)?;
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
                && Some(vec_bits(pos)) != orig_pos.as_ref().map(vec_bits)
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
                && Some(rot_bits(rot)) != orig_rot.as_ref().map(rot_bits)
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
                game.vec3(&mov)?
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
                let mut pos = game.vec3(&pos_obj)?;
                let mut yaw = game.call_float(&change, "minecraft.position_move_rotation.y_rot")?;
                let mut pitch =
                    game.call_float(&change, "minecraft.position_move_rotation.x_rot")?;
                let relatives =
                    game.call_object(packet, "minecraft.teleport_entity_packet.relatives")?;
                if !relatives.is_null() {
                    let level = game.field_object(client, "minecraft.client.level")?;
                    if !level.is_null() {
                        let entity = game.call_object_args(
                            &level,
                            "minecraft.client_level.get_entity",
                            &[JavaType::Primitive(Primitive::Int)],
                            &[JValue::Int(entity_id)],
                        )?;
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
            let entity = game.call_object_args(
                packet,
                "minecraft.move_entity_packet.get_entity",
                &[JavaType::Object],
                &[JValue::from(&level)],
            )?;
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
                let decoded = game.call_object_args(
                    &codec,
                    "minecraft.vec_delta_codec.decode",
                    &[JavaType::Primitive(Primitive::Long); 3],
                    &[JValue::Long(xa), JValue::Long(ya), JValue::Long(za)],
                )?;
                game.vec3(&decoded)?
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
            let position = game.vec3(&pos_obj)?;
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

        // Read-only and absent parts cannot change: the game would never see the edit.
        assert!(matches!(
            validate_mutation(
                &orig_motion,
                &PacketEvent::EntityMotion {
                    entity_id: 2,
                    velocity: Vec3 {
                        x: 0.0,
                        y: 0.0,
                        z: 0.0
                    }
                }
            ),
            Err(BridgeError::InvalidArgument {
                argument: "entity_id",
                ..
            })
        ));
        let orig_position = PacketEvent::EntityPosition {
            entity_id: 1,
            position: Vec3 {
                x: 1.0,
                y: 2.0,
                z: 3.0,
            },
            rotation: Rotation {
                yaw: 0.0,
                pitch: 0.0,
            },
            on_ground: true,
            teleport: false,
        };
        assert!(validate_mutation(&orig_position, &orig_position).is_ok());
        let mut moved = orig_position.clone();
        if let PacketEvent::EntityPosition { position, .. } = &mut moved {
            position.x = 0.0;
        }
        assert!(validate_mutation(&orig_position, &moved).is_err());
        // A NaN from the server that no callback touched is not an edit.
        let mut nan_position = orig_position.clone();
        if let PacketEvent::EntityPosition { position, .. } = &mut nan_position {
            position.y = f64::NAN;
        }
        assert!(validate_mutation(&nan_position, &nan_position.clone()).is_ok());
        assert!(same_event(&nan_position, &nan_position.clone()));
        let nan_motion = PacketEvent::EntityMotion {
            entity_id: 1,
            velocity: Vec3 {
                x: f64::NAN,
                y: 0.0,
                z: 0.0,
            },
        };
        assert!(validate_mutation(&nan_motion, &nan_motion.clone()).is_ok());
        assert!(same_event(&nan_motion, &nan_motion.clone()));
        let nan_move = PacketEvent::MovePlayer {
            position: Some(Vec3 {
                x: f64::NAN,
                y: 0.0,
                z: 0.0,
            }),
            rotation: Some(Rotation {
                yaw: f32::NAN,
                pitch: 0.0,
            }),
            on_ground: false,
        };
        assert!(validate_mutation(&nan_move, &nan_move.clone()).is_ok());
        assert!(same_event(&nan_move, &nan_move.clone()));
        let mut nan_move_changed = nan_move.clone();
        if let PacketEvent::MovePlayer { on_ground, .. } = &mut nan_move_changed {
            *on_ground = true;
        }
        assert!(!same_event(&nan_move, &nan_move_changed));
        let no_rot = PacketEvent::MovePlayer {
            position: None,
            rotation: None,
            on_ground: false,
        };
        assert!(
            validate_mutation(
                &no_rot,
                &PacketEvent::MovePlayer {
                    position: Some(Vec3 {
                        x: 1.0,
                        y: 2.0,
                        z: 3.0
                    }),
                    rotation: None,
                    on_ground: false
                }
            )
            .is_err()
        );
        assert!(
            validate_mutation(
                &no_rot,
                &PacketEvent::MovePlayer {
                    position: None,
                    rotation: None,
                    on_ground: true
                }
            )
            .is_ok()
        );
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
