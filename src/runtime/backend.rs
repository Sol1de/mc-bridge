use crate::{BridgeError, Result};
use jvm_link::jni::{self, Env};
#[cfg(test)]
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::{
    thread,
    time::{Duration, Instant},
};

/// How long `close` waits for other threads' `jvm-link` scopes to end.
const OTHER_SCOPES_GRACE: Duration = Duration::from_secs(1);

type ResourceCleanup = Box<dyn FnMut(&Backend) -> Result<()> + Send>;

/// Tracks resources acquired during partial initialization so failures roll them back in LIFO order.
#[derive(Default)]
pub(crate) struct InitResources {
    items: Vec<ResourceCleanup>,
}

impl InitResources {
    pub(crate) fn push(&mut self, release: impl FnMut(&Backend) -> Result<()> + Send + 'static) {
        self.items.push(Box::new(release));
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(crate) fn append(&mut self, other: &mut Self) {
        self.items.append(&mut other.items);
    }

    /// Releases resources in LIFO order, keeping any failed resource and remaining ones for retry.
    pub(crate) fn release_retryable(&mut self, backend: &Backend) -> Result<()> {
        while let Some(mut release) = self.items.pop() {
            if let Err(error) = release(backend) {
                self.items.push(release);
                return Err(error);
            }
        }
        Ok(())
    }

    /// Best-effort LIFO release for failed initialization (no `Session` exists to retry).
    pub(crate) fn release_best_effort(&mut self, backend: &Backend) -> Option<BridgeError> {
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
    Fake(FakeBackend),
}

impl Backend {
    pub(crate) fn jvmti_session(&self) -> Result<jvm_link::JvmtiSession<'_>> {
        match self {
            Self::Jvm(connection) => connection.jvmti_session().map_err(map_jvm_error),
            #[cfg(test)]
            Self::Fake(_) => Err(BridgeError::GameThreadUnavailable),
        }
    }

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
            Self::Jvm(connection) => {
                // jvm-link refuses to close while any other thread of this JVM is attached by
                // jvm-link, even through another connection; such scopes are ending, so retry.
                let deadline = Instant::now() + OTHER_SCOPES_GRACE;
                loop {
                    match connection.close() {
                        Err(jvm_link::Error::CleanupPending { owners })
                            if !owners.contains(&thread::current().id())
                                && Instant::now() < deadline =>
                        {
                            thread::sleep(Duration::from_millis(1));
                        }
                        result => return result.map_err(map_jvm_error),
                    }
                }
            }
            #[cfg(test)]
            Self::Fake(fake) => fake.close(),
        }
    }

    /// Drop-time cleanup: for `Jvm`, let `jvm_link::Connection::drop` run instead of
    /// calling `close()`, which would consume and discard any retained unwind cleanup error.
    pub(crate) fn close_on_drop(&self) {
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
pub(crate) struct FakeBackend {
    events: Arc<Mutex<Vec<&'static str>>>,
    close_failures_remaining: AtomicUsize,
    closed: AtomicBool,
}

#[cfg(test)]
impl FakeBackend {
    pub(crate) fn new_for_tests() -> Self {
        Self::new(Arc::new(Mutex::new(Vec::new())))
    }

    pub(crate) fn new(events: Arc<Mutex<Vec<&'static str>>>) -> Self {
        Self {
            events,
            close_failures_remaining: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
        }
    }

    pub(crate) fn with_close_failures(
        events: Arc<Mutex<Vec<&'static str>>>,
        failures: usize,
    ) -> Self {
        Self {
            events,
            close_failures_remaining: AtomicUsize::new(failures),
            closed: AtomicBool::new(false),
        }
    }

    pub(crate) fn close(&self) -> Result<()> {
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
