//! Technical Java 21 host adapter verifying mc-bridge's public session & environment API
//! and internal classloader/exception handling on a real JVM under `-Xcheck:jni`.
use jni::{jni_sig, jni_str, objects::JString};
use mc_bridge::{
    Bridge, BridgeError as PublicBridgeError, Environment as PublicEnvironment, Launcher, Loader,
    SessionState,
};

// Compile internal modules unchanged (same pattern as jvm-link's technical host) so we can
// verify `Session::with_env`, `Session::with_loaded_class`, and `describe_throwable` without
// exposing JNI or obfuscated names in mc-bridge's public API.
#[allow(dead_code)]
#[path = "../../../src/dispatch.rs"]
mod dispatch;
#[path = "../../../src/environment.rs"]
mod environment;
#[allow(dead_code)]
#[path = "../../../src/error.rs"]
mod error;
#[allow(dead_code)]
#[path = "../../../src/hooks.rs"]
mod hooks;
#[allow(dead_code)]
#[path = "../../../src/input.rs"]
mod input;
#[allow(dead_code)]
#[path = "../../../src/mapped.rs"]
mod mapped;
#[path = "../../../src/members.rs"]
mod members;
#[allow(dead_code)]
#[path = "../../../src/packets.rs"]
mod packets;
#[allow(dead_code)]
#[path = "../../../src/player.rs"]
mod player;
#[allow(dead_code)]
#[path = "../../../src/session.rs"]
mod session;
#[allow(dead_code)]
#[path = "../../../src/timing_hooks.rs"]
mod timing_hooks;
#[allow(dead_code)]
#[path = "../../../src/world.rs"]
mod world;

use environment::Environment;
use error::{BridgeError, Result};
use input::Key;
use player::{EntitySnapshot, GameMode, Vec3};
use session::Session;
use world::EntityHandle;

mod actions_fixture;
mod hook_proof;
mod inventory_fixture;
#[path = "player.rs"]
mod player_fixture;
mod world_fixture;

fn parse_launcher(s: &str) -> Launcher {
    match s {
        "standard" => Launcher::Standard,
        "lunar" => Launcher::Lunar,
        other => panic!("unexpected test launcher {other:?}"),
    }
}

fn parse_loader(s: &str) -> Loader {
    match s {
        "none" => Loader::None,
        "fabric" => Loader::Fabric,
        "forge" => Loader::Forge,
        other => panic!("unexpected test loader {other:?}"),
    }
}

fn jstring_to_rust(raw_env: *mut jni::sys::JNIEnv, raw_str: jni::sys::jstring) -> String {
    let mut unowned = unsafe { jni::EnvUnowned::from_raw(raw_env) };
    match unowned
        .with_env(|env| -> jni::errors::Result<String> {
            let s = unsafe { JString::from_raw(env, raw_str) };
            let out = s.try_to_string(env)?;
            // Do not delete a caller-owned JNI argument reference.
            let _ = s.into_raw();
            Ok(out)
        })
        .into_outcome()
    {
        jni::Outcome::Ok(s) => s,
        jni::Outcome::Err(e) => panic!("read Java string argument failed: {e}"),
        jni::Outcome::Panic(p) => std::panic::resume_unwind(p),
    }
}

fn exercise_detected_environment(
    expected_version: &str,
    expected_launcher: Launcher,
    expected_loader: Loader,
    extra_game_class: &str,
) {
    let expected = PublicEnvironment {
        minecraft_version: expected_version.to_owned(),
        launcher: expected_launcher,
        loader: expected_loader,
    };

    // 1. Public API connect, environment inspection, and clean disconnect.
    let pub_session = unsafe { Bridge::connect() }.expect("public Bridge::connect");
    assert_eq!(pub_session.environment(), &expected);
    assert_eq!(pub_session.state(), SessionState::Connected);
    pub_session.disconnect().expect("public disconnect");

    // 2. Internal session: verify discovered game classloader loads both minecraft.client and
    // another game class from this thread (works for both Java and unattached native threads).
    let internal = unsafe { session::Bridge::connect() }.expect("internal Bridge::connect");
    assert_eq!(internal.environment().minecraft_version, expected_version);
    assert_eq!(internal.environment().launcher, expected_launcher);
    assert_eq!(internal.environment().loader, expected_loader);

    let selection = internal.selection().expect("selection present");
    let client_id: mc_mappings::ClassId = "minecraft.client".parse().unwrap();
    let client_runtime = selection.class(&client_id).unwrap().runtime_name;
    let loaded_client_name = internal
        .with_loaded_class(client_runtime, |env, cls| {
            let name = cls.get_name(env)?;
            Ok(name.try_to_string(env)?)
        })
        .expect("load minecraft.client via game classloader");
    assert_eq!(loaded_client_name, client_runtime.replace('/', "."));

    let loaded_extra_name = internal
        .with_loaded_class(extra_game_class, |env, cls| {
            let name = cls.get_name(env)?;
            Ok(name.try_to_string(env)?)
        })
        .expect("load extra game class via game classloader");
    assert_eq!(loaded_extra_name, extra_game_class.replace('/', "."));

    internal.disconnect().expect("internal disconnect");
    assert!(matches!(
        internal.with_loaded_class(extra_game_class, |_, _| Ok(())),
        Err(BridgeError::Disconnected)
    ));
}

/// # Safety
/// Called only by `SessionHost` on its live Java 21 JVM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_SessionHost_checkDetectedEnvironment(
    raw_env: *mut jni::sys::JNIEnv,
    _: jni::sys::jclass,
    expected_version: jni::sys::jstring,
    expected_launcher: jni::sys::jstring,
    expected_loader: jni::sys::jstring,
    extra_game_class: jni::sys::jstring,
) -> jni::sys::jboolean {
    let version = jstring_to_rust(raw_env, expected_version);
    let launcher = parse_launcher(&jstring_to_rust(raw_env, expected_launcher));
    let loader = parse_loader(&jstring_to_rust(raw_env, expected_loader));
    let extra = jstring_to_rust(raw_env, extra_game_class);

    let passed = std::panic::catch_unwind(|| {
        // Java thread
        exercise_detected_environment(&version, launcher, loader, &extra);

        // Unattached native Rust thread
        let v = version.clone();
        let e = extra.clone();
        std::thread::spawn(move || exercise_detected_environment(&v, launcher, loader, &e))
            .join()
            .expect("native thread environment detection panicked");
    });
    passed.is_ok()
}

