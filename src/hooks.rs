use crate::{
    BridgeError, Result, Session,
    environment::{jstr, load_class, map_local_jni_error, msig},
    mapped::Mapped,
    members::MemberCache,
    packets::{
        PacketDecision, PacketEvent, PacketKind, SessionPackets, native_intercept,
        release_unsubscribed_packets,
    },
    session::{Backend, LifecycleControl, map_jvm_error},
};
use jvm_link::{
    JvmtiCapabilities, JvmtiSession,
    jni::{
        Env, NativeMethod, errors,
        objects::{JByteArray, JClass, JClassLoader, JObject},
        refs::Global,
        sys,
    },
};
use std::{
    any::Any,
    collections::{HashMap, VecDeque},
    ffi::CStr,
    fmt,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Condvar, LazyLock, Mutex, Weak,
        atomic::{AtomicBool, AtomicI64, Ordering},
    },
    thread::{self, ThreadId},
};

const HOOKS_STATE: &CStr = c"java/lang/McBridgeHooks";
const TRANSFORM: &CStr = c"jdk/internal/org/objectweb/asm/commons/BridgeTransform";
const TRANSFORM_ADVICE: &CStr =
    c"jdk/internal/org/objectweb/asm/commons/BridgeTransform$HookAdvice";
const TRANSFORM_SPEC: &CStr = c"jdk/internal/org/objectweb/asm/commons/BridgeTransform$Spec";
const MAX_SUBSCRIPTION_ERRORS: usize = 16;
const DISABLE_TIMEOUT_MS: i64 = 5000;

type ActiveSubsMap = HashMap<(i64, u16), Vec<Arc<SubEntry>>>;

