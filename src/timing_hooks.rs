use crate::{
    BridgeError, Result,
    environment::{fsig, jstr, load_class, map_local_jni_error, msig},
    members::MemberCache,
    session::{Backend, describe_throwable, map_jvm_error},
};
use jvm_link::{
    JvmtiCapabilities, JvmtiSession,
    jni::{
        Env,
        objects::{JByteArray, JClass, JClassLoader, JObject, JThrowable},
    },
};
use std::{
    ffi::CStr,
    sync::{Arc, Mutex},
    thread,
};

const STATE: &CStr = c"java/lang/McBridgeTiming";
const TRANSFORM: &CStr = c"jdk/internal/org/objectweb/asm/commons/TimingTransform";
const EXIT: &CStr = c"jdk/internal/org/objectweb/asm/commons/TimingTransform$Exit";
static INSTALLATION: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy)]
pub(crate) enum TimingHook {
    Tick,
    Fov,
}

impl TimingHook {
    fn symbol(self) -> &'static str {
        match self {
            Self::Tick => "minecraft.client.tick",
            Self::Fov => "minecraft.game_renderer.get_fov",
        }
    }
}

#[derive(Default)]
pub(crate) struct TimingHooks(Mutex<[bool; 2]>);

impl TimingHooks {
    pub(crate) fn check_tick_error(&self, env: &mut Env<'_>, members: &MemberCache) -> Result<()> {
        if !self.0.lock().unwrap_or_else(|error| error.into_inner())[TimingHook::Tick as usize] {
            return Ok(());
        }
        let owner = members.class(env, "minecraft.client")?;
        let class = env
            .find_class(jstr(STATE))
            .map_err(|error| map_local_jni_error(env, error))?;
        let state = state_for(env, &class, &owner, c"get")?;
        let failure = (|| {
            let failure = env
                .call_method(
                    &state,
                    jstr(c"takeFailure"),
                    msig("()Ljava/lang/Throwable;").method_signature(),
                    &[],
                )?
                .l()?;
            env.cast_local::<JThrowable>(failure)
        })()
        .map_err(|error| map_local_jni_error(env, error))?;
        if failure.is_null() {
            return Ok(());
        }
        let (class, message) = describe_throwable(env, &failure);
        Err(BridgeError::Java { class, message })
    }

    pub(crate) fn acquire<'local>(
        &self,
        backend: &Backend,
        env: &mut Env<'local>,
        members: &MemberCache,
        hook: TimingHook,
    ) -> Result<JObject<'local>> {
        let _installation = INSTALLATION
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut owned = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let owned = &mut owned[hook as usize];
        let method = members
            .selection()
            .method(&hook.symbol().parse().expect("catalog method"))
            .map_err(|source| BridgeError::Mapping {
                symbol: hook.symbol().into(),
                source,
            })?;
        let owner = members.class_by_runtime_name(env, method.owner)?;
        let state_class = bootstrap_class(env, STATE, include_bytes!("McBridgeTiming.class"))?;
        let state = state_for(env, &state_class, &owner, c"get")?;
        if *owned {
            return Ok(state);
        }
        if !state.is_null() {
            if owners(env, &state)? == 0 {
                return Err(BridgeError::Jvm {
                    message: "timing hook cleanup is pending".into(),
                });
            }
            change_owners(env, &state, 1)?;
            *owned = true;
            return Ok(state);
        }

        let state = state_for(env, &state_class, &owner, c"add")?;
        let result = (|| {
            let mut jvmti = open_jvmti(backend)?;
            let transform =
                bootstrap_class(env, TRANSFORM, include_bytes!("TimingTransform.class"))?;
            bootstrap_class(env, EXIT, include_bytes!("TimingTransform$Exit.class"))?;
            let (level_name, level_desc) = match hook {
                TimingHook::Tick => configure_tick(env, members, &state)?,
                TimingHook::Fov => (JObject::null(), JObject::null()),
            };
            let name = env
                .new_string(method.runtime_name)
                .map_err(|error| map_local_jni_error(env, error))?;
            let descriptor = env
                .new_string(&method.descriptor)
                .map_err(|error| map_local_jni_error(env, error))?;
            let original = capture(&mut jvmti, &owner, method.owner)?;
            let replacement = (|| {
                let bytes = env.byte_array_from_slice(&original)?;
                let output = env.call_static_method(
                    &transform, jstr(c"rewrite"),
                    msig("([BLjava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)[B").method_signature(),
                    &[(&bytes).into(), (&name).into(), (&descriptor).into(), (&level_name).into(), (&level_desc).into()],
                )?.l()?;
                let output = env.cast_local::<JByteArray>(output)?;
                env.convert_byte_array(&output)
            })().map_err(|error| map_local_jni_error(env, error))?;
            replace(&mut jvmti, &owner, method.owner, original, replacement)?;
            change_owners(env, &state, 1)?;
            *owned = true;
            jvmti.close().map_err(map_jvm_error)
        })();
        if result.is_err() && !*owned {
            remove_state(env, &state_class, &owner)?;
        }
        result.map(|()| state)
    }

    pub(crate) fn release(&self, backend: &Backend, members: &MemberCache) -> Result<()> {
        let _installation = INSTALLATION
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut owned = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if !owned.iter().any(|value| *value) {
            return Ok(());
        }
        backend.with_env(|env| {
            Ok((|| {
                let state_class =
                    bootstrap_class(env, STATE, include_bytes!("McBridgeTiming.class"))?;
                for hook in [TimingHook::Tick, TimingHook::Fov] {
                    let owned = &mut owned[hook as usize];
                    if !*owned {
                        continue;
                    }
                    let owner = match hook {
                        TimingHook::Tick => "minecraft.client",
                        TimingHook::Fov => "minecraft.game_renderer",
                    };
                    let owner = members.class(env, owner)?;
                    let state = state_for(env, &state_class, &owner, c"get")?;
                    if owners(env, &state)? <= 1 {
                        env.call_method(
                            &state,
                            jstr(c"deactivate"),
                            msig("()V").method_signature(),
                            &[],
                        )
                        .map_err(|error| map_local_jni_error(env, error))?;
                        let mut jvmti = open_jvmti(backend)?;
                        jvmti
                            .retransform_classes(&[&owner])
                            .map_err(map_jvm_error)?;
                        jvmti.close().map_err(map_jvm_error)?;
                        remove_state(env, &state_class, &owner)?;
                    } else {
                        change_owners(env, &state, -1)?;
                    }
                    *owned = false;
                }
                Ok(())
            })())
        })?
    }
}