fn exercise_unsupported_environment(
    expect_detected: bool,
    expected_version: &str,
    expected_launcher: Option<Launcher>,
    expected_loader: Option<Loader>,
    expected_reason_substr: &str,
    forbidden_reason_substr: &str,
) {
    let err = unsafe { Bridge::connect() }.expect_err("unsupported environment must fail");
    match err {
        PublicBridgeError::UnsupportedEnvironment { detected, reason } => {
            if expect_detected {
                let env = detected.expect("expected Some(Environment) in UnsupportedEnvironment");
                assert_eq!(env.minecraft_version, expected_version);
                assert_eq!(env.launcher, expected_launcher.unwrap());
                assert_eq!(env.loader, expected_loader.unwrap());
            } else {
                assert!(
                    detected.is_none(),
                    "expected None detected environment, got {detected:?} ({reason})"
                );
            }
            if !expected_reason_substr.is_empty() {
                assert!(
                    reason.contains(expected_reason_substr),
                    "reason {reason:?} did not contain {expected_reason_substr:?}"
                );
            }
            if !forbidden_reason_substr.is_empty() {
                assert!(
                    !reason.contains(forbidden_reason_substr),
                    "reason {reason:?} leaked forbidden substring {forbidden_reason_substr:?}"
                );
            }
        }
        other => panic!("expected UnsupportedEnvironment, got {other:?}"),
    }
}

/// # Safety
/// Called only by `SessionHost` on its live Java 21 JVM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_SessionHost_checkUnsupportedEnvironment(
    raw_env: *mut jni::sys::JNIEnv,
    _: jni::sys::jclass,
    expect_detected: jni::sys::jboolean,
    expected_version: jni::sys::jstring,
    expected_launcher: jni::sys::jstring,
    expected_loader: jni::sys::jstring,
    expected_reason_substr: jni::sys::jstring,
    forbidden_reason_substr: jni::sys::jstring,
) -> jni::sys::jboolean {
    let expect_det = expect_detected;
    let version = jstring_to_rust(raw_env, expected_version);
    let launcher_str = jstring_to_rust(raw_env, expected_launcher);
    let loader_str = jstring_to_rust(raw_env, expected_loader);
    let launcher = (!launcher_str.is_empty()).then(|| parse_launcher(&launcher_str));
    let loader = (!loader_str.is_empty()).then(|| parse_loader(&loader_str));
    let expected_sub = jstring_to_rust(raw_env, expected_reason_substr);
    let forbidden_sub = jstring_to_rust(raw_env, forbidden_reason_substr);

    let passed = std::panic::catch_unwind(|| {
        exercise_unsupported_environment(
            expect_det,
            &version,
            launcher,
            loader,
            &expected_sub,
            &forbidden_sub,
        );

        let v = version.clone();
        let es = expected_sub.clone();
        let fs = forbidden_sub.clone();
        std::thread::spawn(move || {
            exercise_unsupported_environment(expect_det, &v, launcher, loader, &es, &fs);
        })
        .join()
        .expect("native thread unsupported environment check panicked");
    });
    passed.is_ok()
}

/// # Safety
/// Called only by `SessionHost` on its live Java 21 JVM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_SessionHost_checkSessionLifecycle(
    _: *mut jni::sys::JNIEnv,
    _: jni::sys::jclass,
) -> jni::sys::jboolean {
    let passed = std::panic::catch_unwind(|| {
        // 1. Connect on the Java thread, verify state, disconnect idempotently.
        let first = unsafe { Bridge::connect() }.expect("connect on Java thread");
        assert_eq!(first.state(), SessionState::Connected);
        assert!(first.is_connected());
        first.disconnect().expect("first disconnect");
        assert_eq!(first.state(), SessionState::Disconnected);
        assert!(!first.is_connected());
        first.disconnect().expect("idempotent disconnect");

        // 2. Explicit reconnection on the Java thread; old session stays disconnected.
        let second = unsafe { Bridge::connect() }.expect("explicit reconnect");
        assert_eq!(second.state(), SessionState::Connected);
        assert_eq!(first.state(), SessionState::Disconnected);
        second.disconnect().expect("second disconnect");

        // 3. Explicit connect & disconnect from an unattached native Rust thread.
        std::thread::spawn(|| {
            let native = unsafe { Bridge::connect() }.expect("connect on native thread");
            assert_eq!(native.state(), SessionState::Connected);
            native.disconnect().expect("disconnect on native thread");
            assert_eq!(native.state(), SessionState::Disconnected);
        })
        .join()
        .expect("native thread panicked");

        // 4. Dropping a connected session without disconnect cleans up without harming the JVM.
        {
            let _dropped = unsafe { Bridge::connect() }.expect("connect before drop");
        }
        std::thread::spawn(|| {
            let _dropped =
                unsafe { Bridge::connect() }.expect("connect on native thread before drop");
        })
        .join()
        .expect("native thread drop panicked");
    });
    passed.is_ok()
}

/// # Safety
/// Called only by `SessionHost` on its live Java 21 JVM while `java.specification.version`
/// is temporarily overridden to an unsupported value.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_SessionHost_checkRejectedConnect(
    _: *mut jni::sys::JNIEnv,
    _: jni::sys::jclass,
) -> jni::sys::jboolean {
    let passed = std::panic::catch_unwind(|| {
        let err = unsafe { Bridge::connect() }.expect_err("unsupported Java version must fail");
        assert!(matches!(err, PublicBridgeError::Jvm { .. }));

        std::thread::spawn(|| {
            let err = unsafe { Bridge::connect() }
                .expect_err("unsupported Java version on native thread must fail");
            assert!(matches!(err, PublicBridgeError::Jvm { .. }));
        })
        .join()
        .expect("native thread rejected connect panicked");
    });
    passed.is_ok()
}

/// # Safety
/// Called only by `SessionHost` on its live Java 21 JVM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_SessionHost_checkConnectionFailedCleanup(
    _: *mut jni::sys::JNIEnv,
    _: jni::sys::jclass,
) -> jni::sys::jboolean {
    use std::sync::{Arc, Barrier};

    let passed = std::panic::catch_unwind(|| {
        let active = Arc::new(
            unsafe { jvm_link::Connection::connect_existing() }.expect("connect_existing"),
        );
        let entered = Arc::new(Barrier::new(2));
        let proceed = Arc::new(Barrier::new(2));

        let worker_conn = active.clone();
        let worker_entered = entered.clone();
        let worker_proceed = proceed.clone();
        let worker = std::thread::spawn(move || {
            worker_conn
                .with_env(|_| {
                    worker_entered.wait();
                    worker_proceed.wait();
                    Ok(())
                })
                .expect("native worker scope");
        });

        struct RestoreGuard<'a> {
            conn: &'a jvm_link::Connection,
            proceed: &'a Barrier,
            released: bool,
        }
        impl Drop for RestoreGuard<'_> {
            fn drop(&mut self) {
                let _ = self.conn.with_env(|env| {
                    let key = env.new_string("java.specification.version")?;
                    let val = env.new_string("21")?;
                    env.call_static_method(
                        jni_str!("java/lang/System"),
                        jni_str!("setProperty"),
                        jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"),
                        &[(&key).into(), (&val).into()],
                    )?;
                    Ok(())
                });
                if !self.released {
                    self.proceed.wait();
                }
            }
        }

        // Wait until the native thread owns an active jvm-link attachment so a failed connect
        // returns `jvm_link::Error::ConnectionFailed` and exercises `Bridge::connect` cleanup.
        entered.wait();
        let mut restore = RestoreGuard {
            conn: &active,
            proceed: &proceed,
            released: false,
        };
        active
            .with_env(|env| {
                let key = env.new_string("java.specification.version")?;
                let val = env.new_string("17")?;
                env.call_static_method(
                    jni_str!("java/lang/System"),
                    jni_str!("setProperty"),
                    jni_sig!("(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"),
                    &[(&key).into(), (&val).into()],
                )?;
                Ok(())
            })
            .expect("override java.specification.version");

        let err =
            unsafe { Bridge::connect() }.expect_err("connect must fail with ConnectionFailed");
        match err {
            PublicBridgeError::Jvm { message } => {
                assert!(message.contains("connect failed"), "{message}");
                assert!(message.contains("UnsupportedJavaVersion"), "{message}");
                assert!(message.contains("cleanup also failed"), "{message}");
                assert!(message.contains("CleanupPending"), "{message}");
            }
            other => panic!("expected combined Jvm error, got {other:?}"),
        }

        restore.released = true;
        drop(restore);
        proceed.wait();
        worker.join().expect("native worker panicked");
        active.close().expect("close active connection");
    });
    passed.is_ok()
}

