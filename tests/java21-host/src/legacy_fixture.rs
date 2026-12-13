use jni::sys::{JNIEnv, jboolean, jclass, jint};
use mc_bridge::{
    BlockPos, Bridge, BridgeError, Direction, GameMode, Hand, Hit, Key, Session, Vec3,
};
use std::sync::Mutex;

static SESSION: Mutex<Option<Session>> = Mutex::new(None);

/// # Safety
/// Called only by LegacyFixture with its live Java 21 JVM.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_LegacyFixture_check(
    _: *mut JNIEnv,
    _: jclass,
    stage: jint,
) -> jboolean {
    std::panic::catch_unwind(|| {
        let mut slot = SESSION.lock().unwrap_or_else(|error| error.into_inner());
        if stage == 0 {
            let session = unsafe { Bridge::connect() }.expect("connect legacy fixture");
            let environment = session.environment();
            assert_eq!(environment.minecraft_version, "1.8.9");
            check_client_thread(&session);
            *slot = Some(session);
            return;
        }
        let session = slot.take().expect("stage 0 connected");
        // Dispatched through IThreadListener.addScheduledTask (returns a ListenableFuture).
        assert_eq!(
            session.world().unwrap().unwrap().dimension,
            "minecraft:the_nether"
        );
        assert_eq!(session.player().unwrap().unwrap().entity.entity_id, 10);
        session.set_on_ground(false).unwrap().unwrap();
        assert!(!session.player().unwrap().unwrap().entity.on_ground);
        session.disconnect().unwrap();
    })
    .is_ok()
}

