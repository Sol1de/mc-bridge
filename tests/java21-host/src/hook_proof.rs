use jni::{
    jni_sig, jni_str,
    objects::{JObject, JString},
    sys,
};
use jvm_link::Connection;
use mc_mappings::{Dataset, ResolveError};
use std::{
    cell::RefCell,
    fmt::Write,
    sync::{
        Arc, Mutex,
        atomic::{AtomicI32, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};

thread_local! {
    static CALLBACKS: RefCell<Option<Arc<Connection>>> = const { RefCell::new(None) };
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_HookHost_openCallbacks(
    _: *mut sys::JNIEnv,
    _: sys::jclass,
) -> sys::jboolean {
    CALLBACKS.with_borrow_mut(|slot| {
        if slot.is_some() {
            return false;
        }
        match unsafe { Connection::connect_existing() } {
            Ok(connection) => {
                *slot = Some(Arc::new(connection));
                true
            }
            Err(error) => {
                eprintln!("open callback connection: {error}");
                false
            }
        }
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_HookHost_closeCallbacks(
    _: *mut sys::JNIEnv,
    _: sys::jclass,
) -> sys::jboolean {
    CALLBACKS.with_borrow_mut(|slot| {
        if let Some(connection) = slot.as_ref() {
            if let Err(error) = connection.close() {
                eprintln!("close callback connection: {error}");
                return false;
            }
            slot.take();
        }
        true
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_HookHost_nativeHook(_: *mut sys::JNIEnv, _: sys::jclass) -> sys::jint {
    CALLBACKS
        .with_borrow(Clone::clone)
        .map_or(-1, |connection| inline(&connection).unwrap_or(-1))
}

fn mapping_plan() -> String {
    let dataset = Dataset::minecraft_v1().unwrap();
    let mut plan = String::new();
    for configuration in &dataset.configurations {
        let version = &configuration.minecraft_version;
        // Hooks are only proven on 1.21 and 1.21.11 (docs/overview.md, legacy versions).
        if !matches!(version.as_str(), "1.21" | "1.21.11") {
            continue;
        }
        let selection = dataset
            .select(version, configuration.launcher, configuration.loader)
            .unwrap();
        writeln!(
            plan,
            "{} {} {}",
            version,
            configuration.launcher.as_str(),
            configuration.loader.as_str()
        )
        .unwrap();
        for (key, symbol) in [
            ("same", "blockable_event_loop.is_same_thread"),
            ("execute", "blockable_event_loop.execute"),
            ("tick", "client.tick"),
            ("pre", "local_player.send_position"),
            ("frame", "game_renderer.pick"),
            ("motion", "client_packet_listener.handle_set_entity_motion"),
            ("teleport", "client_packet_listener.handle_teleport_entity"),
            ("move", "client_packet_listener.handle_move_entity"),
            ("sync", "client_packet_listener.handle_entity_position_sync"),
            ("send", "client_packet_listener.send"),
        ] {
            let method = match selection.method(&format!("minecraft.{symbol}").parse().unwrap()) {
                Ok(method) => method,
                Err(ResolveError::AbsentInVersion { .. }) if key == "sync" && version == "1.21" => {
                    continue;
                }
                Err(error) => panic!("{version} {symbol}: {error}"),
            };
            assert!(!method.is_static);
            writeln!(
                plan,
                "{key} {} {} {}",
                method.owner, method.runtime_name, method.descriptor
            )
            .unwrap();
        }
        for (key, symbol) in [
            ("listener", "client_packet_listener"),
            ("outgoing", "move_player_packet"),
        ] {
            let class = selection
                .class(&format!("minecraft.{symbol}").parse().unwrap())
                .unwrap();
            writeln!(plan, "{key} {}", class.runtime_name).unwrap();
        }
        // Version-discriminating members so a JAR of one version cannot pass the other.
        let fall = selection
            .field(&"minecraft.entity.fall_distance".parse().unwrap())
            .unwrap();
        writeln!(
            plan,
            "vfield fall {} {} {}",
            fall.owner, fall.runtime_name, fall.descriptor
        )
        .unwrap();
        for (key, symbol) in [
            ("fov", "game_renderer.get_fov"),
            ("move_yrot", "move_entity_packet.get_y_rot"),
        ] {
            let method = selection
                .method(&format!("minecraft.{symbol}").parse().unwrap())
                .unwrap();
            writeln!(
                plan,
                "vmethod {key} {} {} {}",
                method.owner, method.runtime_name, method.descriptor
            )
            .unwrap();
        }
        plan.push('\n');
    }
    plan
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_HookHost_mappingPlan(
    raw: *mut sys::JNIEnv,
    _: sys::jclass,
) -> sys::jstring {
    let mut env = unsafe { jni::EnvUnowned::from_raw(raw) };
    match env
        .with_env(|env| -> jni::errors::Result<_> {
            Ok(env.new_string(mapping_plan())?.into_raw())
        })
        .into_outcome()
    {
        jni::Outcome::Ok(plan) => plan,
        jni::Outcome::Err(error) => {
            eprintln!("hook plan: {error}");
            std::ptr::null_mut()
        }
        jni::Outcome::Panic(_) => std::ptr::null_mut(),
    }
}

struct Job {
    id: i32,
    connection: Arc<Connection>,
    sender: mpsc::Sender<i32>,
    submitter: thread::ThreadId,
}
static JOB: Mutex<Option<Job>> = Mutex::new(None);
static NEXT_JOB: AtomicI32 = AtomicI32::new(1);

#[unsafe(no_mangle)]
pub extern "system" fn Java_HookHost_nativeRoundTrip(
    _: *mut sys::JNIEnv,
    _: sys::jclass,
) -> sys::jint {
    let result = thread::spawn(|| -> jvm_link::Result<i32> {
        let connection = Arc::new(unsafe { Connection::connect_existing()? });
        let (send, receive) = mpsc::channel();
        let id = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
        *JOB.lock().unwrap() = Some(Job {
            id,
            connection: connection.clone(),
            sender: send,
            submitter: thread::current().id(),
        });
        let submitted = connection.with_env(|env| {
            env.call_static_method(
                jni_str!("HookHost"),
                jni_str!("submit"),
                jni_sig!("(I)V"),
                &[id.into()],
            )?;
            Ok(())
        });
        let value = submitted.map(|()| receive.recv_timeout(Duration::from_secs(5)).unwrap_or(-1));
        JOB.lock().unwrap().take();
        connection.close()?;
        value
    })
    .join();
    match result {
        Ok(Ok(value)) => value,
        failure => {
            eprintln!("native round trip: {failure:?}");
            -1
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_HookHost_completeNative(
    _: *mut sys::JNIEnv,
    _: sys::jclass,
    id: sys::jint,
) {
    let job = {
        let mut slot = JOB.lock().unwrap();
        if !slot.as_ref().is_some_and(|job| job.id == id) {
            return;
        }
        slot.take().unwrap()
    };
    if thread::current().id() != job.submitter {
        let _ = job.sender.send(inline(&job.connection).unwrap_or(-1));
    }
}

fn inline(connection: &Connection) -> jvm_link::Result<i32> {
    connection.with_env(|env| {
        Ok(env
            .call_static_method(
                jni_str!("HookHost"),
                jni_str!("inline"),
                jni_sig!("()I"),
                &[],
            )?
            .i()?)
    })
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_HookHost_verifyTimingArtifact(
    _: *mut sys::JNIEnv,
    _: sys::jclass,
    profile: sys::jstring,
    loader: sys::jobject,
) -> sys::jboolean {
    use crate::runtime::{
        backend::Backend,
        hooks::timing::{TimingHook, TimingHooks},
        jni::members::MemberCache,
    };

    let result = std::panic::catch_unwind(|| {
        let backend = Backend::Jvm(unsafe { Connection::connect_existing() }.unwrap());
        backend
            .with_env(|env| {
                let profile_str = unsafe { JString::from_raw(env, profile) };
                let profile = profile_str.try_to_string(env)?;
                let _ = profile_str.into_raw();
                let mut parts = profile.split('/');
                let version = parts.next().unwrap();
                let launcher = crate::parse_launcher(parts.next().unwrap());
                let loader_kind = crate::parse_loader(parts.next().unwrap());
                let selection = crate::runtime::probe::dataset()
                    .unwrap()
                    .select(version, launcher, loader_kind)
                    .unwrap();
                let loader = unsafe { JObject::from_raw(env, loader) };
                let members = MemberCache::new(selection, env.new_global_ref(&loader)?);
                let hooks = TimingHooks::default();
                let installed = [TimingHook::Tick, TimingHook::Fov]
                    .into_iter()
                    .try_for_each(|hook| hooks.acquire(&backend, env, &members, hook).map(|_| ()));
                let released = hooks.release(&backend, &members, None);
                members.destroy_in_env(env);
                Ok(installed.and(released))
            })
            .and_then(|result| result)
    });
    match result {
        Ok(Ok(())) => true,
        Ok(Err(error)) => {
            eprintln!("production timing hooks: {error}");
            false
        }
        Err(_) => false,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_HookHost_verifyObserveArtifact(
    _: *mut sys::JNIEnv,
    _: sys::jclass,
    profile: sys::jstring,
    loader: sys::jobject,
) -> sys::jboolean {
    use crate::{
        error::BridgeError,
        runtime::{
            backend::Backend,
            hooks::{
                bytecode::{acquire_timing_binding, lock_registry, release_timing_binding},
                registry::{HookTarget, InterceptKind, ObserveKind},
            },
            jni::members::MemberCache,
        },
    };

    let result = std::panic::catch_unwind(|| {
        let backend = Backend::Jvm(unsafe { Connection::connect_existing() }.unwrap());
        let outcome = backend
            .with_env(|env| {
                let profile_str = unsafe { JString::from_raw(env, profile) };
                let profile = profile_str.try_to_string(env)?;
                let _ = profile_str.into_raw();
                let mut parts = profile.split('/');
                let version = parts.next().unwrap();
                let launcher = crate::parse_launcher(parts.next().unwrap());
                let loader_kind = crate::parse_loader(parts.next().unwrap());
                let selection = crate::runtime::probe::dataset()
                    .unwrap()
                    .select(version, launcher, loader_kind)
                    .unwrap();
                let loader = unsafe { JObject::from_raw(env, loader) };
                let loader_global = env.new_global_ref(&loader)?;
                let _ = loader.into_raw();
                let members = MemberCache::new(selection, loader_global);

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

                let res = (|| -> crate::error::Result<()> {
                    lock_registry().acquire_native_user(env)?;
                    let mut installed = Vec::new();
                    let install_res = (|| -> crate::error::Result<()> {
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
                            let extra1 = target.extra1();
                            let bind_res = acquire_timing_binding(
                                &backend,
                                env,
                                &owner,
                                method.owner,
                                target.hook_key(),
                                method.runtime_name,
                                &method.descriptor,
                                &extra1,
                                "",
                            );
                            env.delete_local_ref(owner);
                            bind_res?;
                            installed.push((method.owner, target.hook_key()));
                        }
                        Ok(())
                    })();
                    let mut cleanup_err = None;
                    for (owner_name, key) in installed {
                        let step =
                            members
                                .class_by_runtime_name(env, owner_name)
                                .and_then(|owner| {
                                    let res = release_timing_binding(&backend, env, &owner, key);
                                    env.delete_local_ref(owner);
                                    res
                                });
                        if let Err(err) = step
                            && cleanup_err.is_none()
                        {
                            cleanup_err = Some(err);
                        }
                    }
                    if let Err(err) = lock_registry().release_native_user(env)
                        && cleanup_err.is_none()
                    {
                        cleanup_err = Some(err);
                    }
                    install_res?;
                    if let Some(err) = cleanup_err {
                        return Err(err);
                    }
                    Ok(())
                })();
                members.destroy_in_env(env);
                Ok(res)
            })
            .and_then(|result| result);
        let close_res = backend.close();
        outcome.and(close_res)
    });
    match result {
        Ok(Ok(())) => true,
        Ok(Err(error)) => {
            eprintln!("production observe hooks: {error}");
            false
        }
        Err(_) => false,
    }
}
