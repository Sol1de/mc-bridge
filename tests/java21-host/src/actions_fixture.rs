use jni::{
    jni_sig, jni_str,
    objects::{JClass, JObject},
    sys::{JNIEnv, jboolean, jclass, jobject},
};
use mc_bridge::{
    BlockPos, Bridge, BridgeError, Direction, Frame, GameOptions, GameTick, Hand, Hit, Key,
    PacketDecision, PacketEvent, PacketKind, Rotation, SessionState, UserInfo, Vec3,
};
use std::sync::{
    Arc, Barrier, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

/// # Safety
/// Called by the dedicated Java 21 fixture with its JVM alive.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_PlayerFixture_checkActions(
    _: *mut JNIEnv,
    _: jclass,
    in_world: jboolean,
) -> jboolean {
    std::panic::catch_unwind(|| {
        let session = unsafe { Bridge::connect() }.expect("connect actions fixture");

        let expected_uuid = ((0x0123456789abcdef_i64 as u64 as u128) << 64)
            | ((-0x0123456789abcdef_i64) as u64 as u128);
        assert_eq!(
            session.user().unwrap(),
            UserInfo {
                name: "AccountUser".to_owned(),
                uuid: expected_uuid,
            }
        );

        session.set_key(Key::Attack, true).unwrap();
        assert!(session.input().unwrap().contains(&(Key::Attack, true)));
        assert!(session.physical_key(Key::Attack).unwrap());
        assert!(session.physical_key(Key::Forward).unwrap());
        assert!(session.physical_key(Key::Drop).unwrap());
        session.set_key(Key::Attack, false).unwrap();
        assert!(session.physical_key(Key::Attack).unwrap());
        assert!(session.input().unwrap().contains(&(Key::Attack, false)));
        session.set_key(Key::Hotbar(8), true).unwrap();
        assert!(session.input().unwrap().contains(&(Key::Hotbar(8), true)));
        session.click_key(Key::Attack).unwrap();
        assert_eq!(session.input().unwrap().len(), 20);

        session.set_right_click_delay(4).unwrap();
        session.set_miss_time(7).unwrap();
        assert_eq!(session.right_click_delay().unwrap(), 4);
        assert_eq!(session.miss_time().unwrap(), 7);
        session.set_gamma(3.0).unwrap();
        assert_eq!(
            session.options().unwrap(),
            GameOptions {
                sensitivity: 0.75,
                fov_degrees: 80,
                gamma: 3.0
            }
        );
        if !in_world {
            assert_eq!(session.tick_scale().unwrap(), 1.0);
        }
        session.set_tick_scale(2.0).unwrap();
        assert_eq!(session.tick_scale().unwrap(), 2.0);
        assert_eq!(session.attack(58).unwrap(), in_world.then_some(()));

        for failure in [
            session.set_gamma(-1.0),
            session.set_miss_time(-1),
            session.set_right_click_delay(-1),
            session.set_tick_scale(f32::NAN),
            session.click_key(Key::Hotbar(9)),
            session.use_on(Hand::Main, Hit::Miss).map(|_| ()),
            session.send_chat("a\nb".to_owned()).map(|_| ()),
            session
                .set_attribute("minecraft:movement_speed", f64::INFINITY)
                .map(|_| ()),
        ] {
            assert!(matches!(failure, Err(BridgeError::InvalidArgument { .. })));
        }
        if in_world {
            assert!(matches!(
                session.attack(123),
                Err(BridgeError::InvalidArgument { .. })
            ));
            let pos = BlockPos { x: 1, y: 65, z: 2 };
            let face = Direction::North;
            let hit = Hit::Block {
                pos,
                face,
                location: Vec3 {
                    x: 1.5,
                    y: 65.5,
                    z: 2.25,
                },
                inside: true,
            };
            assert_eq!(session.use_on(Hand::Off, hit).unwrap(), Some(()));
            assert_eq!(session.destroy_progress().unwrap(), Some(0.0));
            assert_eq!(session.start_destroy(pos, face).unwrap(), Some(()));
            assert_eq!(session.destroy_progress().unwrap(), Some(0.25));
            assert_eq!(session.continue_destroy(pos, face).unwrap(), Some(()));
            assert_eq!(session.destroy_progress().unwrap(), Some(0.5));
            assert_eq!(session.stop_destroy().unwrap(), Some(()));
            assert_eq!(session.destroy_progress().unwrap(), Some(0.0));
        } else {
            let pos = BlockPos { x: 0, y: 0, z: 0 };
            for action in [
                session.interact(123, Hand::Off),
                session.use_item(Hand::Main),
                session.use_on(
                    Hand::Off,
                    Hit::Block {
                        pos,
                        face: Direction::Up,
                        inside: false,
                        location: Vec3 {
                            x: 0.0,
                            y: 0.0,
                            z: 0.0,
                        },
                    },
                ),
                session.release_use(),
                session.start_destroy(pos, Direction::North),
                session.continue_destroy(pos, Direction::East),
                session.stop_destroy(),
                session.swing(Hand::Off),
                session.set_attribute("minecraft:movement_speed", 1.0),
                session.send_chat("test".to_owned()),
            ] {
                assert_eq!(action.unwrap(), None);
            }
            assert_eq!(session.destroy_progress().unwrap(), None);
            assert_eq!(session.camera().unwrap(), None);
            assert_eq!(session.effects().unwrap(), None);
            assert_eq!(session.attributes().unwrap(), None);
            assert_eq!(session.item_cooldown().unwrap(), None);
        }
        session.disconnect().unwrap();
        assert!(matches!(session.user(), Err(BridgeError::Disconnected)));
    })
    .is_ok()
}