fn exercise_java_exception_conversion() {
    let session = unsafe { session::Bridge::connect() }.expect("internal connect");
    assert!(session.is_connected());

    // Exception with a non-null message.
    let err = session
        .with_env(|env| {
            env.call_static_method(
                jni_str!("SessionHost"),
                jni_str!("throwWithMessage"),
                jni_sig!("()V"),
                &[],
            )?;
            Ok(())
        })
        .expect_err("Java exception with message must return Err");
    assert_eq!(
        err,
        BridgeError::Java {
            class: "java.lang.IllegalStateException".to_owned(),
            message: Some("session boom".to_owned()),
        }
    );

    // Exception with a null message.
    let err = session
        .with_env(|env| {
            env.call_static_method(
                jni_str!("SessionHost"),
                jni_str!("throwWithoutMessage"),
                jni_sig!("()V"),
                &[],
            )?;
            Ok(())
        })
        .expect_err("Java exception without message must return Err");
    assert_eq!(
        err,
        BridgeError::Java {
            class: "java.lang.IllegalArgumentException".to_owned(),
            message: None,
        }
    );

    // Exception whose getMessage() itself throws: keeps real class name, clears secondary exception.
    let err = session
        .with_env(|env| {
            env.call_static_method(
                jni_str!("SessionHost"),
                jni_str!("throwWithBrokenMessage"),
                jni_sig!("()V"),
                &[],
            )?;
            Ok(())
        })
        .expect_err("Java exception with broken getMessage must return Err");
    assert_eq!(
        err,
        BridgeError::Java {
            class: "SessionHost$BrokenMessageException".to_owned(),
            message: None,
        }
    );

    // All exceptions were handled locally inside jvm-link scopes, so disconnect succeeds cleanly.
    session
        .disconnect()
        .expect("disconnect after Java exceptions");
    assert!(matches!(
        session.with_env(|_| Ok(())),
        Err(BridgeError::Disconnected)
    ));
}

/// # Safety
/// Called only by `SessionHost` on its live Java 21 JVM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_SessionHost_checkJavaExceptionConversion(
    _: *mut jni::sys::JNIEnv,
    _: jni::sys::jclass,
) -> jni::sys::jboolean {
    let passed = std::panic::catch_unwind(|| {
        exercise_java_exception_conversion();
        std::thread::spawn(exercise_java_exception_conversion)
            .join()
            .expect("native thread exception conversion panicked");
    });
    passed.is_ok()
}

fn exercise_partial_init_cleanup() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    let connection = unsafe { jvm_link::Connection::connect_existing() }.expect("connect_existing");
    let released = Arc::new(AtomicBool::new(false));
    let released_flag = released.clone();

    let err =
        session::Session::initialize(session::Backend::Jvm(connection), |backend, resources| {
            let mut global = Some(backend.with_env(|env| {
                let local = env.new_string("partial-init-resource")?;
                Ok(env.new_global_ref(&local)?)
            })?);
            resources.push(move |backend| {
                // Release the global inside a jvm-link scope so native threads do not attach via jni.
                backend.with_env(|_| {
                    drop(global.take());
                    Ok(())
                })?;
                released_flag.store(true, Ordering::SeqCst);
                Ok(())
            });
            Err(BridgeError::Java {
                class: "java.lang.ClassNotFoundException".to_owned(),
                message: Some("simulated partial init failure".to_owned()),
            })
        })
        .expect_err("partial init must fail");

    assert!(matches!(
        err,
        BridgeError::Java { ref class, .. } if class == "java.lang.ClassNotFoundException"
    ));
    assert!(
        released.load(Ordering::SeqCst),
        "global ref acquired before failure must be released before close"
    );
}

/// # Safety
/// Called only by `SessionHost` on its live Java 21 JVM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_SessionHost_checkPartialInitCleanup(
    _: *mut jni::sys::JNIEnv,
    _: jni::sys::jclass,
) -> jni::sys::jboolean {
    let passed = std::panic::catch_unwind(|| {
        exercise_partial_init_cleanup();
        std::thread::spawn(exercise_partial_init_cleanup)
            .join()
            .expect("native thread partial init cleanup panicked");
    });
    passed.is_ok()
}

fn exercise_busy_disconnect() {
    let session = unsafe { session::Bridge::connect() }.expect("connect for busy test");

    session
        .with_env(|env| {
            // Re-entrant disconnect inside an active scope must report busy without deadlocking.
            let err = session
                .disconnect()
                .expect_err("disconnect inside active with_env must be busy");
            assert!(matches!(err, BridgeError::Jvm { .. }));
            assert_eq!(session.state(), session::SessionState::Disconnecting);
            assert!(!session.is_connected());
            // New operations are rejected immediately while Disconnecting.
            assert!(matches!(
                session.with_env(|_| Ok(())),
                Err(BridgeError::Disconnected)
            ));
            // The already-admitted JNI scope still completes cleanly.
            let s = env.new_string("still-valid")?;
            assert_eq!(s.try_to_string(env)?, "still-valid");
            Ok(())
        })
        .expect("admitted scope must succeed");

    // Retrying disconnect after the active scope exits succeeds.
    session.disconnect().expect("retry disconnect after scope");
    assert_eq!(session.state(), session::SessionState::Disconnected);
    assert!(matches!(
        session.with_env(|_| Ok(())),
        Err(BridgeError::Disconnected)
    ));
}

/// # Safety
/// Called only by `SessionHost` on its live Java 21 JVM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_SessionHost_checkBusyDisconnect(
    _: *mut jni::sys::JNIEnv,
    _: jni::sys::jclass,
) -> jni::sys::jboolean {
    let passed = std::panic::catch_unwind(|| {
        exercise_busy_disconnect();
        std::thread::spawn(exercise_busy_disconnect)
            .join()
            .expect("native thread busy disconnect panicked");
    });
    passed.is_ok()
}

