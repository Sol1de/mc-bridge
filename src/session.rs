use crate::dispatch::Dispatcher;
use crate::hooks::SessionHooks;
use crate::mapped::Mapped;
use crate::packets::{SessionPackets, release_all_on_disconnect};
use crate::timing_hooks::TimingHooks;
use crate::world::WorldCache;
use crate::{BridgeError, Environment, Result, environment, members::MemberCache};
use jvm_link::jni::{
    self, Env,
    objects::{JClass, JObject},
};
use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread::ThreadId,
    time::{Duration, Instant},
};

const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Connection lifecycle state of a [`Session`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// Session is initialized and ready for operations.
    Connected,
    /// Disconnect started (or cleanup needs retry); new operations are rejected.
    Disconnecting,
    /// Session resources and the borrowed `jvm-link` connection are closed.
    Disconnected,
}

/// Signed-in launcher account exposed by [`Session::user`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserInfo {
    pub name: String,
    /// Java UUID bits in standard high-to-low order.
    pub uuid: u128,
}

/// Entry point for borrowing the host JVM and opening a Minecraft [`Session`].
pub struct Bridge;

impl Bridge {
    /// Borrows the existing Java 21 host JVM through `jvm-link`, detects the Minecraft
    /// environment, selects the matching `mc-mappings` profile, proves `minecraft.client`
    /// loads from the game classloader, and opens a [`Session`].
    ///
    /// Never creates or destroys a JVM, and never installs a parallel attach mechanism.
    /// On partial initialization failure, any already-acquired session resources and the
    /// borrowed `jvm-link` connection are cleaned up before returning `Err`.
    ///
    /// Reconnection after failure or [`Session::disconnect`] is always explicit via a
    /// new call to `Bridge::connect`.
    ///
    /// # Safety
    /// The host must keep its JVM and `jvm.dll` alive until [`Session::disconnect`]
    /// returns `Ok(())` and the returned [`Session`] is dropped. If `connect`,
    /// `disconnect`, or `Drop` leaves `jvm-link` cleanup pending (for example after a
    /// cleanup error or dropping a `Session` without a successful `disconnect`), the
    /// host must keep the JVM and `jvm.dll` alive until that cleanup completes (or
    /// process exit).
    pub unsafe fn connect() -> Result<Session> {
        let connection = match unsafe { jvm_link::Connection::connect_existing() } {
            Ok(connection) => connection,
            Err(jvm_link::Error::ConnectionFailed { source, connection }) => {
                let root = map_jvm_error(*source);
                if let Err(close_error) = connection.close() {
                    return Err(BridgeError::Jvm {
                        message: format!(
                            "connect failed ({root}); cleanup also failed: {close_error}"
                        ),
                    });
                }
                return Err(root);
            }
            Err(error) => return Err(map_jvm_error(error)),
        };

        Session::initialize(Backend::Jvm(connection), |backend, resources| {
            let detected = backend.with_env(|env| Ok(environment::detect_and_prove(env)))??;
            Ok(SessionContext::from_detected(detected, resources))
        })
    }
}

type ResourceCleanup = Box<dyn FnMut(&Backend) -> Result<()> + Send>;

pub(crate) struct SessionContext {
    environment: Environment,
    members: Option<Arc<MemberCache>>,
}

impl SessionContext {
    fn from_detected(
        detected: environment::DetectedSession,
        resources: &mut InitResources,
    ) -> Self {
        let members = Arc::new(MemberCache::new(
            detected.selection,
            detected.game_class_loader,
        ));
        let members_for_cleanup = members.clone();
        resources.push(move |backend| {
            if members_for_cleanup.is_destroyed() {
                return Ok(());
            }
            // Drop cached JClass and ClassLoader Globals inside a jvm-link scope so native
            // threads never trigger a parallel JNI attach.
            backend.with_env(|env| {
                members_for_cleanup.destroy_in_env(env);
                Ok(())
            })
        });
        Self {
            environment: detected.environment,
            members: Some(members),
        }
    }

    #[cfg(test)]
    fn fake() -> Self {
        Self {
            environment: Environment {
                minecraft_version: "1.21".to_owned(),
                launcher: mc_mappings::Launcher::Standard,
                loader: mc_mappings::Loader::None,
            },
            members: None,
        }
    }
}

/// Owned Minecraft session backed by a borrowed `jvm-link` connection.
pub struct Session {
    pub(crate) lifecycle: Arc<LifecycleControl>,
    pub(crate) backend: Arc<Backend>,
    context: SessionContext,
    pub(crate) dispatcher: Arc<Dispatcher>,
    pub(crate) world_cache: Arc<Mutex<WorldCache>>,
    pub(crate) timing_hooks: Arc<TimingHooks>,
    pub(crate) hooks: Arc<SessionHooks>,
    pub(crate) packets: Arc<SessionPackets>,
}

pub(crate) struct LifecycleControl {
    lifecycle: Mutex<Lifecycle>,
    drained: Condvar,
}

impl LifecycleControl {
    fn new(resources: InitResources) -> Arc<Self> {
        Arc::new(Self {
            lifecycle: Mutex::new(Lifecycle {
                state: SessionState::Connected,
                active_threads: Vec::new(),
                disconnecting: false,
                resources,
            }),
            drained: Condvar::new(),
        })
    }

