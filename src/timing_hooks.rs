use crate::{
    BridgeError, Result,
    bytecode::{
        HookKey, acquire_timing_binding, bootstrap_class, check_owner, release_timing_binding,
    },
    dispatch::Dispatcher,
    environment::{fsig, jstr, map_local_jni_error, msig},
    mapped::Mapped,
    members::MemberCache,
    session::{Backend, describe_throwable},
};
use jvm_link::jni::{
    Env,
    objects::{JClass, JObject, JThrowable},
    signature::Primitive,
};
use mc_mappings::ResolvedMember;
use std::{
    ffi::CStr,
    sync::{Arc, Mutex},
};

pub(crate) const BASE_TICK_RATE: f32 = 20.0;
pub(crate) const BASE_MS_PER_TICK: f32 = 1000.0 / BASE_TICK_RATE;
pub(crate) const MS_PER_TICK: &str = "minecraft.delta_tracker_timer.ms_per_tick";
const STATE: &CStr = c"java/lang/McBridgeTiming";
static TIMING_LOCK: Mutex<()> = Mutex::new(());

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

    fn method(self, members: &MemberCache) -> Result<ResolvedMember<'static>> {
        members
            .selection()
            .method(&self.symbol().parse().expect("catalog method"))
            .map_err(|source| BridgeError::Mapping {
                symbol: self.symbol().into(),
                source,
            })
    }

    /// The class this hook rewrites; its timing state is keyed by it.
    fn owner<'local>(self, env: &mut Env<'local>, members: &MemberCache) -> Result<JClass<'local>> {
        members.class_by_runtime_name(env, self.method(members)?.owner)
    }

    fn hook_key(self) -> HookKey {
        match self {
            Self::Tick => HookKey::TimingTick,
            Self::Fov => HookKey::TimingFov,
        }
    }
}

#[derive(Default)]
struct TimingState {
    owned: [bool; 2],
    reset_timer_pending: bool,
}

#[derive(Default)]
pub(crate) struct TimingHooks(Mutex<TimingState>);

impl TimingHooks {
    pub(crate) fn check_tick_error(&self, env: &mut Env<'_>, members: &MemberCache) -> Result<()> {
        if !self
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .owned[TimingHook::Tick as usize]
        {
            return Ok(());
        }
        let owner = TimingHook::Tick.owner(env, members)?;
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
        let _timing = TIMING_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut state_guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let idx = hook as usize;
        let method = hook.method(members)?;
        let owner = members.class_by_runtime_name(env, method.owner)?;
        if state_guard.owned[idx] {
            // The first acquire defined and build-checked the class; skip that on every read.
            let state_class = env
                .find_class(jstr(STATE))
                .map_err(|error| map_local_jni_error(env, error))?;
            return state_for(env, &state_class, &owner, c"get");
        }
        let state_class = bootstrap_class(env, STATE, include_bytes!("McBridgeTiming.class"))?;
        let state = state_for(env, &state_class, &owner, c"get")?;
        if !state.is_null() {
            check_owner(env)?;
            if owners(env, &state)? == 0 {
                return Err(BridgeError::Jvm {
                    message: "timing hook cleanup is pending".into(),
                });
            }
            change_owners(env, &state, 1)?;
            state_guard.owned[idx] = true;
            return Ok(state);
        }

        let state = state_for(env, &state_class, &owner, c"add")?;
        let mut bound = false;
        let result = (|| {
            let (level_name, level_desc) = match hook {
                TimingHook::Tick => configure_tick(env, members, &state)?,
                TimingHook::Fov => (String::new(), String::new()),
            };
            acquire_timing_binding(
                backend,
                env,
                &owner,
                method.owner,
                hook.hook_key(),
                method.runtime_name,
                &method.descriptor,
                &level_name,
                &level_desc,
            )?;
            bound = true;
            change_owners(env, &state, 1)?;
            state_guard.owned[idx] = true;
            Ok(())
        })();
        if result.is_err() && !state_guard.owned[idx] {
            if bound {
                let _ = release_timing_binding(backend, env, &owner, hook.hook_key());
            }
            let _ = remove_state(env, &state_class, &owner);
        }
        result.map(|()| state)
    }