/// # Safety
/// Called only by `PlayerFixture` on its live Java 21 JVM with a live Render thread.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_PlayerFixture_checkDisconnect(
    _: *mut jni::sys::JNIEnv,
    _: jni::sys::jclass,
) -> jni::sys::jboolean {
    use std::{
        sync::{Arc, Barrier},
        time::Duration,
    };

    let passed = std::panic::catch_unwind(|| {
        // 1. In-flight task blocks Render thread, second task is queued, disconnect_with_timeout
        //    cancels the queued task with Cancelled, times out in Disconnecting (no unload),
        //    then retries cleanly once the in-flight task finishes and stale GameTask runs safely.
        let session =
            Arc::new(unsafe { session::Bridge::connect() }.expect("connect disconnect 1"));
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));

        let s1 = session.clone();
        let b_entered = entered.clone();
        let b_release = release.clone();
        let in_flight = std::thread::spawn(move || {
            s1.run_on_game_thread(move || {
                b_entered.wait();
                b_release.wait();
                42_i32
            })
        });

        entered.wait();

        let s2 = session.clone();
        let queued = std::thread::spawn(move || s2.run_on_game_thread(|| 100_i32));
        // Give the queued worker time to submit its GameTask onto the blocked Render thread.
        std::thread::sleep(Duration::from_millis(30));

        let err = session
            .disconnect_with_timeout(Duration::from_millis(50))
            .expect_err("disconnect must report busy while in-flight task is still running");
        assert!(matches!(err, BridgeError::Jvm { .. }));
        assert_eq!(session.state(), session::SessionState::Disconnecting);
        assert!(matches!(
            session.run_on_game_thread(|| 1),
            Err(BridgeError::Disconnected)
        ));
        assert_eq!(
            queued.join().expect("queued worker panicked"),
            Err(BridgeError::Cancelled)
        );

        release.wait();
        assert_eq!(in_flight.join().expect("in-flight worker panicked"), Ok(42));

        // Retry disconnect now that the in-flight operation exited; stale GameTask is disabled.
        session.disconnect().expect("retry disconnect");
        assert_eq!(session.state(), session::SessionState::Disconnected);
        assert_eq!(dispatch::Dispatcher::active_callbacks(), 0);
        session.disconnect().expect("idempotent disconnect");

        // 2. Normal disconnect drains a short in-flight task to completion.
        let session2 =
            Arc::new(unsafe { session::Bridge::connect() }.expect("connect disconnect 2"));
        let entered2 = Arc::new(Barrier::new(2));
        let s3 = session2.clone();
        let b_entered2 = entered2.clone();
        let draining = std::thread::spawn(move || {
            s3.run_on_game_thread(move || {
                b_entered2.wait();
                std::thread::sleep(Duration::from_millis(30));
                99_i32
            })
        });
        entered2.wait();
        session2
            .disconnect()
            .expect("disconnect drains in-flight op");
        assert_eq!(draining.join().expect("draining worker panicked"), Ok(99));
        assert_eq!(session2.state(), session::SessionState::Disconnected);
        assert_eq!(dispatch::Dispatcher::active_callbacks(), 0);

        // 3. Explicit reconnection via public API works cleanly and old session stays disconnected.
        let reconnected = unsafe { Bridge::connect() }.expect("public reconnect");
        assert_eq!(reconnected.run_on_game_thread(|| 7_i32).unwrap(), 7);
        assert_eq!(session2.state(), session::SessionState::Disconnected);
        reconnected.disconnect().expect("public disconnect");
        reconnected
            .disconnect()
            .expect("public idempotent disconnect");
        assert!(matches!(
            reconnected.run_on_game_thread(|| 1_i32),
            Err(PublicBridgeError::Disconnected)
        ));
    });
    passed.is_ok()
}

fn new_default_instance<'local>(
    env: &mut jni::Env<'local>,
    cls: &jni::objects::JClass<'local>,
) -> jni::objects::JObject<'local> {
    env.new_object(cls, jni_sig!("()V"), &[])
        .expect("instantiate synthetic fixture class")
}

