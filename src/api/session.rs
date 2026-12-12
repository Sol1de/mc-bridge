use crate::{
    BridgeError, Environment, Result,
    runtime::{
        backend::{Backend, InitResources, map_jvm_error},
        dispatch::Dispatcher,
        hooks::{registry::SessionHooks, timing::TimingHooks},
        jni::{mapped::Mapped, members::MemberCache},
        lifecycle::{InitGuard, LifecycleControl, OperationGuard, SessionContext},
        packets::state::{SessionPackets, release_all_on_disconnect},
        probe,
        world_cache::WorldCache,
    },
};
use jvm_link::jni::{Env, objects::JObject};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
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
            let detected = backend.with_env(|env| Ok(probe::detect_and_prove(env)))??;
            Ok(SessionContext::from_detected(detected, resources))
        })
    }
}

/// Owned Minecraft session backed by a borrowed `jvm-link` connection.
pub struct Session {
    pub(crate) lifecycle: Arc<LifecycleControl>,
    context: SessionContext,
    pub(crate) dispatcher: Arc<Dispatcher>,
    pub(crate) world_cache: Arc<Mutex<WorldCache>>,
    pub(crate) timing_hooks: Arc<TimingHooks>,
    pub(crate) hooks: Arc<SessionHooks>,
    pub(crate) packets: Arc<SessionPackets>,
    // Last field so `jvm_link::Connection` drops after every field holding JNI refs.
    pub(crate) backend: Arc<Backend>,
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
        let packets =
            SessionPackets::new(&arc_backend, context.members.as_ref(), &dispatcher, &hooks);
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
            let dispatcher_for_release = dispatcher.clone();
            resources.push(move |backend| dispatcher_for_release.release(backend));
            let timing = timing_hooks.clone();
            let members = members.clone();
            let dispatcher_for_timing = dispatcher.clone();
            let backend_for_timing = Arc::downgrade(&arc_backend);
            resources.push(move |backend| {
                let backend_arc = backend_for_timing
                    .upgrade()
                    .ok_or(BridgeError::Disconnected)?;
                timing.release(
                    backend,
                    &members,
                    Some((&dispatcher_for_timing, &backend_arc, &members)),
                )
            });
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
            let name = game.string(name)?;
            if game.legacy() {
                // `Session.getPlayerID`: the UUID as hex, with or without dashes.
                let id = game.call_object(&user, "minecraft.user.get_player_id")?;
                let id = game.string(id)?;
                let uuid = parse_uuid(&id).ok_or_else(|| BridgeError::Jvm {
                    message: format!("invalid player id: {id}"),
                })?;
                return Ok(UserInfo { name, uuid });
            }
            let uuid = game.call_object(&user, "minecraft.user.get_profile_id")?;
            Ok(UserInfo {
                name,
                uuid: crate::api::player::read_uuid(&mut game, &uuid)?,
            })
        })
    }

    /// Selected `mc-mappings` profile for this session.
    #[allow(dead_code)] // Used only by the Java 21 technical host.
    pub(crate) fn selection(&self) -> Option<mc_mappings::Selection<'static>> {
        self.context.members.as_ref().map(|m| m.selection())
    }

    pub(crate) fn members_arc(&self) -> Option<&Arc<MemberCache>> {
        self.context.members.as_ref()
    }

    /// Current lifecycle state of this session.
    pub fn state(&self) -> SessionState {
        self.lifecycle.state()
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

    pub(crate) fn disconnect_with_timeout(&self, timeout: Duration) -> Result<()> {
        let Some(mut guard) = self.lifecycle.begin_disconnect()? else {
            return Ok(());
        };

        // Close dispatcher submissions and wake any queued (not-yet-started) tasks with Cancelled.
        self.dispatcher.close();

        guard.resources = self.lifecycle.drain_and_take_resources(timeout)?;

        if let Some(members) = &self.context.members {
            release_all_on_disconnect(&self.packets, &self.dispatcher, &self.backend, members)?;
        }

        // Release native entry points, then caches/globals while the connection is still open.
        guard.resources.release_retryable(&self.backend)?;

        self.backend.close()?;
        self.lifecycle.set_disconnected();
        Ok(())
    }

    /// Runs a crate-internal JNI operation inside a `jvm-link` scope while connected.
    #[cfg_attr(not(test), allow(dead_code))] // Used only by tests and the Java 21 technical host.
    pub(crate) fn with_env<T>(
        &self,
        operation: impl for<'local> FnOnce(&mut Env<'local>) -> jvm_link::Result<T>,
    ) -> Result<T> {
        let _guard = self.admit()?;
        self.backend.with_env(operation)
    }

    /// Runs a crate-internal JNI operation with access to this session's [`MemberCache`].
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

    pub(crate) fn admit(&self) -> Result<OperationGuard> {
        self.lifecycle.admit()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let Some(resources) = self.lifecycle.take_for_drop() else {
            return;
        };
        self.dispatcher.close();
        // Like disconnect, deliver held packets before discard_all drops them.
        if let Some(members) = &self.context.members {
            let _ =
                release_all_on_disconnect(&self.packets, &self.dispatcher, &self.backend, members);
        }
        let mut guard = InitGuard {
            backend: &self.backend,
            resources,
            armed: true,
        };
        let _ = guard.resources.release_best_effort(guard.backend);
        self.dispatcher.clear_task_class(guard.backend);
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

fn parse_uuid(id: &str) -> Option<u128> {
    let hex = id.replace('-', "");
    (hex.len() == 32 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| u128::from_str_radix(&hex, 16).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::backend::FakeBackend;
    use std::sync::{Arc, Barrier};

    #[test]
    fn legacy_player_ids_parse_with_or_without_dashes() {
        let uuid = 0x069a79f444e94726a5befca90e38aaf5;
        assert_eq!(parse_uuid("069a79f444e94726a5befca90e38aaf5"), Some(uuid));
        assert_eq!(
            parse_uuid("069a79f4-44e9-4726-a5be-fca90e38aaf5"),
            Some(uuid)
        );
        assert_eq!(parse_uuid("Player123"), None);
        assert_eq!(parse_uuid("+69a79f444e94726a5befca90e38aaf5"), None);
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