static NEXT_GENERATION: AtomicI64 = AtomicI64::new(1);
static REGISTRY: LazyLock<Mutex<ClassRegistry>> = LazyLock::new(Mutex::default);
static ACTIVE_SUBS: LazyLock<Mutex<ActiveSubsMap>> = LazyLock::new(Mutex::default);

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
    /// Stops delivering callbacks, waits for any in-flight callback on another thread to finish,
    /// releases any held packets whose kinds no longer have active subscribers, and restores
    /// hooked methods when no subscribers remain. Idempotent and retryable.
    pub fn unsubscribe(&self) -> Result<()> {
        self.entry.deactivate();
        self.entry.wait_until_idle();
        if self.entry.is_restored() {
            return Ok(());
        }
        let _op_guard = if self.entry.is_running_on_current_thread() {
            None
        } else {
            match self.entry.lifecycle.admit() {
                Ok(guard) => Some(guard),
                // Session::disconnect already owns teardown and bytecode restoration.
                Err(BridgeError::Disconnected) => return Ok(()),
                Err(err) => return Err(err),
            }
        };
        if let Some(packets) = self.entry.packets.as_ref().and_then(Weak::upgrade) {
            release_unsubscribed_packets(&packets, &self.entry.packet_kinds)?;
        }
        let mut registry = lock_registry();
        if self.entry.is_restored() {
            return Ok(());
        }
        let Some(backend) = self.entry.backend.upgrade() else {
            self.entry.mark_restored();
            return Ok(());
        };
        backend.with_env(|env| Ok(registry.remove_subscription(&backend, env, &self.entry)))??;
        self.entry.mark_restored();
        drop(registry);
        if let Some(hooks) = self.entry.hooks.upgrade() {
            hooks.remove_restored(&self.entry);
        }
        Ok(())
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ObserveKind {
    PreTick = 0,
    Tick = 1,
    Frame = 2,
}

impl ObserveKind {
    fn symbol(self) -> &'static str {
        match self {
            Self::PreTick => "minecraft.local_player.send_position",
            Self::Tick => "minecraft.client.tick",
            Self::Frame => "minecraft.game_renderer.pick",
        }
    }

    fn transform_kind(self) -> u8 {
        match self {
            Self::PreTick => 2,
            Self::Tick => 3,
            Self::Frame => 4,
        }
    }

    fn from_code(code: i32) -> Option<Self> {
        match code {
            0 => Some(Self::PreTick),
            1 => Some(Self::Tick),
            2 => Some(Self::Frame),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum InterceptKind {
    EntityMotion = 0,
    TeleportEntity = 1,
    MoveEntity = 2,
    EntityPositionSync = 3,
    MovePlayerSend = 4,
}

impl InterceptKind {
    pub(crate) fn symbol(self) -> &'static str {
        match self {
            Self::EntityMotion => "minecraft.client_packet_listener.handle_set_entity_motion",
            Self::TeleportEntity => "minecraft.client_packet_listener.handle_teleport_entity",
            Self::MoveEntity => "minecraft.client_packet_listener.handle_move_entity",
            Self::EntityPositionSync => {
                "minecraft.client_packet_listener.handle_entity_position_sync"
            }
            Self::MovePlayerSend => "minecraft.client_packet_listener.send",
        }
    }

    pub(crate) fn packet_kind(self) -> PacketKind {
        match self {
            Self::EntityMotion => PacketKind::EntityMotion,
            Self::TeleportEntity | Self::MoveEntity | Self::EntityPositionSync => {
                PacketKind::EntityPosition
            }
            Self::MovePlayerSend => PacketKind::MovePlayer,
        }
    }

    pub(crate) fn from_code(code: i32) -> Option<Self> {
        match code {
            0 => Some(Self::EntityMotion),
            1 => Some(Self::TeleportEntity),
            2 => Some(Self::MoveEntity),
            3 => Some(Self::EntityPositionSync),
            4 => Some(Self::MovePlayerSend),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum HookTarget {
    Observe(ObserveKind),
    Intercept(InterceptKind),
    FrameTickGuard,
}

impl HookTarget {
    fn symbol(self) -> &'static str {
        match self {
            Self::Observe(k) => k.symbol(),
            Self::Intercept(k) => k.symbol(),
            Self::FrameTickGuard => "minecraft.client.tick",
        }
    }

    fn hook_key(self) -> HookKey {
        match self {
            Self::Observe(k) => HookKey::Observe(k),
            Self::Intercept(k) => HookKey::Intercept(k),
            Self::FrameTickGuard => HookKey::FrameTickGuard,
        }
    }

    fn extra1(self) -> String {
        match self {
            Self::Observe(k) => (k as u8).to_string(),
            Self::Intercept(k) => (k as u8).to_string(),
            Self::FrameTickGuard => String::new(),
        }
    }

    fn active_key(self) -> Option<u16> {
        match self {
            Self::Observe(k) => Some(k as u16),
            Self::Intercept(k) => Some(0x100 | (k as u16)),
            Self::FrameTickGuard => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum HookKey {
    TimingTick,
    TimingFov,
    Observe(ObserveKind),
    Intercept(InterceptKind),
    FrameTickGuard,
}

pub(crate) enum Callback {
    PreTick(Box<dyn FnMut() + Send>),
    Tick {
        next_index: u64,
        cb: Box<dyn FnMut(GameTick) + Send>,
    },
    Frame(Box<dyn FnMut(Frame) + Send>),
    Packet(Box<dyn FnMut(&mut PacketEvent) -> PacketDecision + Send>),
}

struct SubState {
    in_flight: usize,
    running_thread: Option<ThreadId>,
    restored: bool,
}

pub(crate) struct SubEntry {
    active: AtomicBool,
    targets: Mutex<Vec<(i64, HookTarget)>>,
    packet_kinds: Vec<PacketKind>,
    pub(crate) lifecycle: Arc<LifecycleControl>,
    pub(crate) backend: Weak<Backend>,
    pub(crate) members: Weak<MemberCache>,
    pub(crate) packets: Option<Weak<SessionPackets>>,
    hooks: Weak<SessionHooks>,
    callback: Mutex<Callback>,
    errors: Mutex<VecDeque<BridgeError>>,
    state: Mutex<SubState>,
    idle: Condvar,
}

impl fmt::Debug for SubEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubEntry")
            .field("active", &self.is_active())
            .field("packet_kinds", &self.packet_kinds)
            .finish()
    }
}

impl SubEntry {
    fn new(
        packet_kinds: Vec<PacketKind>,
        lifecycle: Arc<LifecycleControl>,
        backend: &Arc<Backend>,
        members: &Arc<MemberCache>,
        packets: Option<Weak<SessionPackets>>,
        hooks: &Arc<SessionHooks>,
        callback: Callback,
    ) -> Arc<Self> {
        Arc::new(Self {
            active: AtomicBool::new(true),
            targets: Mutex::new(Vec::new()),
            packet_kinds,
            lifecycle,
            backend: Arc::downgrade(backend),
            members: Arc::downgrade(members),
            packets,
            hooks: Arc::downgrade(hooks),
            callback: Mutex::new(callback),
            errors: Mutex::new(VecDeque::new()),
            state: Mutex::new(SubState {
                in_flight: 0,
                running_thread: None,
                restored: false,
            }),
            idle: Condvar::new(),
        })
    }

    pub(crate) fn snapshot_target(generation: i64, target: HookTarget) -> Vec<Arc<SubEntry>> {
        let Some(active_key) = target.active_key() else {
            return Vec::new();
        };
        ACTIVE_SUBS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(generation, active_key))
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    fn deactivate(&self) {
        self.active.store(false, Ordering::SeqCst);
        remove_active_sub(self);
    }

    fn is_restored(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .restored
    }

    fn mark_restored(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .restored = true;
    }

    fn is_running_on_current_thread(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.in_flight > 0 && state.running_thread == Some(thread::current().id())
    }

    fn wait_until_idle(&self) {
        let current = thread::current().id();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.in_flight > 0 && state.running_thread != Some(current) {
            state = self.idle.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    pub(crate) fn enter_callback(&self) -> Option<SubCallbackGuard<'_>> {
        let current = thread::current().id();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !self.is_active() {
            return None;
        }
        if state.in_flight > 0 && state.running_thread == Some(current) {
            drop(state);
            self.push_error(BridgeError::Jvm {
                message: "re-entrant subscription callback skipped".to_owned(),
            });
            return None;
        }
        state.in_flight += 1;
        state.running_thread = Some(current);
        Some(SubCallbackGuard(self))
    }

    pub(crate) fn push_error(&self, error: BridgeError) {
        let mut errors = self.errors.lock().unwrap_or_else(|e| e.into_inner());
        if errors.len() >= MAX_SUBSCRIPTION_ERRORS {
            errors.pop_front();
        }
        errors.push_back(error);
    }

    fn take_error(&self) -> Option<BridgeError> {
        self.errors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
    }

    fn invoke(&self, partial: f32) {
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let mut cb = self.callback.lock().unwrap_or_else(|e| e.into_inner());
            if !self.is_active() {
                return;
            }
            match &mut *cb {
                Callback::PreTick(f) => f(),
                Callback::Tick { next_index, cb } => {
                    let tick = GameTick { index: *next_index };
                    *next_index = next_index.wrapping_add(1);
                    cb(tick);
                }
                Callback::Frame(f) => f(Frame {
                    partial_tick: partial,
                }),
                Callback::Packet(_) => {}
            }
        }));
        if let Err(payload) = outcome {
            self.push_error(BridgeError::Jvm {
                message: panic_message(payload),
            });
        }
    }

    pub(crate) fn invoke_packet(
        &self,
        event: &mut PacketEvent,
    ) -> std::result::Result<PacketDecision, ()> {
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let mut cb = self.callback.lock().unwrap_or_else(|e| e.into_inner());
            if !self.is_active() {
                return PacketDecision::Pass;
            }
            match &mut *cb {
                Callback::Packet(f) => f(event),
                _ => PacketDecision::Pass,
            }
        }));
        match outcome {
            Ok(decision) => Ok(decision),
            Err(payload) => {
                self.push_error(BridgeError::Jvm {
                    message: panic_message(payload),
                });
                Err(())
            }
        }
    }
}