fn check_client_thread(session: &Session) {
    let world = session.world().unwrap().unwrap();
    assert_eq!(world.dimension, "minecraft:the_nether");
    let user = session.user().unwrap();
    assert_eq!(user.name, "Legacy");
    assert_eq!(user.uuid, 0x069a79f444e94726a5befca90e38aaf5);

    let player = session.player().unwrap().unwrap();
    let entity = &player.entity;
    assert_eq!(entity.entity_id, 10);
    assert_eq!(entity.uuid, 10);
    assert_eq!(entity.type_id, "Player");
    assert_eq!(
        entity.position,
        Vec3 {
            x: 1.5,
            y: 64.0,
            z: -2.5
        }
    );
    assert_eq!(
        entity.previous_position,
        Vec3 {
            x: 1.0,
            y: 64.0,
            z: -2.0
        }
    );
    assert_eq!(
        entity.velocity,
        Vec3 {
            x: 0.25,
            y: -0.5,
            z: 0.0
        }
    );
    assert_eq!((entity.rotation.yaw, entity.rotation.pitch), (90.0, 15.0));
    assert_eq!(entity.aabb.max.y, 66.0);
    assert_eq!(entity.tick_count, 40);
    assert!(entity.alive && entity.on_ground && entity.sprinting);
    assert!(!entity.swimming && !entity.gliding && !entity.glowing);
    assert_eq!(entity.custom_name, None);
    assert_eq!(entity.profile_name.as_deref(), Some("Legacy"));
    assert_eq!((entity.health, entity.hurt_time), (Some(15.0), Some(2)));
    assert_eq!(entity.vehicle_id, Some(11));
    let equipment = entity.equipment.as_ref().unwrap();
    let sword = equipment.main_hand.as_ref().unwrap();
    assert_eq!(sword.item_id, "item.swordDiamond");
    assert_eq!((sword.count, sword.damage, sword.max_damage), (1, 3, 1561));
    assert_eq!(
        sword.enchantments,
        [
            ("enchantment.damage.all".to_owned(), 5),
            ("200".to_owned(), 1)
        ]
    );
    assert_eq!(equipment.off_hand, None);
    assert_eq!(
        equipment.armor[0].as_ref().unwrap().item_id,
        "item.bootsIron"
    );
    assert_eq!(equipment.armor[3], None);
    assert_eq!(player.max_health, 20.0);
    assert_eq!(player.fall_distance, 2.5);
    assert_eq!((player.food, player.saturation), (18, 2.5));
    assert!(player.using_item);
    assert_eq!(player.use_ticks_remaining, 7);
    assert_eq!(player.game_mode, GameMode::Creative);
    assert!(player.flying && player.may_fly && !player.instabuild);
    assert_eq!(player.attack_strength, 1.0);

    let entities = session.entities().unwrap().unwrap();
    assert_eq!(entities.len(), 2);
    let zombie = entities.iter().find(|e| e.entity_id == 11).unwrap();
    assert_eq!(zombie.type_id, "Zombie");
    assert_eq!(zombie.custom_name.as_deref(), Some("Bob"));
    assert_eq!(zombie.profile_name, None);
    assert_eq!(
        session.entity(zombie.handle).unwrap().as_ref(),
        Some(zombie)
    );

    assert_eq!(
        session.hit().unwrap(),
        Some(Hit::Block {
            pos: BlockPos { x: 1, y: 62, z: 2 },
            face: Direction::Up,
            location: Vec3 {
                x: 1.5,
                y: 63.0,
                z: 2.5
            },
            inside: false,
        })
    );
    let to = Vec3 {
        x: 4.5,
        y: 60.0,
        z: 6.5,
    };
    assert!(matches!(
        session
            .raycast(
                Vec3 {
                    x: 0.0,
                    y: 65.0,
                    z: 0.0
                },
                to,
                true,
                true
            )
            .unwrap(),
        Some(Hit::Block {
            pos: BlockPos { x: 4, y: 62, z: 6 },
            face: Direction::North,
            ..
        })
    ));
    assert_eq!(
        session.raycast(to, to, false, false).unwrap(),
        Some(Hit::Miss)
    );

    let stone = session
        .block(BlockPos { x: 0, y: 63, z: 0 })
        .unwrap()
        .unwrap();
    assert_eq!(stone.block_id, "tile.stone");
    assert!(!stone.air && !stone.replaceable && !stone.collision_empty && !stone.fluid);
    let column = session
        .blocks(BlockPos { x: 0, y: 64, z: 0 }, 1)
        .unwrap()
        .unwrap();
    assert_eq!(column.len(), 27);
    let air = &column.iter().find(|(pos, _)| pos.y == 65).unwrap().1;
    assert_eq!(air.block_id, "tile.air");
    assert!(air.air && air.replaceable && air.collision_empty);

    let inventory = session.inventory().unwrap().unwrap();
    assert_eq!(inventory.selected_hotbar_slot, 3);
    assert_eq!(inventory.main[0].as_ref(), Some(sword));
    assert_eq!(inventory.main[1], None, "empty legacy stacks are absent");
    assert_eq!(inventory.offhand, None);

    let effects = session.effects().unwrap().unwrap();
    assert_eq!(effects.len(), 2);
    assert_eq!(
        (
            effects[0].id.as_str(),
            effects[0].amplifier,
            effects[0].duration_ticks
        ),
        ("potion.moveSpeed", 1, 200)
    );
    assert_eq!(effects[1].id, "31");
    assert_eq!(session.item_cooldown().unwrap(), Some(0.0));
    let options = session.options().unwrap();
    assert_eq!(
        (options.sensitivity, options.fov_degrees, options.gamma),
        (0.5, 90, 1.0)
    );
    assert_eq!(session.tick_scale().unwrap(), 1.5);
    assert_eq!(session.destroy_progress().unwrap(), Some(0.375));

    for result in [session.swing(Hand::Off), session.use_item(Hand::Off)] {
        assert!(matches!(
            result,
            Err(BridgeError::InvalidArgument {
                argument: "hand",
                ..
            })
        ));
    }
    session.swing(Hand::Main).unwrap().unwrap();
    session.send_chat("hello".to_owned()).unwrap().unwrap();
    assert!(matches!(
        session.send_chat("x".repeat(101)),
        Err(BridgeError::InvalidArgument {
            argument: "message",
            ..
        })
    ));
    session.set_gamma(4.0).unwrap();
    session.set_tick_scale(2.0).unwrap();
    session.set_key(Key::Jump, true).unwrap();
}
