use crate::{
    BridgeError, Result,
    environment::{jstr, map_local_jni_error, msig},
    mapped::Mapped,
    members::MemberCache,
    session::Backend,
};
use jvm_link::jni::{
    Env, NativeMethod,
    objects::{JClass, JClassLoader, JObject},
    refs::Global,
    sys,
};
use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};

const START_TIMEOUT: Duration = Duration::from_secs(5);
const QUEUE_LIMIT: usize = 64;
type Job = Box<dyn FnOnce(bool) + Send>;
static JOBS: LazyLock<Mutex<HashMap<i64, (u64, Job)>>> = LazyLock::new(Mutex::default);
static NEXT_ID: AtomicI64 = AtomicI64::new(1);
static NEXT_DISPATCHER_ID: AtomicU64 = AtomicU64::new(1);
static ACTIVE_CALLBACKS: AtomicUsize = AtomicUsize::new(0);

pub(crate) struct Dispatcher {
    id: u64,
    closed: AtomicBool,
    released: AtomicBool,
    task_class: Mutex<Option<Global<JClass<'static>>>>,
}

impl Default for Dispatcher {
    fn default() -> Self {
        Self {
            id: NEXT_DISPATCHER_ID.fetch_add(1, Ordering::Relaxed),
            closed: AtomicBool::new(false),
            released: AtomicBool::new(false),
            task_class: Mutex::new(None),
        }
    }
}