    pub(crate) fn release(
        &self,
        backend: &Backend,
        members: &MemberCache,
        on_game_thread: Option<(&Arc<Dispatcher>, &Arc<Backend>, &Arc<MemberCache>)>,
    ) -> Result<()> {
        let mut first_error = None;
        if self
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .reset_timer_pending
        {
            let retry_res = match on_game_thread {
                Some((dispatcher, backend_arc, members_arc)) => {
                    dispatcher.run_internal(backend_arc, members_arc, |env, members, client| {
                        reset_timer_if_unowned(env, members, client)
                    })
                }
                None => backend
                    .with_env(|env| {
                        Ok((|| {
                            let client = Mapped { env, members }.client()?;
                            reset_timer_if_unowned(env, members, &client)
                        })())
                    })
                    .and_then(|res| res),
            };
            match retry_res {
                Ok(()) => {
                    self.0
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .reset_timer_pending = false;
                }
                Err(error) => first_error = Some(error),
            }
        }

        for hook in [TimingHook::Tick, TimingHook::Fov] {
            let mut reset_on_game_thread = false;
            {
                let _timing = TIMING_LOCK
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let mut state_guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
                if !state_guard.owned[hook as usize] {
                    continue;
                }
                let done = match backend
                    .with_env(|env| {
                        Ok((|| {
                            let state_class = bootstrap_class(
                                env,
                                STATE,
                                include_bytes!("McBridgeTiming.class"),
                            )?;
                            let owner = hook.owner(env, members)?;
                            let state = state_for(env, &state_class, &owner, c"get")?;
                            if owners(env, &state)? > 1 {
                                change_owners(env, &state, -1)?;
                                return Ok(true);
                            }
                            env.call_method(
                                &state,
                                jstr(c"deactivate"),
                                msig("()V").method_signature(),
                                &[],
                            )
                            .map_err(|error| map_local_jni_error(env, error))?;
                            if let TimingHook::Tick = hook {
                                if on_game_thread.is_some() {
                                    // Drop timing locks before waiting on the game thread.
                                    return Ok(false);
                                }
                                let mut game = Mapped { env, members };
                                let client = game.client()?;
                                reset_timer(&mut game, &client)?;
                            }
                            release_timing_binding(backend, env, &owner, hook.hook_key())?;
                            remove_state(env, &state_class, &owner)?;
                            Ok(true)
                        })())
                    })
                    .and_then(|res| res)
                {
                    Ok(done) => done,
                    Err(error) => {
                        first_error.get_or_insert(error);
                        continue;
                    }
                };
                if done {
                    state_guard.owned[hook as usize] = false;
                } else {
                    reset_on_game_thread = true;
                }
            }
            if reset_on_game_thread {
                let (dispatcher, backend_arc, members_arc) =
                    on_game_thread.expect("game-thread dispatch requested");
                let reset_res =
                    dispatcher.run_internal(backend_arc, members_arc, |env, members, client| {
                        reset_timer(&mut Mapped { env, members }, client)
                    });
                let _timing = TIMING_LOCK
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let mut state_guard = self.0.lock().unwrap_or_else(|error| error.into_inner());
                if state_guard.owned[hook as usize] {
                    match backend
                        .with_env(|env| {
                            Ok((|| {
                                let state_class = bootstrap_class(
                                    env,
                                    STATE,
                                    include_bytes!("McBridgeTiming.class"),
                                )?;
                                let owner = hook.owner(env, members)?;
                                release_timing_binding(backend, env, &owner, hook.hook_key())?;
                                remove_state(env, &state_class, &owner)?;
                                Ok(())
                            })())
                        })
                        .and_then(|res| res)
                    {
                        Ok(()) => {
                            state_guard.owned[hook as usize] = false;
                            // Retry timer reset on a later disconnect if the game thread timed out.
                            if reset_res.is_err() {
                                state_guard.reset_timer_pending = true;
                            }
                        }
                        Err(error) => {
                            first_error.get_or_insert(error);
                        }
                    }
                }
                if let Err(error) = reset_res {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}

fn reset_timer_if_unowned(
    env: &mut Env<'_>,
    members: &MemberCache,
    client: &JObject<'_>,
) -> Result<()> {
    let owner = TimingHook::Tick.owner(env, members)?;
    let state_class = env
        .find_class(jstr(STATE))
        .map_err(|error| map_local_jni_error(env, error))?;
    let state = state_for(env, &state_class, &owner, c"get")?;
    if !state.is_null() && owners(env, &state)? > 0 {
        return Ok(());
    }
    reset_timer(&mut Mapped { env, members }, client)
}

fn reset_timer(game: &mut Mapped<'_, '_>, client: &JObject<'_>) -> Result<()> {
    // The timer keeps the slower of itself and the level rate, so the
    // vanilla interval alone restores vanilla speed.
    let timer = game.field_object(client, "minecraft.client.timer")?;
    game.write_fields(
        &timer,
        Primitive::Float,
        [(MS_PER_TICK, BASE_MS_PER_TICK.into())],
    )
}

fn configure_tick(
    env: &mut Env<'_>,
    members: &MemberCache,
    state: &JObject<'_>,
) -> Result<(String, String)> {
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
            state,
            jstr(c"configureTick"),
            msig("(Ljava/lang/Class;Ljava/lang/String;Ljava/lang/Class;Ljava/lang/String;Ljava/lang/String;)V").method_signature(),
            &[(&level).into(), (&getter).into(), (&manager).into(), (&read_rate).into(), (&write_rate).into()],
        )?;
        Ok((level_field.runtime_name.to_owned(), level_field.descriptor.clone()))
    })()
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