fn exercise_member_resolution_121() {
    use jni::signature::{JavaType, Primitive, ReturnType};
    use members::{ExpectedField, ExpectedMethod};
    use std::sync::Arc;

    let session = Arc::new(unsafe { session::Bridge::connect() }.expect("connect 1.21 fixture"));
    assert_eq!(session.environment().minecraft_version, "1.21");

    session
        .with_members(|env, m| {
            // 1. Instance field + method + caching behavior.
            let entity_cls1 = m.class(env, "minecraft.entity")?;
            let entity_cls2 = m.class(env, "minecraft.entity")?;
            assert!(env.is_same_object(&entity_cls1, &entity_cls2).unwrap());
            env.delete_local_ref(entity_cls2);

            let entity = new_default_instance(env, &entity_cls1);
            env.delete_local_ref(entity_cls1);

            let tick_field = m.field(
                env,
                "minecraft.entity.tick_count",
                ExpectedField::instance(JavaType::Primitive(Primitive::Int)),
            )?;
            let tick_id = tick_field.instance_id("minecraft.entity.tick_count")?;
            unsafe {
                env.set_field_unchecked(&entity, tick_id, jni::objects::JValue::Int(42))
                    .unwrap();
                assert_eq!(
                    env.get_field_unchecked(&entity, tick_id, JavaType::Primitive(Primitive::Int))
                        .unwrap()
                        .i()
                        .unwrap(),
                    42
                );
            }

            let get_id = m.method(
                env,
                "minecraft.entity.get_id",
                ExpectedMethod::instance(&[], ReturnType::Primitive(Primitive::Int)),
            )?;
            let get_id_mid = get_id.instance_id("minecraft.entity.get_id")?;
            let id_val = unsafe {
                env.call_method_unchecked(
                    &entity,
                    get_id_mid,
                    ReturnType::Primitive(Primitive::Int),
                    &[],
                )
            }
            .unwrap()
            .i()
            .unwrap();
            assert_eq!(id_val, 777);

            // Cache hit keeps stats unchanged and still rejects incompatible expectations.
            let stats_before = m.stats();
            let _ = m.field(
                env,
                "minecraft.entity.tick_count",
                ExpectedField::instance(JavaType::Primitive(Primitive::Int)),
            )?;
            assert_eq!(m.stats(), stats_before);
            assert!(matches!(
                m.field(
                    env,
                    "minecraft.entity.tick_count",
                    ExpectedField::instance(JavaType::Primitive(Primitive::Float)),
                ),
                Err(BridgeError::Mapping {
                    source: mc_mappings::ResolveError::InvalidData(_),
                    ..
                })
            ));

            // 2. Static field, static method, and constructor (<init>).
            let survival_field = m.field(
                env,
                "minecraft.game_type.survival",
                ExpectedField::static_field(JavaType::Object),
            )?;
            let gt_cls = m.field_owner_class(env, &survival_field)?;
            let survival_val = unsafe {
                env.get_static_field_unchecked(
                    &gt_cls,
                    survival_field.static_id("minecraft.game_type.survival")?,
                    JavaType::Object,
                )
            }
            .unwrap()
            .l()
            .unwrap();
            assert!(survival_val.is_null());
            env.delete_local_ref(survival_val);
            env.delete_local_ref(gt_cls);

            let get_inst = m.method(
                env,
                "minecraft.client.get_instance",
                ExpectedMethod::static_method(&[], ReturnType::Object),
            )?;
            let client_cls = m.method_owner_class(env, &get_inst)?;
            let client_obj = unsafe {
                env.call_static_method_unchecked(
                    &client_cls,
                    get_inst.static_id("minecraft.client.get_instance")?,
                    ReturnType::Object,
                    &[],
                )
            }
            .unwrap()
            .l()
            .unwrap();
            assert!(!client_obj.is_null());
            env.delete_local_ref(client_obj);
            env.delete_local_ref(client_cls);

            const VEC3_ARGS: [JavaType; 3] = [
                JavaType::Primitive(Primitive::Double),
                JavaType::Primitive(Primitive::Double),
                JavaType::Primitive(Primitive::Double),
            ];
            let vec3_ctor = m.method(
                env,
                "minecraft.vec3.new",
                ExpectedMethod::instance(&VEC3_ARGS, ReturnType::Primitive(Primitive::Void)),
            )?;
            let vec3_cls = m.method_owner_class(env, &vec3_ctor)?;
            let vec3_args = [
                jni::objects::JValue::Double(1.5).as_jni(),
                jni::objects::JValue::Double(-2.25).as_jni(),
                jni::objects::JValue::Double(3.75).as_jni(),
            ];
            let vec3 = unsafe {
                env.new_object_unchecked(
                    &vec3_cls,
                    vec3_ctor.instance_id("minecraft.vec3.new")?,
                    &vec3_args,
                )
            }
            .unwrap();
            env.delete_local_ref(vec3_cls);
            let fx = m.field(
                env,
                "minecraft.vec3.x",
                ExpectedField::instance(JavaType::Primitive(Primitive::Double)),
            )?;
            let fy = m.field(
                env,
                "minecraft.vec3.y",
                ExpectedField::instance(JavaType::Primitive(Primitive::Double)),
            )?;
            let fz = m.field(
                env,
                "minecraft.vec3.z",
                ExpectedField::instance(JavaType::Primitive(Primitive::Double)),
            )?;
            unsafe {
                assert_eq!(
                    env.get_field_unchecked(
                        &vec3,
                        fx.instance_id("minecraft.vec3.x")?,
                        JavaType::Primitive(Primitive::Double)
                    )
                    .unwrap()
                    .d()
                    .unwrap(),
                    1.5
                );
                assert_eq!(
                    env.get_field_unchecked(
                        &vec3,
                        fy.instance_id("minecraft.vec3.y")?,
                        JavaType::Primitive(Primitive::Double)
                    )
                    .unwrap()
                    .d()
                    .unwrap(),
                    -2.25
                );
                assert_eq!(
                    env.get_field_unchecked(
                        &vec3,
                        fz.instance_id("minecraft.vec3.z")?,
                        JavaType::Primitive(Primitive::Double)
                    )
                    .unwrap()
                    .d()
                    .unwrap(),
                    3.75
                );
            }
            env.delete_local_ref(vec3);

            // 3. All 5 version-specific-type symbols on 1.21 (tested twice: miss + cache hit).
            let fall_field = m.field(
                env,
                members::SYM_ENTITY_FALL_DISTANCE,
                ExpectedField::instance(JavaType::Primitive(Primitive::Float)),
            )?;
            unsafe {
                env.set_field_unchecked(
                    &entity,
                    fall_field.instance_id(members::SYM_ENTITY_FALL_DISTANCE)?,
                    jni::objects::JValue::Float(12.25),
                )
                .unwrap();
            }
            assert_eq!(m.read_entity_fall_distance(env, &entity)?, 12.25_f64);
            assert_eq!(m.read_entity_fall_distance(env, &entity)?, 12.25_f64);

            let gr_cls = m.class(env, "minecraft.game_renderer")?;
            let gr = new_default_instance(env, &gr_cls);
            env.delete_local_ref(gr_cls);
            let cam_cls = m.class(env, "minecraft.camera")?;
            let cam = new_default_instance(env, &cam_cls);
            env.delete_local_ref(cam_cls);
            assert_eq!(
                m.call_game_renderer_get_fov(env, &gr, &cam, 0.5, true)?,
                72.5_f32
            );
            assert_eq!(
                m.call_game_renderer_get_fov(env, &gr, &cam, 0.5, true)?,
                72.5_f32
            );
            env.delete_local_ref(cam);
            env.delete_local_ref(gr);

            let cd_cls = m.class(env, "minecraft.item_cooldowns")?;
            let cd = new_default_instance(env, &cd_cls);
            env.delete_local_ref(cd_cls);
            let stack_cls = m.class(env, "minecraft.item_stack")?;
            let stack = new_default_instance(env, &stack_cls);
            env.delete_local_ref(stack_cls);
            assert_eq!(
                m.call_item_cooldown_percent(env, &cd, &stack, 0.5)?,
                0.75_f32
            );
            assert_eq!(
                m.call_item_cooldown_percent(env, &cd, &stack, 0.5)?,
                0.75_f32
            );
            env.delete_local_ref(stack);
            env.delete_local_ref(cd);

            let move_cls = m.class(env, "minecraft.move_entity_packet")?;
            let move_pkt = new_default_instance(env, &move_cls);
            env.delete_local_ref(move_cls);
            assert_eq!(m.call_move_entity_packet_y_rot(env, &move_pkt)?, 90.0_f32);
            assert_eq!(m.call_move_entity_packet_x_rot(env, &move_pkt)?, -90.0_f32);
            assert_eq!(m.call_move_entity_packet_y_rot(env, &move_pkt)?, 90.0_f32);
            env.delete_local_ref(move_pkt);

            // 4. Version-scoped symbols on 1.21: 1.21-only resolves, 1.21.11-only is AbsentInVersion / None.
            assert!(m.is_symbol_in_version("minecraft.set_entity_motion_packet.get_xa"));
            assert!(!m.is_symbol_in_version("minecraft.position_move_rotation"));
            assert!(!m.is_symbol_in_version("minecraft.set_entity_motion_packet.get_movement"));

            let get_xa = m
                .try_method(
                    env,
                    "minecraft.set_entity_motion_packet.get_xa",
                    ExpectedMethod::instance(&[], ReturnType::Primitive(Primitive::Double)),
                )?
                .expect("1.21-only symbol must resolve on 1.21");
            let mot_cls = m.method_owner_class(env, &get_xa)?;
            let mot_pkt = new_default_instance(env, &mot_cls);
            env.delete_local_ref(mot_cls);
            let xa = unsafe {
                env.call_method_unchecked(
                    &mot_pkt,
                    get_xa.instance_id("minecraft.set_entity_motion_packet.get_xa")?,
                    ReturnType::Primitive(Primitive::Double),
                    &[],
                )
            }
            .unwrap()
            .d()
            .unwrap();
            assert_eq!(xa, 1.25);
            env.delete_local_ref(mot_pkt);

            assert!(
                m.try_class(env, "minecraft.position_move_rotation")?
                    .is_none()
            );
            assert!(
                m.try_method(
                    env,
                    "minecraft.set_entity_motion_packet.get_movement",
                    ExpectedMethod::instance(&[], ReturnType::Object),
                )?
                .is_none()
            );
            assert!(matches!(
                m.class(env, "minecraft.position_move_rotation"),
                Err(BridgeError::Mapping {
                    source: mc_mappings::ResolveError::AbsentInVersion { .. },
                    ..
                })
            ));

            // 5. Exception thrown by an invoked cached method converts cleanly to BridgeError::Java.
            let is_alive = m.method(
                env,
                "minecraft.entity.is_alive",
                ExpectedMethod::instance(&[], ReturnType::Primitive(Primitive::Boolean)),
            )?;
            let thrown = unsafe {
                env.call_method_unchecked(
                    &entity,
                    is_alive.instance_id("minecraft.entity.is_alive")?,
                    ReturnType::Primitive(Primitive::Boolean),
                    &[],
                )
            }
            .map_err(|e| environment::map_local_jni_error(env, e))
            .expect_err("throwing method must convert to BridgeError::Java");
            assert_eq!(
                thrown,
                BridgeError::Java {
                    class: "java.lang.IllegalStateException".to_owned(),
                    message: Some("boom from cached method".to_owned()),
                }
            );
            assert!(!env.exception_check());
            env.delete_local_ref(entity);
            Ok(())
        })
        .expect("1.21 member resolution block");

    // 6. Concurrent resolution from 4 native threads sharing the same session.
    let mut handles = Vec::new();
    for _ in 0..4 {
        let s = session.clone();
        handles.push(std::thread::spawn(move || {
            s.with_members(|env, m| {
                let cls = m.class(env, "minecraft.entity")?;
                let entity = new_default_instance(env, &cls);
                env.delete_local_ref(cls);
                let get_id = m.method(
                    env,
                    "minecraft.entity.get_id",
                    ExpectedMethod::instance(&[], ReturnType::Primitive(Primitive::Int)),
                )?;
                let v = unsafe {
                    env.call_method_unchecked(
                        &entity,
                        get_id.instance_id("minecraft.entity.get_id")?,
                        ReturnType::Primitive(Primitive::Int),
                        &[],
                    )
                }
                .unwrap()
                .i()
                .unwrap();
                env.delete_local_ref(entity);
                assert_eq!(v, 777);
                Ok(())
            })
            .unwrap();
        }));
    }
    for h in handles {
        h.join().expect("concurrent worker panicked");
    }

    session.disconnect().expect("disconnect 1.21 session");
    assert!(matches!(
        session.with_members(|_, _| Ok(())),
        Err(BridgeError::Disconnected)
    ));
}