pub(crate) struct SubCallbackGuard<'a>(&'a SubEntry);

impl Drop for SubCallbackGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.in_flight -= 1;
        if state.in_flight == 0 {
            state.running_thread = None;
            self.0.idle.notify_all();
        }
    }
}

#[derive(Default)]
pub(crate) struct SessionHooks {
    state: Mutex<SessionHooksState>,
}

#[derive(Default)]
struct SessionHooksState {
    closed: bool,
    native_acquired: bool,
    subs: Vec<Arc<SubEntry>>,
}

impl SessionHooks {
    pub(crate) fn has_active_packet_kind(&self, kind: PacketKind) -> bool {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .subs
            .iter()
            .any(|sub| sub.is_active() && sub.packet_kinds.contains(&kind))
    }

    fn remove_restored(&self, target: &Arc<SubEntry>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.subs.retain(|s| !Arc::ptr_eq(s, target));
    }

    pub(crate) fn release(&self, backend: &Backend) -> Result<()> {
        let (subs, had_native) = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.closed = true;
            for sub in &state.subs {
                sub.deactivate();
            }
            (std::mem::take(&mut state.subs), state.native_acquired)
        };
        if subs.is_empty() && !had_native {
            return Ok(());
        }

        for sub in &subs {
            sub.wait_until_idle();
        }

        let mut remaining = Vec::new();
        let mut first_error = None;

        {
            let mut registry = lock_registry();
            let env_res = backend.with_env(|env| {
                for sub in subs {
                    if sub.is_restored() {
                        continue;
                    }
                    if let Err(err) = registry.remove_subscription(backend, env, &sub) {
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                        remaining.push(sub);
                    } else {
                        sub.mark_restored();
                    }
                }
                if remaining.is_empty() && had_native {
                    return Ok(registry.release_native_user(env));
                }
                Ok(Ok(()))
            });
            match env_res {
                Ok(Ok(())) => {}
                Ok(Err(err)) | Err(err) => {
                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                }
            }
        }

        if let Some(err) = first_error {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state.subs.extend(remaining);
            return Err(err);
        }

        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .native_acquired = false;
        Ok(())
    }
}

struct HookBinding {
    key: HookKey,
    method_name: String,
    method_desc: String,
    extra1: String,
    extra2: String,
    generation: i64,
    timing_owners: usize,
    subs: Vec<Arc<SubEntry>>,
}

impl HookBinding {
    fn is_active(&self) -> bool {
        self.timing_owners > 0 || self.subs.iter().any(|s| s.is_active())
    }

    fn spec_string(&self) -> String {
        let kind_code = match self.key {
            HookKey::TimingTick => 0,
            HookKey::TimingFov => 1,
            HookKey::Observe(k) => k.transform_kind(),
            HookKey::Intercept(_) => 5,
            HookKey::FrameTickGuard => 6,
        };
        format!(
            "{kind_code}\n{}\n{}\n{}\n{}\n{}",
            self.method_name, self.method_desc, self.generation, self.extra1, self.extra2
        )
    }
}

struct ClassEntry {
    class: Global<JClass<'static>>,
    runtime_name: String,
    original: Vec<u8>,
    bindings: Vec<HookBinding>,
}

#[derive(Default)]
struct ClassRegistry {
    native_users: usize,
    native_enabled: bool,
    classes: Vec<ClassEntry>,
}

impl ClassRegistry {
    fn find_class_index(&self, env: &mut Env<'_>, owner: &JClass<'_>) -> Result<Option<usize>> {
        for (idx, entry) in self.classes.iter().enumerate() {
            if env
                .is_same_object(&entry.class, owner)
                .map_err(|e| map_local_jni_error(env, e))?
            {
                return Ok(Some(idx));
            }
        }
        Ok(None)
    }

    fn acquire_native_user(&mut self, env: &mut Env<'_>) -> Result<()> {
        if self.native_users == 0 || !self.native_enabled {
            let hooks_cls =
                bootstrap_class(env, HOOKS_STATE, include_bytes!("McBridgeHooks.class"))?;
            if self.native_users == 0 {
                let observe = unsafe {
                    NativeMethod::from_raw_parts(
                        jstr(c"nativeObserve"),
                        jstr(c"(JIF)V"),
                        native_observe as *mut _,
                    )
                };
                let intercept = unsafe {
                    NativeMethod::from_raw_parts(
                        jstr(c"nativeIntercept"),
                        jstr(c"(JILjava/lang/Object;Ljava/lang/Object;)I"),
                        native_intercept as *mut _,
                    )
                };
                unsafe { env.register_native_methods(&hooks_cls, &[observe, intercept]) }
                    .map_err(|e| map_local_jni_error(env, e))?;
            }
            if let Err(err) = env
                .call_static_method(
                    &hooks_cls,
                    jstr(c"enable"),
                    msig("()V").method_signature(),
                    &[],
                )
                .map_err(|e| map_local_jni_error(env, e))
            {
                if self.native_users == 0 {
                    let _ = env.unregister_native_methods(&hooks_cls);
                }
                env.delete_local_ref(hooks_cls);
                return Err(err);
            }
            env.delete_local_ref(hooks_cls);
            self.native_enabled = true;
        }
        self.native_users += 1;
        Ok(())
    }