    #[allow(dead_code)]
    pub(crate) fn fake_for_tests() -> Self {
        Self {
            lifecycle: Mutex::new(Lifecycle {
                state: SessionState::Connected,
                active_threads: Vec::new(),
                disconnecting: false,
                resources: InitResources::default(),
            }),
            drained: Condvar::new(),
        }
    }

    pub(crate) fn admit(self: &Arc<Self>) -> Result<OperationGuard> {
        let mut lifecycle = self.lock();
        if lifecycle.state != SessionState::Connected {
            return Err(BridgeError::Disconnected);
        }
        let thread = std::thread::current().id();
        lifecycle.active_threads.push(thread);
        Ok(OperationGuard(self.clone(), thread))
    }

    fn lock(&self) -> MutexGuard<'_, Lifecycle> {
        self.lifecycle.lock().unwrap_or_else(|e| e.into_inner())
    }
}

struct Lifecycle {
    state: SessionState,
    active_threads: Vec<ThreadId>,
    disconnecting: bool,
    /// Session-owned cleanup hooks released in reverse acquisition order before `close()`.
    resources: InitResources,
}

struct InitGuard<'a> {
    backend: &'a Backend,
    resources: InitResources,
    armed: bool,
}

impl Drop for InitGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.resources.release_best_effort(self.backend);
            self.backend.close_on_drop();
        }
    }
}

impl Session {
    pub(crate) fn initialize<F>(backend: Backend, init: F) -> Result<Self>
    where
        F: FnOnce(&Backend, &mut InitResources) -> Result<SessionContext>,
    {
        let mut guard = InitGuard {
            backend: &backend,
            resources: InitResources::default(),
            armed: true,
        };
        let context = match init(guard.backend, &mut guard.resources) {
            Ok(context) => context,
            Err(error) => {
                let release_error = guard.resources.release_best_effort(guard.backend);
                guard.armed = false;
                let close_error = guard.backend.close().err();
                return match (release_error, close_error) {
                    (None, None) => Err(error),
                    (Some(rel), None) => Err(BridgeError::Jvm {
                        message: format!(
                            "initialization failed ({error}); resource cleanup also failed: {rel}"
                        ),
                    }),
                    (None, Some(cls)) => Err(BridgeError::Jvm {
                        message: format!(
                            "initialization failed ({error}); cleanup also failed: {cls}"
                        ),
                    }),
                    (Some(rel), Some(cls)) => Err(BridgeError::Jvm {
                        message: format!(
                            "initialization failed ({error}); resource cleanup failed ({rel}); close failed: {cls}"
                        ),
                    }),
                };
            }
        };
        guard.armed = false;
        let mut resources = std::mem::take(&mut guard.resources);
        drop(guard);
        let dispatcher = Arc::new(Dispatcher::default());
        let world_cache = Arc::new(Mutex::new(WorldCache::default()));
        let timing_hooks = Arc::new(TimingHooks::default());
        let hooks = Arc::new(SessionHooks::default());
        let arc_backend = Arc::new(backend);
        let packets = SessionPackets::new(
            &arc_backend,
            context.members.as_ref(),
            &dispatcher,
            &hooks,
        );
        if let Some(members) = &context.members {
            // LIFO release order: subscriptions, packets, timing hooks, dispatcher, world cache, member cache and JVM.
            let world_cache = world_cache.clone();
            resources.push(move |backend| {
                backend.with_env(|_| {
                    *world_cache
                        .lock()
                        .unwrap_or_else(|error| error.into_inner()) = WorldCache::default();
                    Ok(())
                })
            });
            let dispatcher = dispatcher.clone();
            resources.push(move |backend| dispatcher.release(backend));
            let timing = timing_hooks.clone();
            let members = members.clone();
            resources.push(move |backend| timing.release(backend, &members));
            let session_packets = packets.clone();
            resources.push(move |backend| {
                session_packets.discard_all(backend);
                Ok(())
            });
            let session_hooks = hooks.clone();
            resources.push(move |backend| session_hooks.release(backend));
        }
        Ok(Self {
            backend: arc_backend,
            context,
            dispatcher,
            world_cache,
            timing_hooks,
            hooks,
            packets,
            lifecycle: LifecycleControl::new(resources),
        })
    }

    /// Detected Minecraft environment for this session (local metadata, no game call).
    pub fn environment(&self) -> &Environment {
        &self.context.environment
    }

    /// Reads the signed-in account name and UUID on the game thread (works on any screen).
    pub fn user(&self) -> Result<UserInfo> {
        self.with_game_thread(|env, members, client| {
            let mut game = Mapped { env, members };
            let user = game.call_object(client, "minecraft.client.get_user")?;
            let name = game.call_object(&user, "minecraft.user.get_name")?;
            let uuid = game.call_object(&user, "minecraft.user.get_profile_id")?;
            Ok(UserInfo {
                name: game.string(name)?,
                uuid: crate::player::read_uuid(&mut game, &uuid)?,
            })
        })
    }

