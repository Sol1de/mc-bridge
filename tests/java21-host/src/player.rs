use jni::sys::{JNIEnv, jboolean, jclass, jdouble, jint};
use mc_bridge::{Bridge, BridgeError, GameMode, Rotation, Session, Vec3};

const ROTATION: Rotation = Rotation {
    yaw: 100.0,
    pitch: 30.0,
};
const POSITION: Vec3 = Vec3 {
    x: -2.0,
    y: 64.0,
    z: 0.5,
};
const VELOCITY: Vec3 = Vec3 {
    x: 1.25,
    y: -0.5,
    z: 2.0,
};

/// # Safety
/// Called only by PlayerFixture with its live Java 21 JVM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_PlayerFixture_checkPlayer(
    _: *mut JNIEnv,
    _: jclass,
    stage: jint,
    fall_distance: jdouble,
) -> jboolean {
    std::panic::catch_unwind(|| {
        let session = unsafe { Bridge::connect() }.expect("connect player fixture");
        let snapshot = match stage {
            0 | 1 => {
                assert_eq!(session.player().unwrap(), None);
                for mutation in [
                    session.set_rotation(ROTATION),
                    session.turn(10.0, -50.0),
                    session.set_velocity(VELOCITY),
                    session.set_position(POSITION),
                    session.set_on_ground(true),
                    session.set_sprinting(true),
                    session.set_sneaking(true),
                    session.respawn(),
                ] {
                    assert_eq!(mutation.unwrap(), None);
                }
                check_invalid_arguments(&session);
                None
            }
            2 => {
                check_invalid_arguments(&session);
                assert!(matches!(
                    session.respawn(),
                    Err(BridgeError::InvalidArgument { .. })
                ));
                let before = session.player().unwrap().unwrap();
                assert_eq!(
                    before.entity.position,
                    Vec3 {
                        x: 4.0,
                        y: 5.0,
                        z: 6.0
                    }
                );
                for mutation in [
                    session.set_rotation(ROTATION),
                    session.turn(10.0, -50.0),
                    session.set_velocity(VELOCITY),
                    session.set_position(POSITION),
                    session.set_on_ground(true),
                    session.set_sprinting(true),
                    session.set_sneaking(true),
                    session.set_sneaking(true),
                ] {
                    assert_eq!(mutation.unwrap(), Some(()));
                }
                let after = session.player().unwrap().unwrap();
                assert_eq!(after.entity.position, POSITION);
                assert_eq!(after.entity.velocity, VELOCITY);
                assert_eq!(
                    after.entity.rotation,
                    Rotation {
                        yaw: 115.0,
                        pitch: 90.0
                    }
                );
                assert!(after.entity.on_ground && after.entity.sprinting && after.entity.sneaking);
                assert_eq!(session.set_sneaking(false).unwrap(), Some(()));
                assert!(!session.player().unwrap().unwrap().entity.sneaking);
                assert_eq!(before.entity.rotation.pitch, 0.0);
                Some(after)
            }
            3 => {
                assert!(!session.player().unwrap().unwrap().entity.alive);
                assert_eq!(session.respawn().unwrap(), Some(()));
                None
            }
            4 => {
                let snapshot = session.player().unwrap().unwrap();
                assert!(!snapshot.entity.alive);
                Some(snapshot)
            }
            _ => panic!("unknown player fixture stage"),
        };
        session.disconnect().unwrap();
        if let Some(snapshot) = snapshot {
            assert_eq!(snapshot.entity.entity_id, 57);
            assert_eq!(
                snapshot.entity.uuid,
                (0xabcdef_u128 << 64) | u128::from(u64::MAX)
            );
            assert_eq!(snapshot.entity.type_id, "entity.minecraft.player");
            assert_eq!(
                snapshot.entity.profile_name.as_deref(),
                Some("FixturePlayer")
            );
            assert_eq!(snapshot.entity.custom_name.as_deref(), Some("Équipement"));
            assert_eq!(
                snapshot.entity.previous_position,
                Vec3 {
                    x: 1.0,
                    y: 2.0,
                    z: 3.0
                }
            );
            assert_eq!(snapshot.entity.aabb.min, snapshot.entity.previous_position);
            assert_eq!(
                snapshot.entity.aabb.max,
                Vec3 {
                    x: 4.0,
                    y: 5.0,
                    z: 6.0
                }
            );
            assert_eq!(snapshot.entity.eye_height, 1.6);
            assert_eq!(snapshot.entity.tick_count, 42);
            assert!(snapshot.entity.swimming && snapshot.entity.glowing);
            assert!(!snapshot.entity.gliding && !snapshot.entity.invisible);
            assert_eq!(snapshot.entity.vehicle_id, None);
            assert_eq!(
                snapshot.entity.health,
                Some(if stage == 4 { 0.0 } else { 17.0 })
            );
            assert_eq!(snapshot.entity.absorption, Some(2.0));
            assert_eq!(snapshot.entity.hurt_time, Some(4));
            let equipment = snapshot.entity.equipment.unwrap();
            let main = equipment.main_hand.unwrap();
            assert_eq!(main.item_id, "item.minecraft.diamond_sword");
            assert_eq!((main.count, main.damage, main.max_damage), (1, 4, 1561));
            assert_eq!(main.enchantments, [("minecraft:sharpness".to_owned(), 3)]);
            assert_eq!(equipment.off_hand, None);
            assert_eq!(equipment.armor[0].as_ref().unwrap().count, 2);
            assert!(equipment.armor[1..].iter().all(Option::is_none));
            assert_eq!(snapshot.max_health, 20.0);
            assert_eq!(snapshot.fall_distance, fall_distance);
            assert_eq!(snapshot.food, 19);
            assert_eq!(snapshot.saturation, 3.5);
            assert!(snapshot.using_item);
            assert_eq!(snapshot.use_ticks_remaining, 7);
            assert_eq!(snapshot.game_mode, GameMode::Creative);
            assert!(snapshot.flying && snapshot.may_fly && !snapshot.instabuild);
            assert_eq!(snapshot.attack_strength, 0.625);
        }
    })
    .is_ok()
}

fn check_invalid_arguments(session: &Session) {
    for invalid in [
        session.set_rotation(Rotation {
            yaw: f32::NAN,
            ..ROTATION
        }),
        session.set_rotation(Rotation {
            pitch: -90.1,
            ..ROTATION
        }),
        session.set_rotation(Rotation {
            pitch: 90.1,
            ..ROTATION
        }),
        session.turn(0.0, f64::INFINITY),
        session.turn(f64::NAN, 0.0),
        session.set_velocity(Vec3 {
            z: f64::NEG_INFINITY,
            ..VELOCITY
        }),
        session.set_position(Vec3 {
            x: f64::NAN,
            ..POSITION
        }),
    ] {
        assert!(matches!(invalid, Err(BridgeError::InvalidArgument { .. })));
    }
}