    fn release_native_user(&mut self, env: &mut Env<'_>) -> Result<()> {
        if self.native_users == 0 {
            return Ok(());
        }
        if self.native_users == 1 {
            let hooks_cls =
                bootstrap_class(env, HOOKS_STATE, include_bytes!("McBridgeHooks.class"))?;
            self.native_enabled = false;
            let idle = env
                .call_static_method(
                    &hooks_cls,
                    jstr(c"disableAndWait"),
                    msig("(J)Z").method_signature(),
                    &[DISABLE_TIMEOUT_MS.into()],
                )
                .and_then(|v| v.z())
                .map_err(|e| map_local_jni_error(env, e))?;
            if !idle {
                env.delete_local_ref(hooks_cls);
                return Err(BridgeError::Jvm {
                    message: "timed out waiting for native hook callbacks to exit".into(),
                });
            }
            let unreg = env
                .unregister_native_methods(&hooks_cls)
                .map_err(|e| map_local_jni_error(env, e));
            env.delete_local_ref(hooks_cls);
            unreg?;
        }
        self.native_users -= 1;
        Ok(())
    }

    fn apply_class(
        &mut self,
        backend: &Backend,
        env: &mut Env<'_>,
        idx: usize,
        owner: &JClass<'_>,
    ) -> Result<bool> {
        let specs: Vec<String> = self.classes[idx]
            .bindings
            .iter()
            .filter(|b| b.is_active())
            .map(HookBinding::spec_string)
            .collect();

        if specs.is_empty() {
            let mut jvmti = open_jvmti(backend)?;
            let res = jvmti.retransform_classes(&[owner]).map_err(map_jvm_error);
            let close_res = jvmti.close().map_err(map_jvm_error);
            res?;
            close_res?;
            let removed = self.classes.swap_remove(idx);
            drop(removed.class);
            return Ok(true);
        }

        let mut jvmti = open_jvmti(backend)?;
        let res = (|| {
            let replacement = rewrite_bytes(env, &self.classes[idx].original, &specs)?;
            replace(
                &mut jvmti,
                owner,
                &self.classes[idx].runtime_name,
                &self.classes[idx].original,
                replacement,
            )
        })();
        let close_res = jvmti.close().map_err(map_jvm_error);
        res?;
        close_res?;
        Ok(false)
    }

    fn ensure_class_entry(
        &mut self,
        backend: &Backend,
        env: &mut Env<'_>,
        owner: &JClass<'_>,
        runtime_name: &str,
    ) -> Result<(usize, bool)> {
        if let Some(idx) = self.find_class_index(env, owner)? {
            return Ok((idx, false));
        }
        let mut jvmti = open_jvmti(backend)?;
        let original = capture(&mut jvmti, owner, runtime_name);
        let close_res = jvmti.close().map_err(map_jvm_error);
        let original = original?;
        close_res?;
        let global = env
            .new_global_ref(owner)
            .map_err(|e| map_local_jni_error(env, e))?;
        self.classes.push(ClassEntry {
            class: global,
            runtime_name: runtime_name.to_owned(),
            original,
            bindings: Vec::new(),
        });
        Ok((self.classes.len() - 1, true))
    }