/// # Safety
/// Called only by `SessionHost` on its live Java 21 JVM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_SessionHost_checkMemberResolution121(
    _: *mut jni::sys::JNIEnv,
    _: jni::sys::jclass,
) -> jni::sys::jboolean {
    let passed = std::panic::catch_unwind(|| {
        exercise_member_resolution_121();
        std::thread::spawn(exercise_member_resolution_121)
            .join()
            .expect("native thread 1.21 member resolution panicked");
    });
    passed.is_ok()
}

fn exercise_member_resolution_12111() {
    use jni::signature::{JavaType, Primitive, ReturnType};
    use members::{ExpectedField, ExpectedMethod};

    let session = unsafe { session::Bridge::connect() }.expect("connect 1.21.11 fixture");
    assert_eq!(session.environment().minecraft_version, "1.21.11");

    session
        .with_members(|env, m| {
            // 1. All 5 version-specific-type symbols on 1.21.11.
            let entity_cls = m.class(env, "minecraft.entity")?;
            let entity = new_default_instance(env, &entity_cls);
            env.delete_local_ref(entity_cls);
            let fall_field = m.field(
                env,
                members::SYM_ENTITY_FALL_DISTANCE,
                ExpectedField::instance(JavaType::Primitive(Primitive::Double)),
            )?;
            unsafe {
                env.set_field_unchecked(
                    &entity,
                    fall_field.instance_id(members::SYM_ENTITY_FALL_DISTANCE)?,
                    jni::objects::JValue::Double(12.75),
                )
                .unwrap();
            }
            assert_eq!(m.read_entity_fall_distance(env, &entity)?, 12.75_f64);
            assert_eq!(m.read_entity_fall_distance(env, &entity)?, 12.75_f64);
            env.delete_local_ref(entity);

            let gr_cls = m.class(env, "minecraft.game_renderer")?;
            let gr = new_default_instance(env, &gr_cls);
            env.delete_local_ref(gr_cls);
            let cam_cls = m.class(env, "minecraft.camera")?;
            let cam = new_default_instance(env, &cam_cls);
            env.delete_local_ref(cam_cls);
            assert_eq!(
                m.call_game_renderer_get_fov(env, &gr, &cam, 0.5, true)?,
                85.25_f32
            );
            assert_eq!(
                m.call_game_renderer_get_fov(env, &gr, &cam, 0.5, true)?,
                85.25_f32
            );
            env.delete_local_ref(cam);
            env.delete_local_ref(gr);

            let cd_cls = m.class(env, "minecraft.item_cooldowns")?;
            let cd = new_default_instance(env, &cd_cls);
            env.delete_local_ref(cd_cls);
            let stack_cls = m.class(env, "minecraft.item_stack")?;
            let stack = new_default_instance(env, &stack_cls);
            env.delete_local_ref(stack_cls);
            assert_eq!(
                m.call_item_cooldown_percent(env, &cd, &stack, 0.5)?,
                0.25_f32
            );
            assert_eq!(
                m.call_item_cooldown_percent(env, &cd, &stack, 0.5)?,
                0.25_f32
            );
            env.delete_local_ref(stack);
            env.delete_local_ref(cd);

            let move_cls = m.class(env, "minecraft.move_entity_packet")?;
            let move_pkt = new_default_instance(env, &move_cls);
            env.delete_local_ref(move_cls);
            assert_eq!(m.call_move_entity_packet_y_rot(env, &move_pkt)?, 135.5_f32);
            assert_eq!(m.call_move_entity_packet_x_rot(env, &move_pkt)?, -45.25_f32);
            env.delete_local_ref(move_pkt);

            // 2. Version-scoped symbols on 1.21.11.
            assert!(m.is_symbol_in_version("minecraft.position_move_rotation"));
            assert!(!m.is_symbol_in_version("minecraft.set_entity_motion_packet.get_xa"));

            let pmr_cls = m
                .try_class(env, "minecraft.position_move_rotation")?
                .expect("1.21.11-only class must resolve on 1.21.11");
            let pmr = new_default_instance(env, &pmr_cls);
            env.delete_local_ref(pmr_cls);
            let y_rot = m
                .try_method(
                    env,
                    "minecraft.position_move_rotation.y_rot",
                    ExpectedMethod::instance(&[], ReturnType::Primitive(Primitive::Float)),
                )?
                .expect("1.21.11-only method must resolve on 1.21.11");
            let rot_val = unsafe {
                env.call_method_unchecked(
                    &pmr,
                    y_rot.instance_id("minecraft.position_move_rotation.y_rot")?,
                    ReturnType::Primitive(Primitive::Float),
                    &[],
                )
            }
            .unwrap()
            .f()
            .unwrap();
            assert_eq!(rot_val, 42.5_f32);
            env.delete_local_ref(pmr);

            assert!(
                m.try_method(
                    env,
                    "minecraft.set_entity_motion_packet.get_xa",
                    ExpectedMethod::instance(&[], ReturnType::Primitive(Primitive::Double)),
                )?
                .is_none()
            );
            assert!(matches!(
                m.method(
                    env,
                    "minecraft.set_entity_motion_packet.get_xa",
                    ExpectedMethod::instance(&[], ReturnType::Primitive(Primitive::Double)),
                ),
                Err(BridgeError::Mapping {
                    source: mc_mappings::ResolveError::AbsentInVersion { .. },
                    ..
                })
            ));
            Ok(())
        })
        .expect("1.21.11 member resolution block");

    session.disconnect().expect("disconnect 1.21.11 session");
}