impl Dispatcher {
    pub(crate) fn run<T: Send + 'static>(
        &self,
        backend: &Arc<Backend>,
        members: &Arc<MemberCache>,
        operation: impl for<'local> FnOnce(
            &mut Env<'local>,
            &MemberCache,
            &JObject<'local>,
        ) -> Result<T>
        + Send
        + 'static,
    ) -> Result<T> {
        self.run_inner(backend, members, false, operation)
    }

    pub(crate) fn run_internal<T: Send + 'static>(
        &self,
        backend: &Arc<Backend>,
        members: &Arc<MemberCache>,
        operation: impl for<'local> FnOnce(
            &mut Env<'local>,
            &MemberCache,
            &JObject<'local>,
        ) -> Result<T>
        + Send
        + 'static,
    ) -> Result<T> {
        self.run_inner(backend, members, true, operation)
    }

    fn run_inner<T: Send + 'static>(
        &self,
        backend: &Arc<Backend>,
        members: &Arc<MemberCache>,
        allow_internal: bool,
        operation: impl for<'local> FnOnce(
            &mut Env<'local>,
            &MemberCache,
            &JObject<'local>,
        ) -> Result<T>
        + Send
        + 'static,
    ) -> Result<T> {
        let mut pending = None;
        let immediate = backend.with_env(|env| {
            Ok((|| {
                let mut game = Mapped { env, members };
                let client = game.client()?;
                if game.on_game_thread(&client)? {
                    return operation(game.env, members, &client).map(Some);
                }

                let task_class = self.task_class(game.env)?;
                let backend = backend.clone();
                let members = members.clone();
                let (send, receive) = mpsc::channel();
                let job = Pending::new(
                    self,
                    allow_internal,
                    Box::new(move |run| {
                        let result = if run {
                            backend
                                .with_env(|env| {
                                    Ok((|| {
                                        let mut game = Mapped {
                                            env,
                                            members: &members,
                                        };
                                        let client = game.client()?;
                                        if !game.on_game_thread(&client)? {
                                            return Err(BridgeError::GameThreadUnavailable);
                                        }
                                        operation(game.env, &members, &client)
                                    })())
                                })
                                .and_then(|result| result)
                        } else {
                            Err(BridgeError::Cancelled)
                        };
                        let _ = send.send(result);
                    }),
                )?;
                let id = job.0;
                pending = Some((job, receive));
                let task = game
                    .env
                    .new_object(&task_class, msig("(J)V").method_signature(), &[id.into()])
                    .map_err(|error| map_local_jni_error(game.env, error))?;
                game.execute(&client, &task)?;
                Ok(None)
            })())
        })??;

        if let Some(value) = immediate {
            return Ok(value);
        }
        let (job, receive) = pending.expect("a submitted operation has a result channel");
        match receive.recv_timeout(START_TIMEOUT) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) if job.remove() => {
                Err(BridgeError::GameThreadUnavailable)
            }
            // Once claimed, the operation must finish before releasing the session guard.
            Err(_) => receive
                .recv()
                .unwrap_or(Err(BridgeError::GameThreadUnavailable)),
        }
    }

    fn task_class<'local>(&self, env: &mut Env<'local>) -> Result<JClass<'local>> {
        let mut slot = self
            .task_class
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(class) = slot.as_ref() {
            return env
                .new_local_ref(class)
                .map_err(|error| map_local_jni_error(env, error));
        }
        let result = (|| {
            // A private loader isolates registrations when several sessions share the game loader.
            let urls = env.new_object_array(0, jstr(c"java/net/URL"), JObject::null())?;
            let loader = env.new_object(
                jstr(c"java/net/URLClassLoader"),
                msig("([Ljava/net/URL;Ljava/lang/ClassLoader;)V").method_signature(),
                &[(&urls).into(), (&JObject::null()).into()],
            )?;
            let loader = env.cast_local::<JClassLoader>(loader)?;
            // Regenerate from GameTask.java with javac --release 21 -g:none.
            let class = env.define_class(
                Some(jstr(c"mcbridge/GameTask")),
                &loader,
                include_bytes!("GameTask.class"),
            )?;
            let global = env.new_global_ref(&class)?;
            let complete = unsafe {
                NativeMethod::from_raw_parts(jstr(c"complete"), jstr(c"(J)V"), complete as *mut _)
            };
            unsafe { env.register_native_methods(&class, &[complete]) }?;
            *slot = Some(global);
            Ok(class)
        })();
        result.map_err(|error| map_local_jni_error(env, error))
    }

    /// Closes new submissions on this dispatcher and cancels any queued jobs not yet started.
    pub(crate) fn close(&self) {
        let cancelled: Vec<Job> = {
            let mut jobs = JOBS.lock().unwrap_or_else(|error| error.into_inner());
            self.closed.store(true, Ordering::SeqCst);
            let ids: Vec<i64> = jobs
                .iter()
                .filter_map(|(&id, (owner, _))| (*owner == self.id).then_some(id))
                .collect();
            ids.into_iter()
                .filter_map(|id| jobs.remove(&id).map(|(_, job)| job))
                .collect()
        };
        for job in cancelled {
            job(false);
        }
    }

    #[allow(dead_code)] // Used by technical host tests.
    pub(crate) fn active_callbacks() -> usize {
        ACTIVE_CALLBACKS.load(Ordering::SeqCst)
    }

    pub(crate) fn release(&self, backend: &Backend) -> Result<()> {
        self.released.store(true, Ordering::SeqCst);
        let mut slot = self
            .task_class
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if slot.is_some() {
            backend.with_env(|env| {
                let class = slot.as_ref().expect("registered task class");
                env.call_static_method(
                    class,
                    jstr(c"disable"),
                    msig("()V").method_signature(),
                    &[],
                )?;
                env.unregister_native_methods(class)?;
                slot.take();
                Ok(())
            })?;
        }
        Ok(())
    }

    pub(crate) fn clear_task_class(&self, backend: &Backend) {
        let mut slot = self
            .task_class
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if slot.is_some() {
            let _ = backend.with_env(|_| {
                slot.take();
                Ok(())
            });
        }
    }
}

struct Pending(i64);

impl Pending {
    fn new(dispatcher: &Dispatcher, allow_internal: bool, job: Job) -> Result<Self> {
        let mut jobs = JOBS.lock().unwrap_or_else(|error| error.into_inner());
        if dispatcher.released.load(Ordering::SeqCst)
            || (!allow_internal && dispatcher.closed.load(Ordering::SeqCst))
        {
            return Err(BridgeError::Cancelled);
        }
        if jobs.len() >= QUEUE_LIMIT {
            return Err(BridgeError::GameThreadUnavailable);
        }
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        jobs.insert(id, (dispatcher.id, job));
        Ok(Self(id))
    }

    fn remove(&self) -> bool {
        let job = JOBS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.0);
        job.is_some()
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.remove();
    }
}

struct CallbackGuard;

impl CallbackGuard {
    fn enter() -> Self {
        ACTIVE_CALLBACKS.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for CallbackGuard {
    fn drop(&mut self) {
        ACTIVE_CALLBACKS.fetch_sub(1, Ordering::SeqCst);
    }
}

extern "system" fn complete(_: *mut sys::JNIEnv, _: sys::jclass, id: sys::jlong) {
    let _guard = CallbackGuard::enter();
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let job = JOBS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&id)
            .map(|(_, job)| job);
        if let Some(job) = job {
            job(true);
        }
    }));
}