    fn remove_subscription(
        &mut self,
        backend: &Backend,
        env: &mut Env<'_>,
        target: &Arc<SubEntry>,
    ) -> Result<()> {
        loop {
            let mut found = None;
            for (c_idx, entry) in self.classes.iter().enumerate() {
                for (b_idx, binding) in entry.bindings.iter().enumerate() {
                    if binding.subs.iter().any(|s| Arc::ptr_eq(s, target)) {
                        found = Some((c_idx, b_idx));
                        break;
                    }
                }
                if found.is_some() {
                    break;
                }
            }
            let Some((c_idx, b_idx)) = found else {
                return Ok(());
            };
            let other_active = self.classes[c_idx].bindings[b_idx]
                .subs
                .iter()
                .any(|s| !Arc::ptr_eq(s, target) && s.is_active());
            if other_active {
                self.classes[c_idx].bindings[b_idx]
                    .subs
                    .retain(|s| !Arc::ptr_eq(s, target));
                continue;
            }
            // Check if any OTHER binding on this same class also lost its last active sub for `target`.
            let owner = env
                .new_local_ref(&self.classes[c_idx].class)
                .map_err(|e| map_local_jni_error(env, e))?;
            let res = self.apply_class(backend, env, c_idx, &owner);
            env.delete_local_ref(owner);
            if !res? {
                for binding in &mut self.classes[c_idx].bindings {
                    binding.subs.retain(|s| !Arc::ptr_eq(s, target));
                }
                self.classes[c_idx].bindings.retain(HookBinding::is_active);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn acquire_timing_binding(
    backend: &Backend,
    env: &mut Env<'_>,
    owner: &JClass<'_>,
    runtime_name: &str,
    key: HookKey,
    method_name: &str,
    method_desc: &str,
    extra1: &str,
    extra2: &str,
) -> Result<()> {
    let mut registry = lock_registry();
    let (c_idx, created) = registry.ensure_class_entry(backend, env, owner, runtime_name)?;
    if let Some(binding) = registry.classes[c_idx]
        .bindings
        .iter_mut()
        .find(|b| b.key == key)
    {
        let had_active = binding.is_active();
        binding.timing_owners += 1;
        if had_active {
            return Ok(());
        }
    } else {
        registry.classes[c_idx].bindings.push(HookBinding {
            key,
            method_name: method_name.to_owned(),
            method_desc: method_desc.to_owned(),
            extra1: extra1.to_owned(),
            extra2: extra2.to_owned(),
            generation: 0,
            timing_owners: 1,
            subs: Vec::new(),
        });
    }

    if let Err(err) = registry.apply_class(backend, env, c_idx, owner) {
        if created {
            let removed = registry.classes.swap_remove(c_idx);
            drop(removed.class);
        } else if let Some(b) = registry.classes[c_idx]
            .bindings
            .iter_mut()
            .find(|b| b.key == key)
        {
            b.timing_owners = b.timing_owners.saturating_sub(1);
            if !b.is_active() {
                registry.classes[c_idx]
                    .bindings
                    .retain(HookBinding::is_active);
            }
        }
        return Err(err);
    }
    Ok(())
}

pub(crate) fn release_timing_binding(
    backend: &Backend,
    env: &mut Env<'_>,
    owner: &JClass<'_>,
    key: HookKey,
) -> Result<()> {
    let mut registry = lock_registry();
    let Some(c_idx) = registry.find_class_index(env, owner)? else {
        return Ok(());
    };
    let Some(b_idx) = registry.classes[c_idx]
        .bindings
        .iter()
        .position(|b| b.key == key)
    else {
        return Ok(());
    };
    if registry.classes[c_idx].bindings[b_idx].timing_owners == 0 {
        return Ok(());
    }
    registry.classes[c_idx].bindings[b_idx].timing_owners -= 1;
    if registry.classes[c_idx].bindings[b_idx].is_active() {
        return Ok(());
    }
    match registry.apply_class(backend, env, c_idx, owner) {
        Ok(false) => {
            registry.classes[c_idx]
                .bindings
                .retain(HookBinding::is_active);
            Ok(())
        }
        Ok(true) => Ok(()),
        Err(err) => {
            if c_idx < registry.classes.len() && b_idx < registry.classes[c_idx].bindings.len() {
                registry.classes[c_idx].bindings[b_idx].timing_owners += 1;
            }
            Err(err)
        }
    }
}

#[allow(dead_code)] // Used by HookHost artifact/matrix verification.
pub(crate) fn verify_hooks_install_restore(
    backend: &Backend,
    env: &mut Env<'_>,
    members: &MemberCache,
) -> Result<()> {
    let mut targets = vec![
        HookTarget::Observe(ObserveKind::PreTick),
        HookTarget::Observe(ObserveKind::Tick),
        HookTarget::Observe(ObserveKind::Frame),
        HookTarget::FrameTickGuard,
        HookTarget::Intercept(InterceptKind::EntityMotion),
        HookTarget::Intercept(InterceptKind::TeleportEntity),
        HookTarget::Intercept(InterceptKind::MoveEntity),
        HookTarget::Intercept(InterceptKind::MovePlayerSend),
    ];
    if members.is_symbol_in_version(InterceptKind::EntityPositionSync.symbol()) {
        targets.push(HookTarget::Intercept(InterceptKind::EntityPositionSync));
    }
    let lifecycle = Arc::new(LifecycleControl::fake_for_tests());
    let mut registry = lock_registry();
    registry.acquire_native_user(env)?;
    let mut installed = Vec::new();
    let res = (|| -> Result<()> {
        for target in targets {
            let symbol = target.symbol();
            let method = members
                .selection()
                .method(&symbol.parse().expect("catalog method"))
                .map_err(|source| BridgeError::Mapping {
                    symbol: symbol.into(),
                    source,
                })?;
            let owner = members.class_by_runtime_name(env, method.owner)?;
            let (c_idx, created) =
                registry.ensure_class_entry(backend, env, &owner, method.owner)?;
            let generation = NEXT_GENERATION.fetch_add(1, Ordering::Relaxed);
            let sub = Arc::new(SubEntry {
                active: AtomicBool::new(true),
                targets: Mutex::new(vec![(generation, target)]),
                packet_kinds: Vec::new(),
                lifecycle: lifecycle.clone(),
                backend: Weak::new(),
                members: Weak::new(),
                packets: None,
                hooks: Weak::new(),
                callback: Mutex::new(Callback::PreTick(Box::new(|| {}))),
                errors: Mutex::new(VecDeque::new()),
                state: Mutex::new(SubState {
                    in_flight: 0,
                    running_thread: None,
                    restored: false,
                }),
                idle: Condvar::new(),
            });
            registry.classes[c_idx].bindings.push(HookBinding {
                key: target.hook_key(),
                method_name: method.runtime_name.to_owned(),
                method_desc: method.descriptor.clone(),
                extra1: target.extra1(),
                extra2: String::new(),
                generation,
                timing_owners: 0,
                subs: vec![sub.clone()],
            });
            let apply_res = registry.apply_class(backend, env, c_idx, &owner);
            env.delete_local_ref(owner);
            if let Err(err) = apply_res {
                if created && c_idx < registry.classes.len() {
                    let removed = registry.classes.swap_remove(c_idx);
                    drop(removed.class);
                } else if c_idx < registry.classes.len() {
                    for b in &mut registry.classes[c_idx].bindings {
                        b.subs.retain(|s| !Arc::ptr_eq(s, &sub));
                    }
                    registry.classes[c_idx]
                        .bindings
                        .retain(HookBinding::is_active);
                }
                return Err(err);
            }
            installed.push(sub);
        }
        Ok(())
    })();
    let mut cleanup_err = None;
    for sub in installed {
        sub.deactivate();
        if let Err(err) = registry.remove_subscription(backend, env, &sub)
            && cleanup_err.is_none()
        {
            cleanup_err = Some(err);
        }
    }
    if let Err(err) = registry.release_native_user(env)
        && cleanup_err.is_none()
    {
        cleanup_err = Some(err);
    }
    res?;
    if let Some(err) = cleanup_err {
        return Err(err);
    }
    Ok(())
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
        let _admit = self.admit()?;
        let Some(members_arc) = self.members_arc() else {
            return Err(BridgeError::Disconnected);
        };
        let members_arc = members_arc.clone();
        let backend = self.backend.clone();
        let lifecycle = self.lifecycle.clone();
        let session_hooks = self.hooks.clone();

        let mut resolved_methods = Vec::with_capacity(targets.len());
        for &target in &targets {
            let symbol = target.symbol();
            let method = members_arc
                .selection()
                .method(&symbol.parse().expect("catalog method"))
                .map_err(|source| BridgeError::Mapping {
                    symbol: symbol.into(),
                    source,
                })?;
            resolved_methods.push((target, method));
        }

        let entry = self.with_members(move |env, members| {
            let mut registry = lock_registry();
            let acquire_native = {
                let state = session_hooks
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                if state.closed {
                    return Err(BridgeError::Disconnected);
                }
                !state.native_acquired
            };
            if acquire_native {
                registry.acquire_native_user(env)?;
                session_hooks
                    .state
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .native_acquired = true;
            }

            let entry = SubEntry::new(
                packet_kinds,
                lifecycle.clone(),
                &backend,
                &members_arc,
                packets,
                &session_hooks,
                callback,
            );

            let mut target_gens = Vec::with_capacity(resolved_methods.len());
            let mut dirty_classes: Vec<usize> = Vec::new();
            let mut applied_classes: Vec<usize> = Vec::new();
            let mut created_classes: Vec<Global<JClass<'static>>> = Vec::new();

            let install_res = (|| -> Result<()> {
                for &(target, ref method) in &resolved_methods {
                    let owner = members.class_by_runtime_name(env, method.owner)?;
                    let ensured = registry.ensure_class_entry(&backend, env, &owner, method.owner);
                    env.delete_local_ref(owner);
                    let (c_idx, created) = ensured?;
                    if created {
                        let local = env
                            .new_local_ref(&registry.classes[c_idx].class)
                            .map_err(|e| map_local_jni_error(env, e))?;
                        let g = env
                            .new_global_ref(&local)
                            .map_err(|e| map_local_jni_error(env, e))?;
                        env.delete_local_ref(local);
                        created_classes.push(g);
                    }
                    let key = target.hook_key();
                    let existing_gen = registry.classes[c_idx]
                        .bindings
                        .iter()
                        .find(|b| b.key == key && b.is_active())
                        .map(|b| b.generation);

                    let (generation, needs_retransform) = match existing_gen {
                        Some(gen_id) => (gen_id, false),
                        None => (NEXT_GENERATION.fetch_add(1, Ordering::Relaxed), true),
                    };
                    target_gens.push((generation, target));

                    if let Some(binding) = registry.classes[c_idx]
                        .bindings
                        .iter_mut()
                        .find(|b| b.key == key)
                    {
                        binding.generation = generation;
                        binding.extra1 = target.extra1();
                        binding.subs.push(entry.clone());
                    } else {
                        registry.classes[c_idx].bindings.push(HookBinding {
                            key,
                            method_name: method.runtime_name.to_owned(),
                            method_desc: method.descriptor.clone(),
                            extra1: target.extra1(),
                            extra2: String::new(),
                            generation,
                            timing_owners: 0,
                            subs: vec![entry.clone()],
                        });
                    }
                    if needs_retransform && !dirty_classes.contains(&c_idx) {
                        dirty_classes.push(c_idx);
                    }
                }

                for &c_idx in &dirty_classes {
                    let owner = env
                        .new_local_ref(&registry.classes[c_idx].class)
                        .map_err(|e| map_local_jni_error(env, e))?;
                    let res = registry.apply_class(&backend, env, c_idx, &owner);
                    env.delete_local_ref(owner);
                    res?;
                    applied_classes.push(c_idx);
                }
                Ok(())
            })();

            if let Err(err) = install_res {
                entry.deactivate();
                // Drop newly-created classes that were never retransformed so cleanup doesn't retry them.
                for cls in created_classes {
                    let mut was_applied = false;
                    for &c_idx in &applied_classes {
                        if env
                            .is_same_object(&registry.classes[c_idx].class, &cls)
                            .unwrap_or(false)
                        {
                            was_applied = true;
                            break;
                        }
                    }
                    if !was_applied
                        && let Some(pos) = registry
                            .classes
                            .iter()
                            .position(|c| env.is_same_object(&c.class, &cls).unwrap_or(false))
                    {
                        let removed = registry.classes.swap_remove(pos);
                        drop(removed.class);
                    }
                }
                let _ = registry.remove_subscription(&backend, env, &entry);
                return Err(err);
            }

            *entry.targets.lock().unwrap_or_else(|e| e.into_inner()) = target_gens;

            let mut sh_state = session_hooks
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if sh_state.closed {
                drop(sh_state);
                entry.deactivate();
                let _ = registry.remove_subscription(&backend, env, &entry);
                entry.mark_restored();
                return Err(BridgeError::Disconnected);
            }
            add_active_sub(entry.clone());
            sh_state.subs.push(entry.clone());
            Ok(entry)
        })?;

        Ok(Subscription { entry })
    }
}

fn add_active_sub(entry: Arc<SubEntry>) {
    let targets = entry
        .targets
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut map = ACTIVE_SUBS.lock().unwrap_or_else(|e| e.into_inner());
    for (gen_id, target) in targets {
        if let Some(active_key) = target.active_key() {
            map.entry((gen_id, active_key))
                .or_default()
                .push(entry.clone());
        }
    }
}

fn remove_active_sub(entry: &SubEntry) {
    let targets = entry
        .targets
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut map = ACTIVE_SUBS.lock().unwrap_or_else(|e| e.into_inner());
    for (gen_id, target) in targets {
        if let Some(active_key) = target.active_key() {
            let key = (gen_id, active_key);
            if let Some(list) = map.get_mut(&key) {
                list.retain(|item| !std::ptr::eq(Arc::as_ptr(item), entry));
                if list.is_empty() {
                    map.remove(&key);
                }
            }
        }
    }
}

extern "system" fn native_observe(
    _: *mut sys::JNIEnv,
    _: sys::jclass,
    generation: sys::jlong,
    kind_code: sys::jint,
    partial: sys::jfloat,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let Some(kind) = ObserveKind::from_code(kind_code) else {
            return;
        };
        let subs = SubEntry::snapshot_target(generation, HookTarget::Observe(kind));
        if subs.is_empty() {
            return;
        }
        for sub in subs {
            if !sub.is_active() {
                continue;
            }
            let (Some(backend), Some(members)) = (sub.backend.upgrade(), sub.members.upgrade())
            else {
                continue;
            };
            let Ok(_op_guard) = sub.lifecycle.admit() else {
                continue;
            };
            let should_run = backend.with_env(|env| {
                Ok((|| {
                    let mut game = Mapped {
                        env,
                        members: &members,
                    };
                    let client = game.client()?;
                    if !game.on_game_thread(&client)? {
                        return Ok(false);
                    }
                    if kind != ObserveKind::Tick {
                        let level = game.field_object(&client, "minecraft.client.level")?;
                        let player = game.field_object(&client, "minecraft.client.player")?;
                        if level.is_null() || player.is_null() {
                            return Ok(false);
                        }
                    }
                    Ok(true)
                })())
            });
            let deliver = match should_run {
                Ok(Ok(true)) => true,
                Ok(Ok(false)) => false,
                Ok(Err(err)) | Err(err) => {
                    sub.push_error(err);
                    false
                }
            };
            if !deliver {
                continue;
            }
            let Some(_cb_guard) = sub.enter_callback() else {
                continue;
            };
            sub.invoke(partial);
        }
    }));
}