/// # Safety
/// Called only by `SessionHost` on its live Java 21 JVM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_SessionHost_checkMemberResolution12111(
    _: *mut jni::sys::JNIEnv,
    _: jni::sys::jclass,
) -> jni::sys::jboolean {
    let passed = std::panic::catch_unwind(|| {
        exercise_member_resolution_12111();
        std::thread::spawn(exercise_member_resolution_12111)
            .join()
            .expect("native thread 1.21.11 member resolution panicked");
    });
    passed.is_ok()
}

fn exercise_signature_mismatch_and_absent() {
    use jni::signature::{JavaType, Primitive, ReturnType};
    use members::{ExpectedField, ExpectedMethod};

    let session = unsafe { session::Bridge::connect() }.expect("connect mismatch fixture");
    session
        .with_members(|env, m| {
            // 1. Caller expectation mismatch fails BEFORE JNI (even for an unloaded class).
            assert!(matches!(
                m.field(
                    env,
                    "minecraft.food_data.food_level",
                    ExpectedField::instance(JavaType::Primitive(Primitive::Int)),
                ),
                Err(BridgeError::Mapping {
                    source: mc_mappings::ResolveError::UnknownSymbol(_),
                    ..
                })
            ));
            assert!(matches!(
                m.method(
                    env,
                    "minecraft.food_data.get_food_level",
                    ExpectedMethod::instance(&[], ReturnType::Primitive(Primitive::Float)),
                ),
                Err(BridgeError::Mapping {
                    source: mc_mappings::ResolveError::InvalidData(_),
                    ..
                })
            ));
            assert_eq!(m.stats(), (0, 0, 0), "failed pre-JNI checks must not touch cache");

            // 2. Runtime JVM signature mismatches produce BridgeError::Java and clear exceptions,
            // reporting the semantic symbol without leaking runtime member names.
            assert!(matches!(
                m.field(
                    env,
                    "minecraft.entity.tick_count",
                    ExpectedField::instance(JavaType::Primitive(Primitive::Int)),
                ),
                Err(BridgeError::Java { ref class, message: Some(ref msg) })
                    if class == "java.lang.NoSuchFieldError"
                        && msg.contains("minecraft.entity.tick_count")
                        && !msg.contains("tickCount")
            ));
            assert!(!env.exception_check());

            assert!(matches!(
                m.field(
                    env,
                    "minecraft.entity.xo",
                    ExpectedField::instance(JavaType::Primitive(Primitive::Double)),
                ),
                Err(BridgeError::Java { ref class, .. }) if class == "java.lang.NoSuchFieldError"
            ));
            assert!(!env.exception_check());

            assert!(matches!(
                m.method(
                    env,
                    "minecraft.entity.get_id",
                    ExpectedMethod::instance(&[], ReturnType::Primitive(Primitive::Int)),
                ),
                Err(BridgeError::Java { ref class, .. }) if class == "java.lang.NoSuchMethodError"
            ));
            assert!(!env.exception_check());

            assert!(matches!(
                m.method(
                    env,
                    "minecraft.entity.is_alive",
                    ExpectedMethod::instance(&[], ReturnType::Primitive(Primitive::Boolean)),
                ),
                Err(BridgeError::Java { ref class, .. }) if class == "java.lang.NoSuchMethodError"
            ));
            assert!(!env.exception_check());

            // Missing class produces ClassNotFoundException.
            assert!(matches!(
                m.class(env, "minecraft.food_data"),
                Err(BridgeError::Java { ref class, .. }) if class == "java.lang.ClassNotFoundException"
            ));
            assert!(!env.exception_check());

            // Only the loaded Entity class was cached; failed fields/methods were NOT cached.
            let (classes, fields, methods) = m.stats();
            assert_eq!((classes, fields, methods), (1, 0, 0));
            Ok(())
        })
        .expect("mismatch & absent checks");

    session.disconnect().expect("disconnect mismatch session");
}

/// # Safety
/// Called only by `SessionHost` on its live Java 21 JVM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_SessionHost_checkSignatureMismatchAndAbsent(
    _: *mut jni::sys::JNIEnv,
    _: jni::sys::jclass,
) -> jni::sys::jboolean {
    let passed = std::panic::catch_unwind(|| {
        exercise_signature_mismatch_and_absent();
        std::thread::spawn(exercise_signature_mismatch_and_absent)
            .join()
            .expect("native thread mismatch check panicked");
    });
    passed.is_ok()
}

fn read_entity_id_in_session(session: &session::Session) -> i32 {
    use jni::signature::{Primitive, ReturnType};
    use members::ExpectedMethod;
    session
        .with_members(|env, m| {
            let cls = m.class(env, "minecraft.entity")?;
            let entity = new_default_instance(env, &cls);
            env.delete_local_ref(cls);
            let get_id = m.method(
                env,
                "minecraft.entity.get_id",
                ExpectedMethod::instance(&[], ReturnType::Primitive(Primitive::Int)),
            )?;
            let id = unsafe {
                env.call_method_unchecked(
                    &entity,
                    get_id.instance_id("minecraft.entity.get_id")?,
                    ReturnType::Primitive(Primitive::Int),
                    &[],
                )
            }
            .unwrap()
            .i()
            .unwrap();
            env.delete_local_ref(entity);
            Ok(id)
        })
        .expect("read entity id")
}