    /// Selected `mc-mappings` profile for this session.
    #[allow(dead_code)] // Used by upcoming domain operations and the Java 21 technical host.
    pub(crate) fn selection(&self) -> Option<mc_mappings::Selection<'static>> {
        self.context.members.as_ref().map(|m| m.selection())
    }

    pub(crate) fn members_arc(&self) -> Option<&Arc<MemberCache>> {
        self.context.members.as_ref()
    }

    /// Current lifecycle state of this session.
    pub fn state(&self) -> SessionState {
        self.lock().state
    }

    /// Returns `true` only while the session is [`SessionState::Connected`].
    pub fn is_connected(&self) -> bool {
        self.state() == SessionState::Connected
    }

    /// Runs an operation on the game thread, inline when already on that thread.
    pub fn run_on_game_thread<T: Send + 'static>(
        &self,
        operation: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T> {
        self.with_game_thread(move |_, _, _| Ok(operation()))
    }

    pub(crate) fn with_game_thread<T: Send + 'static>(
        &self,
        operation: impl for<'local> FnOnce(
            &mut Env<'local>,
            &MemberCache,
            &JObject<'local>,
        ) -> Result<T>
        + Send
        + 'static,
    ) -> Result<T> {
        let _guard = self.admit()?;
        let members = self
            .context
            .members
            .as_ref()
            .ok_or(BridgeError::Disconnected)?;
        self.dispatcher.run(&self.backend, members, operation)
    }

    /// Stops bridge activities, releases session-owned resources, and closes the borrowed
    /// `jvm-link` connection.
    ///
    /// Order: rejects new operations, closes submissions and cancels queued tasks, drains
    /// in-flight operations, removes native entry points and waits for their exit, frees
    /// caches/references, then closes `jvm-link`.
    ///
    /// Idempotent once [`SessionState::Disconnected`]. If an operation fails to drain in
    /// time (or `disconnect` is called re-entrantly from an active operation), another
    /// disconnect is in progress, a resource fails to release, or `jvm-link` cleanup fails,
    /// the session stays in [`SessionState::Disconnecting`] (unload not allowed) and
    /// `disconnect` may be retried.
    ///
    /// Later operations on this session return [`BridgeError::Disconnected`].
    /// To reconnect, call [`Bridge::connect`] explicitly.
    pub fn disconnect(&self) -> Result<()> {
        self.disconnect_with_timeout(DRAIN_TIMEOUT)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn disconnect_with_timeout(&self, timeout: Duration) -> Result<()> {
        let mut guard = {
            let mut lifecycle = self.lock();
            if lifecycle.state == SessionState::Disconnected {
                return Ok(());
            }
            lifecycle.state = SessionState::Disconnecting;
            if lifecycle.disconnecting {
                return Err(BridgeError::Jvm {
                    message: "session busy (disconnect already in progress)".to_owned(),
                });
            }
            lifecycle.disconnecting = true;
            DisconnectGuard {
                session: self,
                resources: InitResources::default(),
            }
        };

        // Close dispatcher submissions and wake any queued (not-yet-started) tasks with Cancelled.
        self.dispatcher.close();

        {
            let current = std::thread::current().id();
            let deadline = Instant::now() + timeout;
            let mut lifecycle = self.lock();
            while !lifecycle.active_threads.is_empty() {
                if lifecycle.active_threads.contains(&current) {
                    return Err(BridgeError::Jvm {
                        message: format!(
                            "session busy ({} active operation(s))",
                            lifecycle.active_threads.len()
                        ),
                    });
                }
                let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(BridgeError::Jvm {
                        message: format!(
                            "session busy ({} active operation(s))",
                            lifecycle.active_threads.len()
                        ),
                    });
                };
                let (next, wait_result) = self
                    .lifecycle
                    .drained
                    .wait_timeout(lifecycle, remaining)
                    .unwrap_or_else(|e| e.into_inner());
                lifecycle = next;
                if wait_result.timed_out() && !lifecycle.active_threads.is_empty() {
                    return Err(BridgeError::Jvm {
                        message: format!(
                            "session busy ({} active operation(s))",
                            lifecycle.active_threads.len()
                        ),
                    });
                }
            }
            guard.resources = std::mem::take(&mut lifecycle.resources);
        }

        if let Some(members) = &self.context.members {
            release_all_on_disconnect(&self.packets, &self.dispatcher, &self.backend, members)?;
        }

        // Release native entry points, then caches/globals while the connection is still open.
        guard.resources.release_retryable(&self.backend)?;

        self.backend.close()?;
        self.lock().state = SessionState::Disconnected;
        Ok(())
    }

    /// Runs a crate-internal JNI operation inside a `jvm-link` scope while connected.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn with_env<T>(
        &self,
        operation: impl for<'local> FnOnce(&mut Env<'local>) -> jvm_link::Result<T>,
    ) -> Result<T> {
        let _guard = self.admit()?;
        self.backend.with_env(operation)
    }

    /// Runs a crate-internal JNI operation with access to this session's [`MemberCache`].
    #[allow(dead_code)] // Used by upcoming domain operations and the Java 21 technical host.
    pub(crate) fn with_members<T>(
        &self,
        operation: impl for<'local> FnOnce(&mut Env<'local>, &MemberCache) -> Result<T>,
    ) -> Result<T> {
        let _guard = self.admit()?;
        let Some(members) = self.context.members.as_ref() else {
            return Err(BridgeError::Disconnected);
        };
        self.backend.with_env(|env| Ok(operation(env, members)))?
    }

    /// Invalidates cached class globals and member IDs for this session while keeping it connected.
    #[allow(dead_code)] // Used by cache invalidation paths and the Java 21 technical host.
    pub(crate) fn invalidate_member_cache(&self) -> Result<()> {
        self.with_members(|env, members| members.invalidate_in_env(env))
    }

    /// Runs a crate-internal JNI operation with a local reference to the discovered game
    /// `ClassLoader`, usable from both Java and native threads.
    #[allow(dead_code)] // Used by upcoming domain operations and the Java 21 technical host.
    pub(crate) fn with_game_class_loader<T>(
        &self,
        operation: impl for<'local> FnOnce(&mut Env<'local>, &JObject<'local>) -> jvm_link::Result<T>,
    ) -> Result<T> {
        self.with_members(|env, members| {
            let local_loader = members.local_class_loader(env)?;
            let result = operation(env, &local_loader);
            env.delete_local_ref(local_loader);
            match result {
                Ok(value) => Ok(value),
                Err(jvm_link::Error::Operation(jni_err)) => {
                    Err(environment::map_local_jni_error(env, jni_err))
                }
                Err(other) => Err(map_jvm_error(other)),
            }
        })
    }

    /// Loads a class by slash-separated JVM internal name through the discovered game
    /// classloader inside a JNI scope (works from unattached native threads).
    #[allow(dead_code)] // Used by upcoming domain operations and the Java 21 technical host.
    pub(crate) fn with_loaded_class<T>(
        &self,
        internal_name: &str,
        operation: impl for<'local> FnOnce(&mut Env<'local>, JClass<'local>) -> jvm_link::Result<T>,
    ) -> Result<T> {
        self.with_game_class_loader(|env, loader| {
            let cls = environment::load_class(env, loader, internal_name)?;
            operation(env, cls)
        })
    }

    pub(crate) fn admit(&self) -> Result<OperationGuard> {
        self.lifecycle.admit()
    }

    fn lock(&self) -> MutexGuard<'_, Lifecycle> {
        self.lifecycle.lock()
    }
}

