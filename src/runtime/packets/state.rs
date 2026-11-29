use super::codec::{
    apply_mutation, combine_decision, decode_packet, same_event, validate_mutation,
};
use crate::{
    PacketDecision, PacketEvent, PacketKind, Result,
    runtime::{
        backend::Backend,
        dispatch::Dispatcher,
        hooks::registry::{HookTarget, InterceptKind, SessionHooks, SubEntry},
        jni::{mapped::Mapped, members::MemberCache},
        probe::{jstr, map_local_jni_error, msig},
    },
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

    pub(crate) fn deliver_held_arc(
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