fn rewrite_bytes(env: &mut Env<'_>, original: &[u8], specs: &[String]) -> Result<Vec<u8>> {
    let transform = bootstrap_class(env, TRANSFORM, include_bytes!("BridgeTransform.class"))?;
    let advice = bootstrap_class(
        env,
        TRANSFORM_ADVICE,
        include_bytes!("BridgeTransform$HookAdvice.class"),
    )?;
    let spec_cls = bootstrap_class(
        env,
        TRANSFORM_SPEC,
        include_bytes!("BridgeTransform$Spec.class"),
    )?;
    let result = (|| {
        let bytes = env.byte_array_from_slice(original)?;
        let spec_array = env.new_object_array(
            i32::try_from(specs.len()).map_err(|_| errors::Error::WrongJValueType("", ""))?,
            jstr(c"java/lang/String"),
            JObject::null(),
        )?;
        for (i, spec) in specs.iter().enumerate() {
            let s = env.new_string(spec)?;
            spec_array.set_element(env, i, &s)?;
            env.delete_local_ref(s);
        }
        let output = env
            .call_static_method(
                &transform,
                jstr(c"rewrite"),
                msig("([B[Ljava/lang/String;)[B").method_signature(),
                &[(&bytes).into(), (&spec_array).into()],
            )?
            .l()?;
        let output = env.cast_local::<JByteArray>(output)?;
        env.convert_byte_array(&output)
    })()
    .map_err(|e| map_local_jni_error(env, e));
    env.delete_local_ref(spec_cls);
    env.delete_local_ref(advice);
    env.delete_local_ref(transform);
    result
}