pub(crate) struct OperationGuard(Arc<LifecycleControl>, ThreadId);

impl Drop for OperationGuard {
    fn drop(&mut self) {
        let mut lifecycle = self.0.lock();
        if let Some(pos) = lifecycle.active_threads.iter().position(|id| *id == self.1) {
            lifecycle.active_threads.swap_remove(pos);
        }
        if lifecycle.active_threads.is_empty() {
            self.0.drained.notify_all();
        }
    }
}

struct DisconnectGuard<'a> {
    session: &'a Session,
    resources: InitResources,
}

impl Drop for DisconnectGuard<'_> {
    fn drop(&mut self) {
        let mut lifecycle = self.session.lock();
        if !self.resources.items.is_empty() {
            lifecycle.resources.items.append(&mut self.resources.items);
        }
        lifecycle.disconnecting = false;
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let mut lifecycle = self.lifecycle.lock();
        if lifecycle.state == SessionState::Disconnected {
            return;
        }
        lifecycle.state = SessionState::Disconnecting;
        self.dispatcher.close();
        let resources = std::mem::take(&mut lifecycle.resources);
        drop(lifecycle);
        let mut guard = InitGuard {
            backend: &self.backend,
            resources,
            armed: true,
        };
        let _ = guard.resources.release_best_effort(guard.backend);
        guard.armed = false;
        guard.backend.close_on_drop();
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("state", &self.state())
            .field("environment", &self.context.environment)
            .finish()
    }
}

/// Tracks resources acquired during partial initialization so failures roll them back in LIFO order.
#[derive(Default)]
pub(crate) struct InitResources {
    items: Vec<ResourceCleanup>,
}

impl InitResources {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn push(&mut self, release: impl FnMut(&Backend) -> Result<()> + Send + 'static) {
        self.items.push(Box::new(release));
    }

    /// Releases resources in LIFO order, keeping any failed resource and remaining ones for retry.
    fn release_retryable(&mut self, backend: &Backend) -> Result<()> {
        while let Some(mut release) = self.items.pop() {
            if let Err(error) = release(backend) {
                self.items.push(release);
                return Err(error);
            }
        }
        Ok(())
    }

    /// Best-effort LIFO release for failed initialization (no `Session` exists to retry).
    fn release_best_effort(&mut self, backend: &Backend) -> Option<BridgeError> {
        let mut first_error = None;
        while let Some(mut release) = self.items.pop() {
            if let Err(error) = release(backend)
                && first_error.is_none()
            {
                first_error = Some(error);
            }
        }
        first_error
    }
}

pub(crate) enum Backend {
    Jvm(jvm_link::Connection),
    #[cfg(test)]
    Fake(tests::FakeBackend),
}