/// # Safety
/// Called on the dedicated fixture's game thread with its client's class.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_PlayerFixture_checkTiming(
    _: *mut JNIEnv,
    _: jclass,
    client: jclass,
) -> jboolean {
    std::panic::catch_unwind(|| {
        let session = Arc::new(unsafe { Bridge::connect() }.unwrap());
        let other = unsafe { Bridge::connect() }.unwrap();
        session.set_tick_scale(2.0).unwrap();
        assert_eq!(session.camera().unwrap().unwrap().fov_degrees, 90.0);
        assert_eq!(other.camera().unwrap().unwrap().fov_degrees, 90.0);

        let connection = unsafe { jvm_link::Connection::connect_existing() }.unwrap();
        let advance = |stage: i32| {
            connection
                .with_env(|env| {
                    let client = unsafe { JClass::from_raw(env, client) };
                    Ok(env
                        .call_static_method(
                            &client,
                            jni_str!("timingStage"),
                            jni_sig!("(I)F"),
                            &[stage.into()],
                        )?
                        .f()?)
                })
                .unwrap()
        };
        assert_eq!(advance(0), 40.0);
        assert_eq!(advance(1), 40.0);
        let camera = session.camera().unwrap().unwrap();
        assert_eq!(camera.fov_degrees, 82.5);
        assert!(camera.third_person);
        assert_eq!(
            camera.position,
            Vec3 {
                x: 1.0,
                y: 2.0,
                z: 3.0
            }
        );
        session.disconnect().unwrap();
        assert!(matches!(session.user(), Err(BridgeError::Disconnected)));
        assert_eq!(advance(1), 10.0);
        // The last tick-scale owner leaving restores the vanilla timer.
        assert_eq!(other.tick_scale().unwrap(), 1.0);
        assert_eq!(other.camera().unwrap().unwrap().fov_degrees, 82.5);
        other.disconnect().unwrap();
        let title_session = unsafe { Bridge::connect() }.unwrap();
        advance(2);
        assert_eq!(title_session.camera().unwrap(), None);
        title_session.set_tick_scale(2.0).unwrap();
        assert_eq!(advance(0), 40.0);
        // Slowing never lowers the level rate, so nothing keeps the game slow after release.
        title_session.set_tick_scale(0.5).unwrap();
        assert_eq!(advance(0), 20.0);
        title_session.disconnect().unwrap();
        connection.close().unwrap();
    })
    .is_ok()
}