fn configure_tick<'local>(
    env: &mut Env<'local>,
    members: &MemberCache,
    state: &JObject<'local>,
) -> Result<(JObject<'local>, JObject<'local>)> {
    let selection = members.selection();
    let method_name = |symbol: &str| {
        selection
            .method(&symbol.parse().expect("catalog method"))
            .map(|method| method.runtime_name)
            .map_err(|source| BridgeError::Mapping {
                symbol: symbol.into(),
                source,
            })
    };
    let symbol = "minecraft.client.level";
    let level_field = selection
        .field(&symbol.parse().expect("catalog field"))
        .map_err(|source| BridgeError::Mapping {
            symbol: symbol.into(),
            source,
        })?;
    let getter = method_name("minecraft.client_level.tick_rate_manager")?;
    let read_rate = method_name("minecraft.tick_rate_manager.tickrate")?;
    let write_rate = method_name("minecraft.tick_rate_manager.set_tick_rate")?;
    let level = members.class(env, "minecraft.client_level")?;
    let manager = members.class(env, "minecraft.tick_rate_manager")?;
    (|| {
        let getter = env.new_string(getter)?;
        let read_rate = env.new_string(read_rate)?;
        let write_rate = env.new_string(write_rate)?;
        env.call_method(
            state, jstr(c"configureTick"),
            msig("(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;Ljava/lang/String;Ljava/lang/String;)V").method_signature(),
            &[(&level).into(), (&getter).into(), (&manager).into(), (&read_rate).into(), (&write_rate).into()],
        )?;
        Ok((env.new_string(level_field.runtime_name)?.into(), env.new_string(&level_field.descriptor)?.into()))
    })().map_err(|error| map_local_jni_error(env, error))
}

fn bootstrap_class<'local>(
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

fn state_for<'local>(
    env: &mut Env<'local>,
    class: &JClass<'local>,
    owner: &JClass<'local>,
    name: &'static CStr,
) -> Result<JObject<'local>> {
    env.call_static_method(
        class,
        jstr(name),
        msig("(Ljava/lang/Class;)Ljava/lang/McBridgeTiming;").method_signature(),
        &[owner.into()],
    )
    .and_then(|value| value.l())
    .map_err(|error| map_local_jni_error(env, error))
}

fn remove_state(env: &mut Env<'_>, class: &JClass<'_>, owner: &JClass<'_>) -> Result<()> {
    env.call_static_method(
        class,
        jstr(c"remove"),
        msig("(Ljava/lang/Class;)V").method_signature(),
        &[owner.into()],
    )
    .map(|_| ())
    .map_err(|error| map_local_jni_error(env, error))
}

fn owners(env: &mut Env<'_>, state: &JObject<'_>) -> Result<i32> {
    env.get_field(state, jstr(c"owners"), fsig("I").field_signature())
        .and_then(|value| value.i())
        .map_err(|error| map_local_jni_error(env, error))
}

fn change_owners(env: &mut Env<'_>, state: &JObject<'_>, delta: i32) -> Result<()> {
    let count = owners(env, state)?;
    env.set_field(
        state,
        jstr(c"owners"),
        fsig("I").field_signature(),
        (count + delta).into(),
    )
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
            message: "JVMTI did not supply the timing hook class".into(),
        })
}

fn replace(
    session: &mut JvmtiSession<'_>,
    class: &JClass<'_>,
    name: &str,
    original: Vec<u8>,
    replacement: Vec<u8>,
) -> Result<()> {
    let name = name.as_bytes().to_owned();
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
    session
        .retransform_classes(&[class])
        .map_err(map_jvm_error)?;
    if replacement.lock().unwrap().is_some() {
        return Err(BridgeError::Jvm {
            message: "JVMTI timing hook class changed during installation".into(),
        });
    }
    Ok(())
}