impl Backend {
    pub(crate) fn jvmti_session(&self) -> Result<jvm_link::JvmtiSession<'_>> {
        match self {
            Self::Jvm(connection) => connection.jvmti_session().map_err(map_jvm_error),
            #[cfg(test)]
            Self::Fake(_) => Err(BridgeError::GameThreadUnavailable),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn with_env<T>(
        &self,
        operation: impl for<'local> FnOnce(&mut Env<'local>) -> jvm_link::Result<T>,
    ) -> Result<T> {
        match self {
            Self::Jvm(connection) => match connection.with_env(|env| {
                let outcome = operation(env);
                if let Some(throwable) = env.exception_occurred() {
                    env.exception_clear();
                    let (class, message) = describe_throwable(env, &throwable);
                    return Ok(Err(BridgeError::Java { class, message }));
                }
                Ok(outcome.map_err(map_jvm_error))
            }) {
                Ok(result) => result,
                Err(error) => Err(map_jvm_error(error)),
            },
            #[cfg(test)]
            Self::Fake(_) => Err(BridgeError::Jvm {
                message: "fake backend cannot run JNI operations".to_owned(),
            }),
        }
    }

    pub(crate) fn close(&self) -> Result<()> {
        match self {
            Self::Jvm(connection) => connection.close().map_err(map_jvm_error),
            #[cfg(test)]
            Self::Fake(fake) => fake.close(),
        }
    }

    /// Drop-time cleanup: for `Jvm`, let `jvm_link::Connection::drop` run instead of
    /// calling `close()`, which would consume and discard any retained unwind cleanup error.
    fn close_on_drop(&self) {
        match self {
            Self::Jvm(_) => {}
            #[cfg(test)]
            Self::Fake(fake) => {
                let _ = fake.close();
            }
        }
    }
}

pub(crate) fn map_jvm_error(error: jvm_link::Error) -> BridgeError {
    match error {
        jvm_link::Error::Closing | jvm_link::Error::Closed => BridgeError::Disconnected,
        // shortcut: only reachable if jvm-link itself throws outside Backend::with_env
        // (e.g. connect_existing validation), where no open jvm-link scope exists to inspect
        // or delete the Global<JThrowable>; upgrade if jvm-link returns owned exception info.
        jvm_link::Error::JavaException { .. } => BridgeError::Java {
            class: "java.lang.Throwable".to_owned(),
            message: None,
        },
        other => BridgeError::Jvm {
            message: other.to_string(),
        },
    }
}

