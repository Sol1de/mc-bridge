use jni::{
    jni_sig, jni_str,
    objects::JClass,
    sys::{JNIEnv, jboolean, jclass},
};
use mc_bridge::{BlockPos, Bridge, BridgeError, Direction, GameOptions, Hand, Hit, Key, Vec3};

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

        session.set_key(Key::Attack, true).unwrap();
        assert!(session.input().unwrap().contains(&(Key::Attack, true)));
        assert!(session.physical_key(Key::Attack).unwrap());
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
    })
    .is_ok()
    .into()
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
        let session = unsafe { Bridge::connect() }.unwrap();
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
        assert_eq!(advance(1), 10.0);
        assert_eq!(other.camera().unwrap().unwrap().fov_degrees, 82.5);
        other.disconnect().unwrap();
        let title_session = unsafe { Bridge::connect() }.unwrap();
        advance(2);
        assert_eq!(title_session.camera().unwrap(), None);
        title_session.set_tick_scale(2.0).unwrap();
        assert_eq!(advance(0), 40.0);
        title_session.disconnect().unwrap();
        connection.close().unwrap();
    })
    .is_ok()
    .into()
}
