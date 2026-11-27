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
        atomic::{AtomicI64, Ordering},
        mpsc,
    },
    time::Duration,
};

const START_TIMEOUT: Duration = Duration::from_secs(5);
const QUEUE_LIMIT: usize = 64;
type Job = Box<dyn FnOnce() + Send>;
static JOBS: LazyLock<Mutex<HashMap<i64, Job>>> = LazyLock::new(Mutex::default);
static NEXT_ID: AtomicI64 = AtomicI64::new(1);

#[derive(Default)]
pub(crate) struct Dispatcher {
    task_class: Mutex<Option<Global<JClass<'static>>>>,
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
                let job = Pending::new(Box::new(move || {
                    let result = backend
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
                        .and_then(|result| result);
                    let _ = send.send(result);
                }))?;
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

    pub(crate) fn release(&self, backend: &Backend) -> Result<()> {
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
}

struct Pending(i64);

impl Pending {
    fn new(job: Job) -> Result<Self> {
        let mut jobs = JOBS.lock().unwrap_or_else(|error| error.into_inner());
        if jobs.len() >= QUEUE_LIMIT {
            return Err(BridgeError::GameThreadUnavailable);
        }
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        jobs.insert(id, job);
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

extern "system" fn complete(_: *mut sys::JNIEnv, _: sys::jclass, id: sys::jlong) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let job = JOBS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&id);
        if let Some(job) = job {
            job();
        }
    }));
}