pub(crate) fn describe_throwable(
    env: &mut Env<'_>,
    throwable: &jni::objects::JThrowable<'_>,
) -> (String, Option<String>) {
    let class = env
        .get_object_class(throwable)
        .and_then(|cls| cls.get_name(env))
        .and_then(|name| name.try_to_string(env))
        .unwrap_or_else(|_| {
            env.exception_clear();
            "java.lang.Throwable".to_owned()
        });
    let message = throwable
        .get_message(env)
        .and_then(|msg| (!msg.is_null()).then(|| msg.try_to_string(env)).transpose())
        .unwrap_or_else(|_| {
            env.exception_clear();
            None
        });
    (class, message)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    pub(crate) struct FakeBackend {
        events: Arc<Mutex<Vec<&'static str>>>,
        close_failures_remaining: AtomicUsize,
        closed: AtomicBool,
    }

    impl FakeBackend {
        pub(crate) fn new_for_tests() -> Self {
            Self::new(Arc::new(Mutex::new(Vec::new())))
        }

        fn new(events: Arc<Mutex<Vec<&'static str>>>) -> Self {
            Self {
                events,
                close_failures_remaining: AtomicUsize::new(0),
                closed: AtomicBool::new(false),
            }
        }

        fn with_close_failures(events: Arc<Mutex<Vec<&'static str>>>, failures: usize) -> Self {
            Self {
                events,
                close_failures_remaining: AtomicUsize::new(failures),
                closed: AtomicBool::new(false),
            }
        }

        pub(super) fn close(&self) -> Result<()> {
            if self.closed.load(Ordering::SeqCst) {
                return Ok(());
            }
            let remaining = self.close_failures_remaining.load(Ordering::SeqCst);
            if remaining > 0 {
                self.close_failures_remaining
                    .store(remaining - 1, Ordering::SeqCst);
                self.events.lock().unwrap().push("close_err");
                return Err(BridgeError::Jvm {
                    message: "cleanup pending".to_owned(),
                });
            }
            self.closed.store(true, Ordering::SeqCst);
            self.events.lock().unwrap().push("close_ok");
            Ok(())
        }
    }

    #[test]
    fn session_is_send_and_sync() {
        fn check<T: Send + Sync>() {}
        check::<Session>();
        check::<Environment>();
        check::<UserInfo>();
        check::<BridgeError>();
    }

    #[test]
    fn connect_without_host_jvm_fails_without_creating_vm() {
        let err = unsafe { Bridge::connect() }.unwrap_err();
        assert!(matches!(err, BridgeError::Jvm { .. }));
    }

    #[test]
    fn successful_init_and_idempotent_disconnect_release_resources_before_close() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e1 = events.clone();
        let e2 = events.clone();

        let session =
            Session::initialize(Backend::Fake(FakeBackend::new(events.clone())), |_, r| {
                r.push(move |_| {
                    e1.lock().unwrap().push("release_1");
                    Ok(())
                });
                r.push(move |_| {
                    e2.lock().unwrap().push("release_2");
                    Ok(())
                });
                Ok(SessionContext::fake())
            })
            .unwrap();

        assert_eq!(session.state(), SessionState::Connected);
        assert!(session.is_connected());
        assert_eq!(session.environment().minecraft_version, "1.21");
        assert!(session.admit().is_ok());

        session.disconnect().unwrap();
        assert_eq!(session.state(), SessionState::Disconnected);
        assert!(!session.is_connected());
        assert_eq!(
            *events.lock().unwrap(),
            vec!["release_2", "release_1", "close_ok"]
        );

        // Idempotent disconnect and no false usability afterwards.
        session.disconnect().unwrap();
        assert!(matches!(
            session.with_env(|_| Ok(())),
            Err(BridgeError::Disconnected)
        ));
        assert_eq!(
            *events.lock().unwrap(),
            vec!["release_2", "release_1", "close_ok"]
        );
    }

    #[test]
    fn partial_init_failure_cleans_up_acquired_resources_and_closes_connection() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e1 = events.clone();
        let e2 = events.clone();

        let result =
            Session::initialize(Backend::Fake(FakeBackend::new(events.clone())), |_, r| {
                r.push(move |_| {
                    e1.lock().unwrap().push("release_1");
                    Ok(())
                });
                r.push(move |_| {
                    e2.lock().unwrap().push("release_2");
                    Ok(())
                });
                Err(BridgeError::Java {
                    class: "java.lang.ClassNotFoundException".to_owned(),
                    message: Some("net.minecraft.client.Minecraft".to_owned()),
                })
            });

        assert!(matches!(
            result,
            Err(BridgeError::Java { ref class, .. }) if class == "java.lang.ClassNotFoundException"
        ));
        assert_eq!(
            *events.lock().unwrap(),
            vec!["release_2", "release_1", "close_ok"]
        );
    }

    #[test]
    fn partial_init_panic_cleans_up_acquired_resources_and_closes_connection() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e1 = events.clone();
        let e2 = events.clone();

        let panicked = std::panic::catch_unwind(|| {
            let _ = Session::initialize(Backend::Fake(FakeBackend::new(events.clone())), |_, r| {
                r.push(move |_| {
                    e1.lock().unwrap().push("release_1");
                    Ok(())
                });
                r.push(move |_| {
                    e2.lock().unwrap().push("release_2");
                    Ok(())
                });
                panic!("unexpected init panic");
            });
        });

        assert!(panicked.is_err());
        assert_eq!(
            *events.lock().unwrap(),
            vec!["release_2", "release_1", "close_ok"]
        );
    }

    #[test]
    fn partial_init_failure_surfaces_close_cleanup_error() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e1 = events.clone();

        let err = Session::initialize(
            Backend::Fake(FakeBackend::with_close_failures(events.clone(), 1)),
            |_, r| {
                r.push(move |_| {
                    e1.lock().unwrap().push("release_1");
                    Ok(())
                });
                Err(BridgeError::Jvm {
                    message: "step failed".to_owned(),
                })
            },
        )
        .unwrap_err();

        match err {
            BridgeError::Jvm { message } => {
                assert!(message.contains("step failed"), "{message}");
                assert!(message.contains("cleanup pending"), "{message}");
            }
            other => panic!("expected combined Jvm error, got {other:?}"),
        }
        assert_eq!(*events.lock().unwrap(), vec!["release_1", "close_err"]);
    }

    #[test]
    fn partial_init_failure_surfaces_resource_cleanup_error_after_releasing_earlier_resources() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e1 = events.clone();
        let e2 = events.clone();

        let err = Session::initialize(Backend::Fake(FakeBackend::new(events.clone())), |_, r| {
            r.push(move |_| {
                e1.lock().unwrap().push("release_1");
                Ok(())
            });
            r.push(move |_| {
                e2.lock().unwrap().push("release_2_err");
                Err(BridgeError::Jvm {
                    message: "release 2 failed".to_owned(),
                })
            });
            Err(BridgeError::Jvm {
                message: "step failed".to_owned(),
            })
        })
        .unwrap_err();

        match err {
            BridgeError::Jvm { message } => {
                assert!(message.contains("step failed"), "{message}");
                assert!(message.contains("release 2 failed"), "{message}");
            }
            other => panic!("expected combined Jvm error, got {other:?}"),
        }
        assert_eq!(
            *events.lock().unwrap(),
            vec!["release_2_err", "release_1", "close_ok"]
        );
    }

    #[test]
    fn disconnect_while_busy_rejects_new_ops_and_retries_cleanly() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e1 = events.clone();

        let session =
            Session::initialize(Backend::Fake(FakeBackend::new(events.clone())), |_, r| {
                r.push(move |_| {
                    e1.lock().unwrap().push("release_1");
                    Ok(())
                });
                Ok(SessionContext::fake())
            })
            .unwrap();

        let active = session.admit().unwrap();
        assert!(matches!(session.disconnect(), Err(BridgeError::Jvm { .. })));
        assert_eq!(session.state(), SessionState::Disconnecting);
        assert!(!session.is_connected());
        assert!(matches!(
            session.with_env(|_| Ok(())),
            Err(BridgeError::Disconnected)
        ));
        // Resources must not be released while an operation is still in flight.
        assert!(events.lock().unwrap().is_empty());

        drop(active);
        session.disconnect().unwrap();
        assert_eq!(session.state(), SessionState::Disconnected);
        assert_eq!(*events.lock().unwrap(), vec!["release_1", "close_ok"]);
    }

    #[test]
    fn disconnect_drains_in_flight_operation_from_another_thread() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e1 = events.clone();

        let session =
            Session::initialize(Backend::Fake(FakeBackend::new(events.clone())), |_, r| {
                r.push(move |_| {
                    e1.lock().unwrap().push("release_1");
                    Ok(())
                });
                Ok(SessionContext::fake())
            })
            .unwrap();

        let entered = Arc::new(Barrier::new(2));
        let b_entered = entered.clone();
        std::thread::scope(|threads| {
            let s = &session;
            threads.spawn(move || {
                let _active = s.admit().unwrap();
                b_entered.wait();
                std::thread::sleep(Duration::from_millis(25));
            });

            entered.wait();
            session.disconnect().unwrap();
        });

        assert_eq!(session.state(), SessionState::Disconnected);
        assert_eq!(*events.lock().unwrap(), vec!["release_1", "close_ok"]);
    }

    #[test]
    fn disconnect_timeout_keeps_disconnecting_and_retries_after_operation_exits() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e1 = events.clone();

        let session =
            Session::initialize(Backend::Fake(FakeBackend::new(events.clone())), |_, r| {
                r.push(move |_| {
                    e1.lock().unwrap().push("release_1");
                    Ok(())
                });
                Ok(SessionContext::fake())
            })
            .unwrap();

        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let b_entered = entered.clone();
        let b_release = release.clone();

        std::thread::scope(|threads| {
            let s = &session;
            threads.spawn(move || {
                let _active = s.admit().unwrap();
                b_entered.wait();
                b_release.wait();
            });

            entered.wait();
            let err = session
                .disconnect_with_timeout(Duration::from_millis(20))
                .unwrap_err();
            assert!(matches!(err, BridgeError::Jvm { .. }));
            assert_eq!(session.state(), SessionState::Disconnecting);
            assert!(matches!(
                session.with_env(|_| Ok(())),
                Err(BridgeError::Disconnected)
            ));
            assert!(events.lock().unwrap().is_empty());

            release.wait();
        });

        session.disconnect().unwrap();
        assert_eq!(session.state(), SessionState::Disconnected);
        assert_eq!(*events.lock().unwrap(), vec!["release_1", "close_ok"]);
    }

    #[test]
    fn concurrent_disconnect_does_not_close_before_resources_finish_releasing() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let entered = Arc::new(Barrier::new(2));
        let proceed = Arc::new(Barrier::new(2));

        let e_release = events.clone();
        let b_entered = entered.clone();
        let b_proceed = proceed.clone();

        let session =
            Session::initialize(Backend::Fake(FakeBackend::new(events.clone())), |_, r| {
                r.push(move |_| {
                    b_entered.wait();
                    b_proceed.wait();
                    e_release.lock().unwrap().push("release_done");
                    Ok(())
                });
                Ok(SessionContext::fake())
            })
            .unwrap();

        std::thread::scope(|threads| {
            let s = &session;
            threads.spawn(move || s.disconnect().unwrap());

            // Wait until the first disconnect is mid-way through releasing resources.
            entered.wait();
            let err = session.disconnect().unwrap_err();
            assert!(matches!(err, BridgeError::Jvm { .. }));
            assert_eq!(session.state(), SessionState::Disconnecting);
            assert!(events.lock().unwrap().is_empty());
            proceed.wait();
        });

        assert_eq!(session.state(), SessionState::Disconnected);
        assert_eq!(*events.lock().unwrap(), vec!["release_done", "close_ok"]);
    }

    #[test]
    fn disconnect_retry_after_resource_cleanup_failure_retries_failed_and_remaining_resources() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e1 = events.clone();
        let e2 = events.clone();
        let mut fail_once = true;

        let session =
            Session::initialize(Backend::Fake(FakeBackend::new(events.clone())), |_, r| {
                r.push(move |_| {
                    e1.lock().unwrap().push("release_1");
                    Ok(())
                });
                r.push(move |_| {
                    if fail_once {
                        fail_once = false;
                        e2.lock().unwrap().push("release_2_err");
                        return Err(BridgeError::Jvm {
                            message: "transient release failure".to_owned(),
                        });
                    }
                    e2.lock().unwrap().push("release_2_ok");
                    Ok(())
                });
                Ok(SessionContext::fake())
            })
            .unwrap();

        assert!(matches!(session.disconnect(), Err(BridgeError::Jvm { .. })));
        assert_eq!(session.state(), SessionState::Disconnecting);
        assert!(!session.is_connected());
        assert!(matches!(
            session.with_env(|_| Ok(())),
            Err(BridgeError::Disconnected)
        ));
        // Close must not run until resource cleanup succeeds.
        assert_eq!(*events.lock().unwrap(), vec!["release_2_err"]);

        session.disconnect().unwrap();
        assert_eq!(session.state(), SessionState::Disconnected);
        assert_eq!(
            *events.lock().unwrap(),
            vec!["release_2_err", "release_2_ok", "release_1", "close_ok"]
        );
    }

    #[test]
    fn disconnect_retry_after_close_failure_keeps_session_unusable() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e1 = events.clone();

        let session = Session::initialize(
            Backend::Fake(FakeBackend::with_close_failures(events.clone(), 1)),
            |_, r| {
                r.push(move |_| {
                    e1.lock().unwrap().push("release_1");
                    Ok(())
                });
                Ok(SessionContext::fake())
            },
        )
        .unwrap();

        assert!(matches!(session.disconnect(), Err(BridgeError::Jvm { .. })));
        assert_eq!(session.state(), SessionState::Disconnecting);
        assert!(!session.is_connected());
        assert!(matches!(
            session.with_env(|_| Ok(())),
            Err(BridgeError::Disconnected)
        ));

        session.disconnect().unwrap();
        assert_eq!(session.state(), SessionState::Disconnected);
        assert_eq!(
            *events.lock().unwrap(),
            vec!["release_1", "close_err", "close_ok"]
        );
    }

    #[test]
    fn explicit_reconnection_creates_new_session_leaving_old_disconnected() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let connect = |ev: Arc<Mutex<Vec<&'static str>>>| {
            Session::initialize(Backend::Fake(FakeBackend::new(ev)), |_, _| {
                Ok(SessionContext::fake())
            })
        };

        let first = connect(events.clone()).unwrap();
        first.disconnect().unwrap();
        assert_eq!(first.state(), SessionState::Disconnected);

        let second = connect(events.clone()).unwrap();
        assert_eq!(second.state(), SessionState::Connected);
        // Old session stays permanently disconnected after explicit reconnection.
        assert_eq!(first.state(), SessionState::Disconnected);
        assert!(matches!(
            first.with_env(|_| Ok(())),
            Err(BridgeError::Disconnected)
        ));

        second.disconnect().unwrap();
        assert_eq!(*events.lock().unwrap(), vec!["close_ok", "close_ok"]);
    }

    #[test]
    fn drop_releases_resources_and_closes_connection() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e1 = events.clone();
        {
            let _session =
                Session::initialize(Backend::Fake(FakeBackend::new(events.clone())), |_, r| {
                    r.push(move |_| {
                        e1.lock().unwrap().push("release_1");
                        Ok(())
                    });
                    Ok(SessionContext::fake())
                })
                .unwrap();
        }
        assert_eq!(*events.lock().unwrap(), vec!["release_1", "close_ok"]);
    }

    #[test]
    fn drop_releases_remaining_resources_and_closes_even_when_one_cleanup_fails() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e1 = events.clone();
        let e2 = events.clone();
        {
            let _session =
                Session::initialize(Backend::Fake(FakeBackend::new(events.clone())), |_, r| {
                    r.push(move |_| {
                        e1.lock().unwrap().push("release_1");
                        Ok(())
                    });
                    r.push(move |_| {
                        e2.lock().unwrap().push("release_2_err");
                        Err(BridgeError::Jvm {
                            message: "cleanup 2 failed".to_owned(),
                        })
                    });
                    Ok(SessionContext::fake())
                })
                .unwrap();
        }
        assert_eq!(
            *events.lock().unwrap(),
            vec!["release_2_err", "release_1", "close_ok"]
        );
    }

    #[test]
    fn cleanup_panic_during_disconnect_preserves_remaining_resources_for_retry() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e1 = events.clone();

        let session =
            Session::initialize(Backend::Fake(FakeBackend::new(events.clone())), |_, r| {
                r.push(move |_| {
                    e1.lock().unwrap().push("release_1");
                    Ok(())
                });
                r.push(|_| panic!("cleanup 2 panicked"));
                Ok(SessionContext::fake())
            })
            .unwrap();

        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = session.disconnect();
        }));
        assert!(panicked.is_err());
        assert_eq!(session.state(), SessionState::Disconnecting);
        assert!(events.lock().unwrap().is_empty());

        session.disconnect().unwrap();
        assert_eq!(session.state(), SessionState::Disconnected);
        assert_eq!(*events.lock().unwrap(), vec!["release_1", "close_ok"]);
    }

    #[test]
    fn cleanup_panic_during_init_rollback_still_releases_earlier_resources() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let e1 = events.clone();

        let panicked = std::panic::catch_unwind(|| {
            let _ = Session::initialize(Backend::Fake(FakeBackend::new(events.clone())), |_, r| {
                r.push(move |_| {
                    e1.lock().unwrap().push("release_1");
                    Ok(())
                });
                r.push(|_| panic!("cleanup 2 panicked"));
                Err(BridgeError::Jvm {
                    message: "step failed".to_owned(),
                })
            });
        });

        assert!(panicked.is_err());
        assert_eq!(*events.lock().unwrap(), vec!["release_1", "close_ok"]);
    }
}
