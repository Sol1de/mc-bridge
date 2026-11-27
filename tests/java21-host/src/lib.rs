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
#[path = "../../../src/environment.rs"]
mod environment;
#[path = "../../../src/error.rs"]
mod error;
#[path = "../../../src/session.rs"]
mod session;

use environment::Environment;
use error::{BridgeError, Result};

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

        let err = unsafe { Bridge::connect() }.expect_err("connect must fail with ConnectionFailed");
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

    let connection =
        unsafe { jvm_link::Connection::connect_existing() }.expect("connect_existing");
    let released = Arc::new(AtomicBool::new(false));
    let released_flag = released.clone();

    let err = session::Session::initialize(
        session::Backend::Jvm(connection),
        |backend, resources| {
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
        },
    )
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