pub(crate) fn bootstrap_class<'local>(
    env: &mut Env<'local>,
    name: &'static CStr,
    bytes: &[u8],
) -> Result<JClass<'local>> {
    let class = match load_class(
        env,
        &JObject::null(),
        name.to_str().expect("ASCII class name"),
    ) {
        Ok(class) => return Ok(class),
        Err(jvm_link::Error::Operation(error)) => map_local_jni_error(env, error),
        Err(error) => map_jvm_error(error),
    };
    match class {
        BridgeError::Java { ref class, .. } if class == "java.lang.ClassNotFoundException" => {}
        error => return Err(error),
    }
    env.define_class(Some(jstr(name)), JClassLoader::null(), bytes)
        .map_err(|error| map_local_jni_error(env, error))
}

fn open_jvmti(backend: &Backend) -> Result<JvmtiSession<'_>> {
    let mut session = backend.jvmti_session()?;
    let mut caps = JvmtiCapabilities::default();
    caps.set_can_retransform_classes(true);
    session.open(&caps).map_err(map_jvm_error)?;
    Ok(session)
}

// Only the initiating thread explicitly retransforms this one class. Initial loads and
// retransforms initiated on other threads must never receive this class's replacement.
fn capture(session: &mut JvmtiSession<'_>, class: &JClass<'_>, name: &str) -> Result<Vec<u8>> {
    let name = name.as_bytes().to_owned();
    let caller = thread::current().id();
    let original = Arc::new(Mutex::new(None));
    let captured = original.clone();
    session
        .enable_class_file_load_hook(move |event| {
            if event.redefining
                && caller == thread::current().id()
                && event.name.is_none_or(|value| value.to_bytes() == name)
            {
                let bytes = event.bytes.to_vec();
                *captured.lock().unwrap() = Some(bytes.clone());
                // A byte-identical replacement makes HotSpot cache the retransformation
                // baseline instead of recreating a different constant pool on each pass.
                return Some(bytes);
            }
            None
        })
        .map_err(map_jvm_error)?;
    let result = session.retransform_classes(&[class]).map_err(map_jvm_error);
    session
        .disable_class_file_load_hook()
        .map_err(map_jvm_error)?;
    result?;
    original
        .lock()
        .unwrap()
        .take()
        .ok_or_else(|| BridgeError::Jvm {
            message: "JVMTI did not supply the hook class".into(),
        })
}