fn exercise_session_cache_on_active_loader(expected_id: i32) {
    let session = unsafe { session::Bridge::connect() }.expect("connect session switch fixture");
    assert_eq!(read_entity_id_in_session(&session), expected_id);
    assert_eq!(
        session.with_members(|_, m| Ok(m.stats())).unwrap(),
        (1, 0, 1)
    );

    // Explicit invalidation clears cached globals & member IDs while keeping session connected.
    session
        .invalidate_member_cache()
        .expect("invalidate member cache");
    assert_eq!(
        session.with_members(|_, m| Ok(m.stats())).unwrap(),
        (0, 0, 0)
    );
    assert_eq!(read_entity_id_in_session(&session), expected_id);
    assert_eq!(
        session.with_members(|_, m| Ok(m.stats())).unwrap(),
        (1, 0, 1)
    );

    session.disconnect().expect("disconnect session");
    assert!(matches!(
        session.invalidate_member_cache(),
        Err(BridgeError::Disconnected)
    ));

    // Dropping a session with populated cached JClass globals cleans up without harming the JVM.
    {
        let dropped = unsafe { session::Bridge::connect() }.expect("connect before drop");
        assert_eq!(read_entity_id_in_session(&dropped), expected_id);
        assert_eq!(
            dropped.with_members(|_, m| Ok(m.stats())).unwrap(),
            (1, 0, 1)
        );
    }
}

/// # Safety
/// Called only by `SessionHost` on its live Java 21 JVM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_SessionHost_checkSessionCacheOnActiveLoader(
    _: *mut jni::sys::JNIEnv,
    _: jni::sys::jclass,
    expected_entity_id: jni::sys::jint,
) -> jni::sys::jboolean {
    let passed = std::panic::catch_unwind(|| {
        exercise_session_cache_on_active_loader(expected_entity_id);
        std::thread::spawn(move || exercise_session_cache_on_active_loader(expected_entity_id))
            .join()
            .expect("native thread session cache check panicked");
    });
    passed.is_ok()
}

fn exercise_classloader_switch(
    loader_a_global: &jni::refs::Global<jni::objects::JObject<'static>>,
    loader_b_global: &jni::refs::Global<jni::objects::JObject<'static>>,
) {
    use jni::signature::{Primitive, ReturnType};
    use members::ExpectedMethod;

    let session =
        unsafe { session::Bridge::connect() }.expect("connect classloader switch fixture");
    session
        .with_members(|env, m| {
            let la = env.new_local_ref(loader_a_global).unwrap();
            let lb = env.new_local_ref(loader_b_global).unwrap();

            // Populate cache on loaderA -> Entity.getId() == 101.
            let cls_a = m.class(env, "minecraft.entity")?;
            let ent_a = new_default_instance(env, &cls_a);
            let get_id_a = m.method(
                env,
                "minecraft.entity.get_id",
                ExpectedMethod::instance(&[], ReturnType::Primitive(Primitive::Int)),
            )?;
            let id_a = unsafe {
                env.call_method_unchecked(
                    &ent_a,
                    get_id_a.instance_id("minecraft.entity.get_id")?,
                    ReturnType::Primitive(Primitive::Int),
                    &[],
                )
            }
            .unwrap()
            .i()
            .unwrap();
            env.delete_local_ref(ent_a);
            assert_eq!(id_a, 101);
            assert_eq!(m.stats(), (1, 0, 1));

            // Same classloader does not invalidate.
            assert!(!m.ensure_class_loader_in_env(env, &la)?);
            assert_eq!(m.stats(), (1, 0, 1));

            // Null classloader fails cleanly without invalidating.
            assert!(matches!(
                m.ensure_class_loader_in_env(env, &jni::objects::JObject::null()),
                Err(BridgeError::Jvm { .. })
            ));
            assert_eq!(m.stats(), (1, 0, 1));

            // Switching to loaderB invalidates cache and rebinds to loaderB.
            assert!(m.ensure_class_loader_in_env(env, &lb)?);
            assert_eq!(m.stats(), (0, 0, 0));

            let cls_b = m.class(env, "minecraft.entity")?;
            assert!(
                !env.is_same_object(&cls_a, &cls_b).unwrap(),
                "new classloader must yield a distinct JClass"
            );
            let ent_b = new_default_instance(env, &cls_b);
            let get_id_b = m.method(
                env,
                "minecraft.entity.get_id",
                ExpectedMethod::instance(&[], ReturnType::Primitive(Primitive::Int)),
            )?;
            let id_b = unsafe {
                env.call_method_unchecked(
                    &ent_b,
                    get_id_b.instance_id("minecraft.entity.get_id")?,
                    ReturnType::Primitive(Primitive::Int),
                    &[],
                )
            }
            .unwrap()
            .i()
            .unwrap();
            assert_eq!(id_b, 202);
            assert_eq!(m.stats(), (1, 0, 1));

            env.delete_local_ref(ent_b);
            env.delete_local_ref(cls_b);
            env.delete_local_ref(cls_a);
            env.delete_local_ref(lb);
            env.delete_local_ref(la);
            Ok(())
        })
        .expect("classloader switch block");

    session.disconnect().expect("disconnect switch session");
}

/// # Safety
/// Called only by `SessionHost` on its live Java 21 JVM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_SessionHost_checkClassLoaderSwitch(
    raw_env: *mut jni::sys::JNIEnv,
    _: jni::sys::jclass,
    loader_a: jni::sys::jobject,
    loader_b: jni::sys::jobject,
) -> jni::sys::jboolean {
    let mut unowned = unsafe { jni::EnvUnowned::from_raw(raw_env) };
    let globals = match unowned
        .with_env(|env| -> jni::errors::Result<_> {
            let la = unsafe { jni::objects::JObject::from_raw(env, loader_a) };
            let lb = unsafe { jni::objects::JObject::from_raw(env, loader_b) };
            let ga = env.new_global_ref(&la)?;
            let gb = env.new_global_ref(&lb)?;
            // Do not delete caller-owned JNI argument local refs.
            let _ = la.into_raw();
            let _ = lb.into_raw();
            Ok((ga, gb))
        })
        .into_outcome()
    {
        jni::Outcome::Ok(pair) => pair,
        jni::Outcome::Err(e) => panic!("promote loader args to global failed: {e}"),
        jni::Outcome::Panic(p) => std::panic::resume_unwind(p),
    };

    let (ga, gb) = globals;
    let passed = std::panic::catch_unwind(|| {
        exercise_classloader_switch(&ga, &gb);
        std::thread::scope(|scope| {
            scope
                .spawn(|| exercise_classloader_switch(&ga, &gb))
                .join()
                .expect("native thread classloader switch panicked");
        });
    });
    // Drop test-owned Globals on this already-attached Java thread.
    drop(ga);
    drop(gb);
    passed.is_ok()
}