/// # Safety
/// Called from a non-game thread with the fixture's game `ExecutorService` and `Minecraft` class.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_PlayerFixture_checkSubscriptions(
    _: *mut JNIEnv,
    _: jclass,
    executor: jobject,
    client: jclass,
) -> jboolean {
    std::panic::catch_unwind(|| {
        let connection = Arc::new(unsafe { jvm_link::Connection::connect_existing() }.unwrap());
        let (client_global, executor_global) = connection
            .with_env(|env| {
                let c = unsafe { JClass::from_raw(env, client) };
                let e = unsafe { JObject::from_raw(env, executor) };
                let cg = env.new_global_ref(&c)?;
                let eg = env.new_global_ref(&e)?;
                let _ = c.into_raw();
                let _ = e.into_raw();
                Ok((cg, eg))
            })
            .unwrap();

        let session = Arc::new(unsafe { Bridge::connect() }.unwrap());
        let call_stage = |stage: i32| {
            connection
                .with_env(|env| {
                    let cls = env.new_local_ref(&client_global)?;
                    let cls = env.cast_local::<JClass>(cls)?;
                    let exec = env.new_local_ref(&executor_global)?;
                    env.call_static_method(
                        &cls,
                        jni_str!("runSubscriptionStage"),
                        jni_sig!("(Ljava/util/concurrent/ExecutorService;I)V"),
                        &[(&exec).into(), stage.into()],
                    )?;
                    Ok(())
                })
                .unwrap();
        };
        let take_trace = |sess: &mc_bridge::Session| -> String {
            let conn = connection.clone();
            let cg = env_global_clone(&connection, &client_global);
            sess.run_on_game_thread(move || {
                conn.with_env(|env| {
                    let cls = env.new_local_ref(&cg)?;
                    let cls = env.cast_local::<JClass>(cls)?;
                    let s = env
                        .call_static_method(
                            &cls,
                            jni_str!("takeHookTrace"),
                            jni_sig!("()Ljava/lang/String;"),
                            &[],
                        )?
                        .l()?;
                    let s = env.cast_local::<jni::objects::JString>(s)?;
                    Ok(s.try_to_string(env)?)
                })
                .unwrap()
            })
            .unwrap()
        };

        // 1. Out of world vs in-world + riding + order + Frame partial_tick preservation.
        let events = Arc::new(Mutex::new(Vec::<String>::new()));
        let ev1 = events.clone();
        let pre_sub = session
            .subscribe_pre_tick(move || ev1.lock().unwrap().push("pre".to_owned()))
            .unwrap();
        let ev2 = events.clone();
        let tick_sub = session
            .subscribe_ticks(move |t: GameTick| {
                ev2.lock().unwrap().push(format!("tick:{}", t.index))
            })
            .unwrap();
        let ev3 = events.clone();
        let frame_sub = session
            .subscribe_frames(move |f: Frame| {
                assert!((0.0..1.0).contains(&f.partial_tick));
                ev3.lock()
                    .unwrap()
                    .push(format!("frame:{:.3}", f.partial_tick));
            })
            .unwrap();

        // Title screen (stage 0): only tick fires; pre_tick and frame do not.
        call_stage(0);
        assert_eq!(take_trace(&session), "tick");
        assert_eq!(*events.lock().unwrap(), vec!["tick:0"]);
        events.lock().unwrap().clear();

        // In world (stage 1): pre -> tick -> frame (and local partial_tick preserved despite clobber).
        call_stage(1);
        assert_eq!(take_trace(&session), "sendPosition,tick");
        assert_eq!(
            *events.lock().unwrap(),
            vec!["pre", "tick:1", "frame:0.625"]
        );
        events.lock().unwrap().clear();

        // Riding (stage 2): pre_tick skipped, tick + frame fire.
        call_stage(2);
        assert_eq!(take_trace(&session), "tick");
        assert_eq!(*events.lock().unwrap(), vec!["tick:2", "frame:0.875"]);
        events.lock().unwrap().clear();

        // A second mc-bridge copy must fail ownership before retransforming and wiping active hooks.
        let other_copy = unsafe { crate::api::session::Bridge::connect() }.unwrap();
        assert!(matches!(
            other_copy.set_tick_scale(2.0),
            Err(crate::error::BridgeError::UnsupportedEnvironment { .. })
        ));
        assert!(matches!(
            other_copy.camera(),
            Err(crate::error::BridgeError::UnsupportedEnvironment { .. })
        ));
        other_copy.disconnect().unwrap();
        call_stage(1);
        assert_eq!(
            *events.lock().unwrap(),
            vec!["pre", "tick:3", "frame:0.625"]
        );
        events.lock().unwrap().clear();

        // 2. Composition with TimingHooks (set_tick_scale + camera on same Minecraft & GameRenderer).
        session.set_tick_scale(2.0).unwrap();
        assert_eq!(session.camera().unwrap().unwrap().fov_degrees, 90.0);
        call_stage(1);
        assert_eq!(
            *events.lock().unwrap(),
            vec!["pre", "tick:4", "frame:0.625"]
        );
        events.lock().unwrap().clear();

        // 3. Callback panic is caught without crossing JNI and reported via take_error().
        let panic_sub = session
            .subscribe_ticks(|_| panic!("boom inside tick callback"))
            .unwrap();
        call_stage(0);
        assert_eq!(*events.lock().unwrap(), vec!["tick:5"]);
        events.lock().unwrap().clear();
        let err = panic_sub
            .take_error()
            .expect("panic must be reported to subscription");
        assert!(err.to_string().contains("boom inside tick callback"));
        assert!(panic_sub.take_error().is_none());
        panic_sub.unsubscribe().unwrap();

        // 4. Unsubscribe stops callbacks immediately, including self-unsubscribe inside callback.
        let self_sub_holder: Arc<Mutex<Option<mc_bridge::Subscription>>> =
            Arc::new(Mutex::new(None));
        let holder_cb = self_sub_holder.clone();
        let self_count = Arc::new(AtomicUsize::new(0));
        let self_count_cb = self_count.clone();
        *self_sub_holder.lock().unwrap() = Some(
            session
                .subscribe_ticks(move |_| {
                    self_count_cb.fetch_add(1, Ordering::SeqCst);
                    if let Some(sub) = holder_cb.lock().unwrap().as_ref() {
                        sub.unsubscribe().unwrap();
                    }
                })
                .unwrap(),
        );
        call_stage(0);
        call_stage(0);
        assert_eq!(self_count.load(Ordering::SeqCst), 1);
        assert!(
            !self_sub_holder
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .is_active()
        );
        drop(self_sub_holder);

        pre_sub.unsubscribe().unwrap();
        frame_sub.unsubscribe().unwrap();
        events.lock().unwrap().clear();
        call_stage(1);
        assert_eq!(*events.lock().unwrap(), vec!["tick:8"]);
        events.lock().unwrap().clear();
        tick_sub.unsubscribe().unwrap();
        call_stage(1);
        assert!(events.lock().unwrap().is_empty());

        // Verify subscribe_frames alone ignores tick's pick(1.0f) and receives only rendered pick(0.625f).
        let solo_frames = Arc::new(Mutex::new(Vec::<f32>::new()));
        let solo_cb = solo_frames.clone();
        let solo_frame_sub = session
            .subscribe_frames(move |f: Frame| solo_cb.lock().unwrap().push(f.partial_tick))
            .unwrap();
        call_stage(1);
        assert_eq!(*solo_frames.lock().unwrap(), vec![0.625]);
        solo_frames.lock().unwrap().clear();
        call_stage(3);
        assert_eq!(*solo_frames.lock().unwrap(), vec![0.625]);
        solo_frame_sub.unsubscribe().unwrap();

        let drop_count = Arc::new(AtomicUsize::new(0));
        let drop_count_cb = drop_count.clone();
        let drop_sub = session
            .subscribe_ticks(move |_| {
                drop_count_cb.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        call_stage(0);
        assert_eq!(drop_count.load(Ordering::SeqCst), 1);
        drop(drop_sub);
        call_stage(0);
        assert_eq!(drop_count.load(Ordering::SeqCst), 1);

        // 5. Cadence: 20 ± 1 ticks/s at scale 1 (50ms period on game executor).
        let cadence_count = Arc::new(AtomicUsize::new(0));
        let cadence_cb = cadence_count.clone();
        let cadence_sub = session
            .subscribe_ticks(move |_| {
                cadence_cb.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        session.set_tick_scale(1.0).unwrap();
        for _ in 0..20 {
            call_stage(0);
            std::thread::sleep(Duration::from_millis(50));
        }
        let observed = cadence_count.load(Ordering::SeqCst);
        assert!((19..=21).contains(&observed), "got {observed} ticks");
        cadence_sub.unsubscribe().unwrap();

        // 6. Re-entrant disconnect inside callback returns busy, stops further callbacks, retries cleanly.
        let s_reentrant = session.clone();
        let reentrant_seen = Arc::new(AtomicUsize::new(0));
        let reentrant_seen_cb = reentrant_seen.clone();
        let frame_after = Arc::new(AtomicUsize::new(0));
        let frame_after_cb = frame_after.clone();
        let _reentrant_tick = session
            .subscribe_ticks(move |_| {
                reentrant_seen_cb.fetch_add(1, Ordering::SeqCst);
                let err = s_reentrant.disconnect().unwrap_err();
                assert!(matches!(err, BridgeError::Jvm { .. }));
                assert_eq!(s_reentrant.state(), SessionState::Disconnecting);
            })
            .unwrap();
        let _reentrant_frame = session
            .subscribe_frames(move |_| {
                frame_after_cb.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        call_stage(1);
        assert_eq!(reentrant_seen.load(Ordering::SeqCst), 1);
        assert_eq!(frame_after.load(Ordering::SeqCst), 0);
        session.disconnect().unwrap();
        assert!(matches!(session.user(), Err(BridgeError::Disconnected)));
        assert_eq!(session.state(), SessionState::Disconnected);

        // Retry timer reset after a failed game-thread dispatch without clobbering a new owner.
        {
            let sa = unsafe { crate::api::session::Bridge::connect() }.unwrap();
            let sb = unsafe { crate::api::session::Bridge::connect() }.unwrap();
            let closed_dispatcher = Arc::new(crate::runtime::dispatch::Dispatcher::default());
            closed_dispatcher.release(&sa.backend).unwrap();
            let members = sa.members_arc().unwrap();

            sa.set_tick_scale(2.0).unwrap();
            sa.camera().unwrap().unwrap();
            assert!(matches!(
                sa.timing_hooks.release(
                    &sa.backend,
                    members,
                    Some((&closed_dispatcher, &sa.backend, members)),
                ),
                Err(crate::error::BridgeError::Cancelled)
            ));
            // A failed Tick timer reset must not leave Fov patched in the registry.
            assert!(
                crate::runtime::hooks::bytecode::lock_registry()
                    .classes
                    .is_empty()
            );
            assert_eq!(sb.tick_scale().unwrap(), 2.0);
            sa.timing_hooks
                .release(
                    &sa.backend,
                    members,
                    Some((&sa.dispatcher, &sa.backend, members)),
                )
                .unwrap();
            assert_eq!(sb.tick_scale().unwrap(), 1.0);

            sa.set_tick_scale(2.0).unwrap();
            assert!(matches!(
                sa.timing_hooks.release(
                    &sa.backend,
                    members,
                    Some((&closed_dispatcher, &sa.backend, members)),
                ),
                Err(crate::error::BridgeError::Cancelled)
            ));
            sb.set_tick_scale(4.0).unwrap();
            sa.timing_hooks
                .release(
                    &sa.backend,
                    members,
                    Some((&sa.dispatcher, &sa.backend, members)),
                )
                .unwrap();
            assert_eq!(sb.tick_scale().unwrap(), 4.0);

            sb.disconnect().unwrap();
            sa.disconnect().unwrap();
        }

        // 7. Reconnect reinstalls cleanly; foreign-thread disconnect drains running callback safely.
        let session2 = Arc::new(unsafe { Bridge::connect() }.unwrap());
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let entered_cb = entered.clone();
        let release_cb = release.clone();
        let finished = Arc::new(AtomicUsize::new(0));
        let finished_cb = finished.clone();
        let _drain_sub = session2
            .subscribe_ticks(move |_| {
                entered_cb.wait();
                release_cb.wait();
                finished_cb.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        let conn_bg = connection.clone();
        let cg_bg = env_global_clone(&connection, &client_global);
        let eg_bg = env_global_obj_clone(&connection, &executor_global);
        let tick_handle = std::thread::spawn(move || {
            conn_bg
                .with_env(|env| {
                    let cls = env.new_local_ref(&cg_bg)?;
                    let cls = env.cast_local::<JClass>(cls)?;
                    let exec = env.new_local_ref(&eg_bg)?;
                    env.call_static_method(
                        &cls,
                        jni_str!("runSubscriptionStage"),
                        jni_sig!("(Ljava/util/concurrent/ExecutorService;I)V"),
                        &[(&exec).into(), 0i32.into()],
                    )?;
                    Ok(())
                })
                .unwrap();
        });
        entered.wait();
        let s2_disc = session2.clone();
        let disc_handle = std::thread::spawn(move || {
            s2_disc.disconnect().unwrap();
        });
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(finished.load(Ordering::SeqCst), 0);
        release.wait();
        tick_handle.join().unwrap();
        disc_handle.join().unwrap();
        assert_eq!(finished.load(Ordering::SeqCst), 1);
        assert_eq!(session2.state(), SessionState::Disconnected);

        // 8. Reconnect one more time after foreign-thread disconnect and confirm hooks still work.
        let session3 = unsafe { Bridge::connect() }.unwrap();
        let count3 = Arc::new(AtomicUsize::new(0));
        let count3_cb = count3.clone();
        let sub3 = session3
            .subscribe_ticks(move |_| {
                count3_cb.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        call_stage(0);
        assert_eq!(count3.load(Ordering::SeqCst), 1);

        // 9. Hooks owned by another mc-bridge copy block new rewrites; the failed subscribe rolls
        // back (new GameRenderer entry dropped, Minecraft guard binding detached) and the tick
        // hook keeps working.
        let hooks_owner = |value: Option<i64>| -> i64 {
            connection
                .with_env(|env| {
                    let cls = env.find_class(jni_str!("java/lang/McBridgeHooks"))?;
                    if let Some(value) = value {
                        env.set_static_field(&cls, jni_str!("owner"), jni_sig!("J"), value.into())?;
                    }
                    Ok(env
                        .get_static_field(&cls, jni_str!("owner"), jni_sig!("J"))?
                        .j()?)
                })
                .unwrap()
        };
        let token = hooks_owner(None);
        assert_ne!(token, 0);
        hooks_owner(Some(token ^ 1));
        assert!(matches!(
            session3.subscribe_frames(|_| {}),
            Err(BridgeError::UnsupportedEnvironment { .. })
        ));
        let blocked = unsafe { Bridge::connect() }.unwrap();
        assert!(matches!(
            blocked.subscribe_ticks(|_| {}),
            Err(BridgeError::UnsupportedEnvironment { .. })
        ));
        blocked.disconnect().unwrap();
        assert_eq!(hooks_owner(Some(token)), token);
        let frames3 = Arc::new(AtomicUsize::new(0));
        let frames3_cb = frames3.clone();
        let frame_sub3 = session3
            .subscribe_frames(move |_| {
                frames3_cb.fetch_add(1, Ordering::SeqCst);
            })
            .unwrap();
        call_stage(1);
        assert_eq!(count3.load(Ordering::SeqCst), 2);
        assert_eq!(frames3.load(Ordering::SeqCst), 1);
        frame_sub3.unsubscribe().unwrap();
        sub3.unsubscribe().unwrap();
        session3.disconnect().unwrap();
        // The last hook leaving frees the hooks for other copies.
        assert_eq!(hooks_owner(None), 0);

        drop(client_global);
        drop(executor_global);
        connection.close().unwrap();
    })
    .is_ok()
}

fn env_global_clone(
    connection: &jvm_link::Connection,
    global: &jni::refs::Global<JClass<'static>>,
) -> jni::refs::Global<JClass<'static>> {
    connection
        .with_env(|env| {
            let local = env.new_local_ref(global)?;
            Ok(env.new_global_ref(&local)?)
        })
        .unwrap()
}

fn env_global_obj_clone(
    connection: &jvm_link::Connection,
    global: &jni::refs::Global<JObject<'static>>,
) -> jni::refs::Global<JObject<'static>> {
    connection
        .with_env(|env| {
            let local = env.new_local_ref(global)?;
            Ok(env.new_global_ref(&local)?)
        })
        .unwrap()
}

/// # Safety
/// Called from a non-game thread with the fixture's game `ExecutorService`, `Minecraft` class, and version.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_PlayerFixture_checkPackets(
    raw_env: *mut JNIEnv,
    _: jclass,
    executor: jobject,
    client: jclass,
    version: jni::sys::jstring,
) -> jboolean {
    std::panic::catch_unwind(|| {
        let legacy = crate::jstring_to_rust(raw_env, version) == "1.21";
        let connection = Arc::new(unsafe { jvm_link::Connection::connect_existing() }.unwrap());
        let (client_global, executor_global) = connection
            .with_env(|env| {
                let c = unsafe { JClass::from_raw(env, client) };
                let e = unsafe { JObject::from_raw(env, executor) };
                let cg = env.new_global_ref(&c)?;
                let eg = env.new_global_ref(&e)?;
                let _ = c.into_raw();
                let _ = e.into_raw();
                Ok((cg, eg))
            })
            .unwrap();

        let call_pkt = |stage: i32| {
            connection
                .with_env(|env| {
                    let cls = env.new_local_ref(&client_global)?;
                    let cls = env.cast_local::<JClass>(cls)?;
                    let exec = env.new_local_ref(&executor_global)?;
                    env.call_static_method(
                        &cls,
                        jni_str!("runPacketStage"),
                        jni_sig!("(Ljava/util/concurrent/ExecutorService;IZ)V"),
                        &[(&exec).into(), stage.into(), legacy.into()],
                    )?;
                    Ok(())
                })
                .unwrap();
        };
        let take_trace = |sess: &mc_bridge::Session| -> String {
            let conn = connection.clone();
            let cg = env_global_clone(&connection, &client_global);
            sess.run_on_game_thread(move || {
                conn.with_env(|env| {
                    let cls = env.new_local_ref(&cg)?;
                    let cls = env.cast_local::<JClass>(cls)?;
                    let s = env
                        .call_static_method(
                            &cls,
                            jni_str!("takeHookTrace"),
                            jni_sig!("()Ljava/lang/String;"),
                            &[],
                        )?
                        .l()?;
                    let s = env.cast_local::<jni::objects::JString>(s)?;
                    Ok(s.try_to_string(env)?)
                })
                .unwrap()
            })
            .unwrap()
        };

        let session = Arc::new(unsafe { Bridge::connect() }.unwrap());
        assert!(matches!(
            session.subscribe_packets(&[], |_| PacketDecision::Pass),
            Err(BridgeError::InvalidArgument { argument: "kinds", .. })
        ));

        call_pkt(0);

        let seen = Arc::new(Mutex::new(Vec::<PacketEvent>::new()));
        let seen_cb = seen.clone();
        let mode = Arc::new(Mutex::new(PacketDecision::Pass));
        let mode_cb = mode.clone();
        let mutate_invalid = Arc::new(Mutex::new(false));
        let mutate_invalid_cb = mutate_invalid.clone();
        let zero_motion = Arc::new(Mutex::new(true));
        let zero_motion_cb = zero_motion.clone();
        let add_outgoing = Arc::new(Mutex::new(10.0_f64));
        let add_outgoing_cb = add_outgoing.clone();

        let sub = session
            .subscribe_packets(
                &[
                    PacketKind::EntityMotion,
                    PacketKind::EntityPosition,
                    PacketKind::MovePlayer,
                ],
                move |event| {
                    seen_cb.lock().unwrap().push(event.clone());
                    if *mutate_invalid_cb.lock().unwrap() {
                        match event {
                            PacketEvent::EntityMotion { velocity, .. } => velocity.x = f64::NAN,
                            PacketEvent::MovePlayer {
                                rotation, position, ..
                            } => {
                                if let Some(p) = position {
                                    p.x = f64::INFINITY;
                                }
                                if let Some(r) = rotation {
                                    r.yaw = f32::NAN;
                                }
                            }
                            PacketEvent::EntityPosition { .. } => {}
                        }
                        return PacketDecision::Hold;
                    }
                    match event {
                        PacketEvent::EntityMotion { velocity, .. } => {
                            if *zero_motion_cb.lock().unwrap() {
                                *velocity = Vec3 {
                                    x: 0.0,
                                    y: 0.0,
                                    z: 0.0,
                                };
                            }
                        }
                        PacketEvent::MovePlayer {
                            position,
                            rotation,
                            on_ground,
                        } => {
                            if let Some(pos) = position {
                                pos.x += *add_outgoing_cb.lock().unwrap();
                            }
                            if let Some(rot) = rotation {
                                rot.yaw += 5.0;
                            }
                            *on_ground = !*on_ground;
                        }
                        PacketEvent::EntityPosition { .. } => {}
                    }
                    *mode_cb.lock().unwrap()
                },
            )
            .unwrap();

        // 1. EntityMotion velocity replaced with zero -> body receives 0,0,0.
        call_pkt(1);
        assert_eq!(take_trace(&session), "body:motion:58:0.0,0.0,0.0");

        // 2. EntityPosition: Teleport (with 1.21.11 Relative), Move (VecDeltaCodec + versioned rot), 1.21.11 Sync.
        call_pkt(2);
        call_pkt(3);
        call_pkt(4);
        let expected_tp_pos = if legacy {
            Vec3 {
                x: 12.0,
                y: 65.0,
                z: -4.0,
            }
        } else {
            Vec3 {
                x: 16.0,
                y: 65.0,
                z: -4.0,
            }
        };
        let expected_move_rot = if legacy {
            Rotation {
                yaw: 90.0,
                pitch: -90.0,
            }
        } else {
            Rotation {
                yaw: 135.5,
                pitch: -45.25,
            }
        };
        {
            let events = seen.lock().unwrap();
            assert_eq!(
                events[1],
                PacketEvent::EntityPosition {
                    entity_id: 58,
                    position: expected_tp_pos,
                    rotation: Rotation {
                        yaw: 90.0,
                        pitch: -45.0
                    },
                    on_ground: true,
                    teleport: true,
                }
            );
            assert_eq!(
                events[2],
                PacketEvent::EntityPosition {
                    entity_id: 58,
                    position: Vec3 {
                        x: 11.0,
                        y: 19.5,
                        z: 32.0
                    },
                    rotation: expected_move_rot,
                    on_ground: false,
                    teleport: false,
                }
            );
            if !legacy {
                assert_eq!(
                    events[3],
                    PacketEvent::EntityPosition {
                        entity_id: 58,
                        position: Vec3 {
                            x: 1.0,
                            y: 2.0,
                            z: 3.0
                        },
                        rotation: Rotation {
                            yaw: 45.0,
                            pitch: 15.0
                        },
                        on_ground: true,
                        teleport: true,
                    }
                );
            }
        }
        let expected_body = if legacy {
            "body:teleport:58,body:move:false"
        } else {
            "body:teleport:58,body:move:false,body:sync:58"
        };
        assert_eq!(take_trace(&session), expected_body);
        seen.lock().unwrap().clear();

        // 3. Outgoing MovePlayer: filters out non-MovePlayer & inactive listener; mutates present fields & preserves absent parts.
        call_pkt(5);
        call_pkt(6);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                PacketEvent::MovePlayer {
                    position: Some(Vec3 {
                        x: 2.0,
                        y: 64.0,
                        z: 3.0
                    }),
                    rotation: Some(Rotation {
                        yaw: 15.0,
                        pitch: 30.0
                    }),
                    on_ground: false,
                },
                PacketEvent::MovePlayer {
                    position: Some(Vec3 {
                        x: 7.0,
                        y: 0.0,
                        z: 0.0
                    }),
                    rotation: None,
                    on_ground: false,
                },
                PacketEvent::MovePlayer {
                    position: None,
                    rotation: Some(Rotation {
                        yaw: 45.0,
                        pitch: 10.0
                    }),
                    on_ground: true,
                },
            ]
        );
        // Note: mp.x == 12.0 triggers nested send(7.0) which is also intercepted -> 17.0!
        assert_eq!(
            take_trace(&session),
            "body:send:other,body:send:9:0:false,body:send:12:20:true,body:send:17:0:true,body:send:99:50:false"
        );
        seen.lock().unwrap().clear();

        // 4. Drop decision suppresses delivery.
        *mode.lock().unwrap() = PacketDecision::Drop;
        call_pkt(8);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(take_trace(&session), "");
        seen.lock().unwrap().clear();

        // 5. Invalid non-finite mutation: passes unchanged, overrides Hold, reports error to subscription.
        *mutate_invalid.lock().unwrap() = true;
        call_pkt(1);
        call_pkt(5);
        assert_eq!(
            take_trace(&session),
            "body:motion:58:3.0,1.0,-2.0,body:send:other,body:send:9:0:false,body:send:2:15:false"
        );
        assert!(matches!(
            sub.take_error(),
            Some(BridgeError::InvalidArgument {
                argument: "velocity",
                ..
            })
        ));
        assert!(matches!(
            sub.take_error(),
            Some(BridgeError::InvalidArgument { .. })
        ));
        assert!(sub.take_error().is_none());
        *mutate_invalid.lock().unwrap() = false;
        seen.lock().unwrap().clear();

        // 6. Hold & selective release_held in arrival order with one-use bypass (nested send still intercepted).
        *mode.lock().unwrap() = PacketDecision::Hold;
        call_pkt(1);
        call_pkt(5);
        call_pkt(7);
        assert_eq!(take_trace(&session), "body:send:other,body:send:9:0:false");
        seen.lock().unwrap().clear();

        *mode.lock().unwrap() = PacketDecision::Pass;
        session.release_held(PacketKind::MovePlayer).unwrap();
        // Released 12.0 triggers nested send(7.0 -> 17.0), then released 14.0!
        assert_eq!(
            take_trace(&session),
            "body:send:12:20:true,body:send:17:0:true,body:send:14:0:true"
        );
        assert_eq!(seen.lock().unwrap().len(), 1); // Only the nested send!
        seen.lock().unwrap().clear();

        // EntityMotion was still held until release_held(EntityMotion).
        session.release_held(PacketKind::EntityMotion).unwrap();
        assert_eq!(take_trace(&session), "body:motion:58:0.0,0.0,0.0");
        assert!(seen.lock().unwrap().is_empty());

        // 7. Off-game-thread incoming packet passes through hook transparently, then intercepted on game thread.
        connection
            .with_env(|env| {
                let cls = env.new_local_ref(&client_global)?;
                let cls = env.cast_local::<JClass>(cls)?;
                env.call_static_method(
                    &cls,
                    jni_str!("packetOffThreadMotion"),
                    jni_sig!("()V"),
                    &[],
                )?;
                Ok(())
            })
            .unwrap();
        // Drain executor once so the dispatched motion runs on game thread.
        call_pkt(2);
        assert_eq!(take_trace(&session), "body:motion:58:0.0,0.0,0.0,body:teleport:58");
        seen.lock().unwrap().clear();

        // 8. Simulated server disconnect discards held packets.
        *mode.lock().unwrap() = PacketDecision::Hold;
        call_pkt(1);
        call_pkt(7);
        assert_eq!(take_trace(&session), "");
        call_pkt(9); // New ClientPacketListener
        *mode.lock().unwrap() = PacketDecision::Pass;
        session.release_held(PacketKind::MovePlayer).unwrap();
        session.release_held(PacketKind::EntityMotion).unwrap();
        assert_eq!(take_trace(&session), "");

        // 9. Unsubscribe releases held packets for that kind and stops future callbacks.
        *mode.lock().unwrap() = PacketDecision::Hold;
        call_pkt(7);
        assert_eq!(take_trace(&session), "");
        seen.lock().unwrap().clear();
        sub.unsubscribe().unwrap();
        assert_eq!(take_trace(&session), "body:send:14:0:true");
        call_pkt(7);
        assert_eq!(take_trace(&session), "body:send:4:0:false");
        assert!(seen.lock().unwrap().is_empty());

        // 9b. Multi-subscriber precedence (Drop > Hold), mutation chaining + invalid rollback,
        // remaining-subscriber hold retention, self-unsubscribe+Hold pass-through, and re-entrant
        // callback non-deadlock.
        let sub_a_decision = Arc::new(Mutex::new(PacketDecision::Hold));
        let sub_a_dec_cb = sub_a_decision.clone();
        let sub_a = session
            .subscribe_packets(&[PacketKind::MovePlayer], move |event| {
                if let PacketEvent::MovePlayer {
                    position: Some(pos),
                    ..
                } = event
                {
                    pos.x += 1.0;
                }
                *sub_a_dec_cb.lock().unwrap()
            })
            .unwrap();
        let sub_b_invalid = Arc::new(Mutex::new(false));
        let sub_b_invalid_cb = sub_b_invalid.clone();
        let sub_b_decision = Arc::new(Mutex::new(PacketDecision::Drop));
        let sub_b_dec_cb = sub_b_decision.clone();
        let sub_b = session
            .subscribe_packets(&[PacketKind::MovePlayer], move |event| {
                if let PacketEvent::MovePlayer {
                    position: Some(pos),
                    ..
                } = event
                {
                    if *sub_b_invalid_cb.lock().unwrap() {
                        pos.x = f64::NAN;
                    } else {
                        pos.x += 2.0;
                    }
                }
                *sub_b_dec_cb.lock().unwrap()
            })
            .unwrap();

        // Drop beats Hold.
        call_pkt(7);
        assert_eq!(take_trace(&session), "");
        session.release_held(PacketKind::MovePlayer).unwrap();
        assert_eq!(take_trace(&session), "");

        // Chained mutations apply in order (4 + 1 + 2 = 7); invalid second mutation falls back to unchanged packet (4).
        *sub_a_decision.lock().unwrap() = PacketDecision::Pass;
        *sub_b_decision.lock().unwrap() = PacketDecision::Pass;
        call_pkt(7);
        assert_eq!(take_trace(&session), "body:send:7:0:false");
        *sub_b_invalid.lock().unwrap() = true;
        call_pkt(7);
        assert_eq!(take_trace(&session), "body:send:4:0:false");
        assert!(matches!(
            sub_b.take_error(),
            Some(BridgeError::InvalidArgument { .. })
        ));
        *sub_b_invalid.lock().unwrap() = false;

        // Unsubscribing one subscriber keeps held packets while the second subscriber is still active.
        *sub_a_decision.lock().unwrap() = PacketDecision::Hold;
        call_pkt(7);
        assert_eq!(take_trace(&session), "");
        sub_a.unsubscribe().unwrap();
        assert_eq!(take_trace(&session), "");
        sub_b.unsubscribe().unwrap();
        assert_eq!(take_trace(&session), "body:send:7:0:false");

        // Self-unsubscribing inside a callback and returning Hold must pass the packet through.
        let self_hold_slot: Arc<Mutex<Option<mc_bridge::Subscription>>> =
            Arc::new(Mutex::new(None));
        let self_hold_cb = self_hold_slot.clone();
        *self_hold_slot.lock().unwrap() = Some(
            session
                .subscribe_packets(&[PacketKind::MovePlayer], move |_| {
                    if let Some(s) = self_hold_cb.lock().unwrap().as_ref() {
                        s.unsubscribe().unwrap();
                    }
                    PacketDecision::Hold
                })
                .unwrap(),
        );
        call_pkt(7);
        assert_eq!(take_trace(&session), "body:send:4:0:false");
        drop(self_hold_slot);

        // Re-entering a packet callback on the same thread (via release_held triggering nested send)
        // must not deadlock and must record an error on the subscription.
        let s_reenter = session.clone();
        let reenter_step = Arc::new(AtomicUsize::new(0));
        let reenter_step_cb = reenter_step.clone();
        let reenter_sub = session
            .subscribe_packets(&[PacketKind::MovePlayer], move |event| {
                let step = reenter_step_cb.fetch_add(1, Ordering::SeqCst);
                if step == 0 {
                    if let PacketEvent::MovePlayer {
                        position: Some(pos),
                        ..
                    } = event
                    {
                        pos.x = 12.0;
                    }
                    return PacketDecision::Hold;
                }
                if step == 1 {
                    s_reenter.release_held(PacketKind::MovePlayer).unwrap();
                }
                PacketDecision::Pass
            })
            .unwrap();
        call_pkt(7); // step 0: holds mp with x=12.0
        call_pkt(7); // step 1: calls release_held -> replays x=12.0 -> nested send(7.0) -> re-entry rejected!
        assert_eq!(
            take_trace(&session),
            "body:send:12:0:false,body:send:7:0:false,body:send:4:0:false"
        );
        let reenter_err = reenter_sub
            .take_error()
            .expect("re-entrant packet callback must record error");
        assert!(reenter_err.to_string().contains("re-entrant"));
        reenter_sub.unsubscribe().unwrap();

        // 9c. Re-entrant world/player reads inside a MovePlayer callback triggered by use_item()
        // must not deadlock on world_cache.
        let s_use = session.clone();
        let use_cb_seen = Arc::new(AtomicUsize::new(0));
        let use_cb_seen_clone = use_cb_seen.clone();
        let use_sub = session
            .subscribe_packets(&[PacketKind::MovePlayer], move |_| {
                let player = s_use.player().unwrap().expect("player inside callback");
                let world = s_use.world().unwrap().expect("world inside callback");
                assert_eq!(player.entity.entity_id, 57);
                assert_eq!(world.dimension, "minecraft:overworld");
                use_cb_seen_clone.fetch_add(1, Ordering::SeqCst);
                PacketDecision::Pass
            })
            .unwrap();
        assert_eq!(session.use_item(Hand::Main).unwrap(), Some(()));
        assert_eq!(use_cb_seen.load(Ordering::SeqCst), 1);
        let _ = take_trace(&session);
        use_sub.unsubscribe().unwrap();

        // 9d. Two concurrent sessions: releasing/disconnecting one session must not replay the
        // packet into another observing session; dual-Hold handles both release orders and
        // preserves arrival order across transferred packets.
        let observer = unsafe { Bridge::connect() }.unwrap();
        let observer_seen = Arc::new(AtomicUsize::new(0));
        let observer_seen_cb = observer_seen.clone();
        let obs_sub = observer
            .subscribe_packets(&[PacketKind::MovePlayer], move |_| {
                observer_seen_cb.fetch_add(1, Ordering::SeqCst);
                PacketDecision::Pass
            })
            .unwrap();
        let holder = unsafe { Bridge::connect() }.unwrap();
        let hold_sub = holder
            .subscribe_packets(&[PacketKind::MovePlayer], |_| PacketDecision::Hold)
            .unwrap();
        call_pkt(7);
        assert_eq!(observer_seen.load(Ordering::SeqCst), 1);
        assert_eq!(take_trace(&session), "");
        holder.disconnect().unwrap();
        drop(hold_sub);
        assert_eq!(take_trace(&session), "body:send:4:0:false");
        assert_eq!(
            observer_seen.load(Ordering::SeqCst),
            1,
            "replayed packet from disconnecting session must not re-enter observer"
        );
        obs_sub.unsubscribe().unwrap();

        // Dual-Hold forward release (first holder releases first) + arrival order preservation:
        // P1 (x=4) held by both A and B; P2 (x=8) held only by B. When A releases P1, B must
        // deliver P1 before P2.
        let holder_a = unsafe { Bridge::connect() }.unwrap();
        let sub_ha = holder_a
            .subscribe_packets(&[PacketKind::MovePlayer], |ev| match ev {
                PacketEvent::MovePlayer {
                    position: Some(pos),
                    ..
                } if (pos.x - 4.0).abs() < 0.01 => PacketDecision::Hold,
                _ => PacketDecision::Pass,
            })
            .unwrap();
        let sub_hb = observer
            .subscribe_packets(&[PacketKind::MovePlayer], |_| PacketDecision::Hold)
            .unwrap();
        call_pkt(7); // x=4: dual-held by holder_a and observer
        call_pkt(8); // x=8: held only by observer
        assert_eq!(take_trace(&session), "");
        holder_a.release_held(PacketKind::MovePlayer).unwrap();
        assert_eq!(take_trace(&session), "");
        observer.release_held(PacketKind::MovePlayer).unwrap();
        assert_eq!(
            take_trace(&session),
            "body:send:4:0:false,body:send:8:0:false"
        );

        // Dual-Hold reverse release: second holder releases first, then first holder releases
        // -> packet delivers immediately instead of getting trapped in second holder's queue.
        call_pkt(7); // x=4: dual-held by holder_a and observer
        assert_eq!(take_trace(&session), "");
        observer.release_held(PacketKind::MovePlayer).unwrap();
        assert_eq!(take_trace(&session), "");
        holder_a.release_held(PacketKind::MovePlayer).unwrap();
        assert_eq!(take_trace(&session), "body:send:4:0:false");

        sub_ha.unsubscribe().unwrap();
        sub_hb.unsubscribe().unwrap();
        holder_a.disconnect().unwrap();
        observer.disconnect().unwrap();

        // 9e. Earlier subscriber finishes and returns Pass while later subscriber triggers a
        // nested packet via use_item(): earlier subscriber must receive the nested packet
        // without a spurious re-entrancy error.
        let earlier_seen = Arc::new(AtomicUsize::new(0));
        let earlier_seen_cb = earlier_seen.clone();
        let sub_earlier = session
            .subscribe_packets(&[PacketKind::MovePlayer], move |_| {
                earlier_seen_cb.fetch_add(1, Ordering::SeqCst);
                PacketDecision::Pass
            })
            .unwrap();
        let s_nested = session.clone();
        let nested_fired = Arc::new(AtomicUsize::new(0));
        let nested_fired_cb = nested_fired.clone();
        let sub_later = session
            .subscribe_packets(&[PacketKind::MovePlayer], move |_| {
                if nested_fired_cb.fetch_add(1, Ordering::SeqCst) == 0 {
                    assert_eq!(s_nested.use_item(Hand::Main).unwrap(), Some(()));
                }
                PacketDecision::Pass
            })
            .unwrap();
        call_pkt(7);
        assert_eq!(earlier_seen.load(Ordering::SeqCst), 2);
        assert!(sub_earlier.take_error().is_none());
        let _ = take_trace(&session);
        sub_later.unsubscribe().unwrap();
        sub_earlier.unsubscribe().unwrap();

        // 9f. Null gameMode / null connection while level and player are set return Ok(None).
        call_pkt(11); // gameMode = null
        assert_eq!(session.player().unwrap(), None);
        assert_eq!(session.use_item(Hand::Main).unwrap(), None);
        call_pkt(10); // connection = null
        assert_eq!(session.send_chat("hello".to_owned()).unwrap(), None);
        call_pkt(12); // restore gameMode and connection
        assert!(session.player().unwrap().is_some());

        // 9g. If a later subscriber calls release_held() after an earlier subscriber mutated and
        // returned Hold, the stale Hold is rejected by epoch AND the velocity mutation is kept.
        let sub_mut_hold = session
            .subscribe_packets(&[PacketKind::EntityMotion], |ev| {
                if let PacketEvent::EntityMotion { velocity, .. } = ev {
                    *velocity = Vec3 {
                        x: 0.0,
                        y: 0.0,
                        z: 0.0,
                    };
                }
                PacketDecision::Hold
            })
            .unwrap();
        let s_rel = session.clone();
        let sub_rel = session
            .subscribe_packets(&[PacketKind::EntityMotion], move |_| {
                s_rel.release_held(PacketKind::EntityMotion).unwrap();
                PacketDecision::Pass
            })
            .unwrap();
        call_pkt(1);
        assert_eq!(take_trace(&session), "body:motion:58:0.0,0.0,0.0");
        sub_rel.unsubscribe().unwrap();
        sub_mut_hold.unsubscribe().unwrap();

        // 9h. A worker thread calling release_held() while P1 is queued and P2 is inside a Hold
        // callback on the game thread must deliver P1 before P2 (arrival order preserved).
        let p2_entered = Arc::new(Barrier::new(2));
        let p2_release = Arc::new(Barrier::new(2));
        let p2_entered_cb = p2_entered.clone();
        let p2_release_cb = p2_release.clone();
        let worker_order_step = Arc::new(AtomicUsize::new(0));
        let worker_order_step_cb = worker_order_step.clone();
        let sub_worker_order = session
            .subscribe_packets(&[PacketKind::MovePlayer], move |_| {
                if worker_order_step_cb.fetch_add(1, Ordering::SeqCst) == 1 {
                    p2_entered_cb.wait();
                    p2_release_cb.wait();
                }
                PacketDecision::Hold
            })
            .unwrap();
        call_pkt(7); // P1 (x=4) queued in state.held
        assert_eq!(take_trace(&session), "");
        let conn_p2 = connection.clone();
        let cg_p2 = env_global_clone(&connection, &client_global);
        let eg_p2 = env_global_obj_clone(&connection, &executor_global);
        let p2_thread = std::thread::spawn(move || {
            conn_p2
                .with_env(|env| {
                    let cls = env.new_local_ref(&cg_p2)?;
                    let cls = env.cast_local::<JClass>(cls)?;
                    let exec = env.new_local_ref(&eg_p2)?;
                    env.call_static_method(
                        &cls,
                        jni_str!("runPacketStage"),
                        jni_sig!("(Ljava/util/concurrent/ExecutorService;IZ)V"),
                        &[(&exec).into(), 8i32.into(), legacy.into()],
                    )?;
                    Ok(())
                })
                .unwrap();
        });
        p2_entered.wait();
        let s_worker = session.clone();
        let worker_rel =
            std::thread::spawn(move || s_worker.release_held(PacketKind::MovePlayer).unwrap());
        // Let the worker thread queue its game-thread release task while P2 is still in callback.
        std::thread::sleep(Duration::from_millis(30));
        p2_release.wait();
        p2_thread.join().unwrap();
        worker_rel.join().unwrap();
        assert_eq!(
            take_trace(&session),
            "body:send:4:0:false,body:send:8:0:false"
        );
        sub_worker_order.unsubscribe().unwrap();

        // 10. Session::disconnect() releases any remaining held packets and restores hooks.
        let sub2 = session
            .subscribe_packets(&[PacketKind::MovePlayer], |_| PacketDecision::Hold)
            .unwrap();
        call_pkt(7);
        assert_eq!(take_trace(&session), "");
        session.disconnect().unwrap();
        assert!(matches!(session.user(), Err(BridgeError::Disconnected)));
        // Held packet was delivered on disconnect and method restored.
        drop(sub2);
        // Runs a packet stage and reads the trace without going through a session.
        let stage_trace = |stage: i32| -> String {
            connection
                .with_env(|env| {
                    let cls = env.new_local_ref(&client_global)?;
                    let cls = env.cast_local::<JClass>(cls)?;
                    let exec = env.new_local_ref(&executor_global)?;
                    env.call_static_method(
                        &cls,
                        jni_str!("runPacketStage"),
                        jni_sig!("(Ljava/util/concurrent/ExecutorService;IZ)V"),
                        &[(&exec).into(), stage.into(), legacy.into()],
                    )?;
                    let s = env
                        .call_static_method(
                            &cls,
                            jni_str!("takeHookTraceOn"),
                            jni_sig!("(Ljava/util/concurrent/ExecutorService;)Ljava/lang/String;"),
                            &[(&exec).into()],
                        )?
                        .l()?;
                    let s = env.cast_local::<jni::objects::JString>(s)?;
                    Ok(s.try_to_string(env)?)
                })
                .unwrap()
        };
        assert_eq!(stage_trace(7), "body:send:4:0:false,body:send:4:0:false");

        // 11. Dropping a session without disconnect still delivers its held packets.
        let dropped = unsafe { Bridge::connect() }.unwrap();
        let sub3 = dropped
            .subscribe_packets(&[PacketKind::MovePlayer], |_| PacketDecision::Hold)
            .unwrap();
        assert_eq!(stage_trace(7), "");
        drop(dropped);
        drop(sub3);
        assert_eq!(stage_trace(7), "body:send:4:0:false,body:send:4:0:false");

        drop(client_global);
        drop(executor_global);
        connection.close().unwrap();
    })
    .is_ok()
}