fn replace(
    session: &mut JvmtiSession<'_>,
    class: &JClass<'_>,
    name: &str,
    original: &[u8],
    replacement: Vec<u8>,
) -> Result<()> {
    let name = name.as_bytes().to_owned();
    let original = original.to_vec();
    let caller = thread::current().id();
    let replacement = Arc::new(Mutex::new(Some(replacement)));
    let pending = replacement.clone();
    session
        .enable_class_file_load_hook(move |event| {
            if !event.redefining
                || caller != thread::current().id()
                || event.name.is_some_and(|value| value.to_bytes() != name)
                || event.bytes != original
            {
                return None;
            }
            pending.lock().unwrap().take()
        })
        .map_err(map_jvm_error)?;
    let retransform_res = session.retransform_classes(&[class]).map_err(map_jvm_error);
    let disable_res = session
        .disable_class_file_load_hook()
        .map_err(map_jvm_error);
    retransform_res?;
    disable_res?;
    if replacement.lock().unwrap().is_some() {
        return Err(BridgeError::Jvm {
            message: "JVMTI hook class changed during installation".into(),
        });
    }
    Ok(())
}

fn lock_registry() -> std::sync::MutexGuard<'static, ClassRegistry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "subscription callback panicked".to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscription_types_are_send_and_sync() {
        fn check<T: Send + Sync>() {}
        check::<Subscription>();
        check::<GameTick>();
        check::<Frame>();
    }

    #[test]
    fn error_queue_is_bounded_and_fifo() {
        let lifecycle = Arc::new(LifecycleControl::fake_for_tests());
        let backend = Arc::new(Backend::Fake(
            crate::session::tests::FakeBackend::new_for_tests(),
        ));
        let members = Weak::new();
        let entry = Arc::new(SubEntry {
            active: AtomicBool::new(true),
            targets: Mutex::new(vec![(1, HookTarget::Observe(ObserveKind::Tick))]),
            packet_kinds: Vec::new(),
            lifecycle,
            backend: Arc::downgrade(&backend),
            members,
            packets: None,
            hooks: Weak::new(),
            callback: Mutex::new(Callback::PreTick(Box::new(|| {}))),
            errors: Mutex::new(VecDeque::new()),
            state: Mutex::new(SubState {
                in_flight: 0,
                running_thread: None,
                restored: false,
            }),
            idle: Condvar::new(),
        });
        for i in 0..20 {
            entry.push_error(BridgeError::Jvm {
                message: format!("err-{i}"),
            });
        }
        let mut drained = Vec::new();
        while let Some(err) = entry.take_error() {
            if let BridgeError::Jvm { message } = err {
                drained.push(message);
            }
        }
        assert_eq!(drained.len(), MAX_SUBSCRIPTION_ERRORS);
        assert_eq!(drained.first().unwrap(), "err-4");
        assert_eq!(drained.last().unwrap(), "err-19");
    }

    #[test]
    fn self_unsubscribe_does_not_deadlock_while_in_flight() {
        let lifecycle = Arc::new(LifecycleControl::fake_for_tests());
        let backend = Arc::new(Backend::Fake(
            crate::session::tests::FakeBackend::new_for_tests(),
        ));
        let sub_slot: Arc<Mutex<Option<Subscription>>> = Arc::new(Mutex::new(None));
        let sub_slot_cb = sub_slot.clone();
        let entry = Arc::new(SubEntry {
            active: AtomicBool::new(true),
            targets: Mutex::new(vec![(99, HookTarget::Observe(ObserveKind::PreTick))]),
            packet_kinds: Vec::new(),
            lifecycle,
            backend: Arc::downgrade(&backend),
            members: Weak::new(),
            packets: None,
            hooks: Weak::new(),
            callback: Mutex::new(Callback::PreTick(Box::new(move || {
                if let Some(sub) = sub_slot_cb.lock().unwrap().as_ref() {
                    sub.entry.mark_restored();
                    sub.unsubscribe().unwrap();
                }
            }))),
            errors: Mutex::new(VecDeque::new()),
            state: Mutex::new(SubState {
                in_flight: 0,
                running_thread: None,
                restored: false,
            }),
            idle: Condvar::new(),
        });
        *sub_slot.lock().unwrap() = Some(Subscription {
            entry: entry.clone(),
        });
        let guard = entry.enter_callback().unwrap();
        entry.invoke(0.0);
        drop(guard);
        assert!(!entry.is_active());
    }

    #[test]
    fn reentrant_callback_is_rejected_and_recorded() {
        let lifecycle = Arc::new(LifecycleControl::fake_for_tests());
        let backend = Arc::new(Backend::Fake(
            crate::session::tests::FakeBackend::new_for_tests(),
        ));
        let hooks = Arc::new(SessionHooks::default());
        let entry = Arc::new(SubEntry {
            active: AtomicBool::new(true),
            targets: Mutex::new(vec![(100, HookTarget::Observe(ObserveKind::Tick))]),
            packet_kinds: Vec::new(),
            lifecycle,
            backend: Arc::downgrade(&backend),
            members: Weak::new(),
            packets: None,
            hooks: Arc::downgrade(&hooks),
            callback: Mutex::new(Callback::PreTick(Box::new(|| {}))),
            errors: Mutex::new(VecDeque::new()),
            state: Mutex::new(SubState {
                in_flight: 0,
                running_thread: None,
                restored: false,
            }),
            idle: Condvar::new(),
        });
        hooks.state.lock().unwrap().subs.push(entry.clone());

        let outer = entry.enter_callback().expect("first entry succeeds");
        assert!(entry.enter_callback().is_none());
        let err = entry.take_error().expect("re-entry records error");
        assert!(err.to_string().contains("re-entrant"));
        drop(outer);

        entry.mark_restored();
        hooks.remove_restored(&entry);
        assert!(hooks.state.lock().unwrap().subs.is_empty());
    }
}
