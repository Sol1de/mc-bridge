use crate::{
    BridgeError, Environment, Result,
    api::session::SessionState,
    runtime::{
        backend::{Backend, InitResources},
        jni::members::MemberCache,
        probe::DetectedSession,
    },
};
use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread::ThreadId,
    time::{Duration, Instant},
};

pub(crate) struct SessionContext {
    pub(crate) environment: Environment,
    pub(crate) members: Option<Arc<MemberCache>>,
}

impl SessionContext {
    pub(crate) fn from_detected(detected: DetectedSession, resources: &mut InitResources) -> Self {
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
    pub(crate) fn fake() -> Self {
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

pub(crate) struct LifecycleControl {
    lifecycle: Mutex<Lifecycle>,
    drained: Condvar,
}

impl LifecycleControl {
    pub(crate) fn new(resources: InitResources) -> Arc<Self> {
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

    pub(crate) fn state(&self) -> SessionState {
        self.lock().state
    }

    pub(crate) fn set_disconnected(&self) {
        self.lock().state = SessionState::Disconnected;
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

    pub(crate) fn begin_disconnect(&self) -> Result<Option<DisconnectGuard<'_>>> {
        let mut lifecycle = self.lock();
        if lifecycle.state == SessionState::Disconnected {
            return Ok(None);
        }
        lifecycle.state = SessionState::Disconnecting;
        if lifecycle.disconnecting {
            return Err(BridgeError::Jvm {
                message: "session busy (disconnect already in progress)".to_owned(),
            });
        }
        lifecycle.disconnecting = true;
        Ok(Some(DisconnectGuard {
            control: self,
            resources: InitResources::default(),
        }))
    }

    pub(crate) fn drain_and_take_resources(&self, timeout: Duration) -> Result<InitResources> {
        let current = std::thread::current().id();
        let deadline = Instant::now() + timeout;
        let busy = |active: usize| BridgeError::Jvm {
            message: format!("session busy ({active} active operation(s))"),
        };
        let mut lifecycle = self.lock();
        while !lifecycle.active_threads.is_empty() {
            if lifecycle.active_threads.contains(&current) {
                return Err(busy(lifecycle.active_threads.len()));
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(busy(lifecycle.active_threads.len()));
            };
            let (next, wait_result) = self
                .drained
                .wait_timeout(lifecycle, remaining)
                .unwrap_or_else(|e| e.into_inner());
            lifecycle = next;
            if wait_result.timed_out() && !lifecycle.active_threads.is_empty() {
                return Err(busy(lifecycle.active_threads.len()));
            }
        }
        Ok(std::mem::take(&mut lifecycle.resources))
    }

    pub(crate) fn take_for_drop(&self) -> Option<InitResources> {
        let mut lifecycle = self.lock();
        if lifecycle.state == SessionState::Disconnected {
            return None;
        }
        lifecycle.state = SessionState::Disconnecting;
        Some(std::mem::take(&mut lifecycle.resources))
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

pub(crate) struct InitGuard<'a> {
    pub(crate) backend: &'a Backend,
    pub(crate) resources: InitResources,
    pub(crate) armed: bool,
}

impl Drop for InitGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.resources.release_best_effort(self.backend);
            self.backend.close_on_drop();
        }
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

pub(crate) struct DisconnectGuard<'a> {
    control: &'a LifecycleControl,
    pub(crate) resources: InitResources,
}

impl Drop for DisconnectGuard<'_> {
    fn drop(&mut self) {
        let mut lifecycle = self.control.lock();
        if !self.resources.is_empty() {
            lifecycle.resources.append(&mut self.resources);
        }
        lifecycle.disconnecting = false;
    }
}
