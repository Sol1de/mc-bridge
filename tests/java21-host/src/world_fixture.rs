use jni::sys::{JNIEnv, jboolean, jclass, jint};
use mc_bridge::{
    BlockPos, Bridge, BridgeError, Direction, EntityHandle, GameMode, Hit, Session, Vec3,
    WorldGeneration,
};
use std::sync::Mutex;

struct Fixture {
    session: Session,
    generation: WorldGeneration,
    target: EntityHandle,
}

static FIXTURE: Mutex<Option<Fixture>> = Mutex::new(None);

#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_PlayerFixture_checkWorld(
    _: *mut JNIEnv,
    _: jclass,
    stage: jint,
) -> jboolean {
    std::panic::catch_unwind(|| {
        let mut fixture = FIXTURE.lock().unwrap_or_else(|error| error.into_inner());
        if stage == 0 {
            let session = unsafe { Bridge::connect() }.unwrap();
            let world = session.world().unwrap().unwrap();
            assert!(session.in_world().unwrap());
            assert_eq!(world.dimension, "minecraft:overworld");
            let entities = session.entities().unwrap().unwrap();
            assert_eq!(entities.len(), 2);
            let player = session.player().unwrap().unwrap().entity;
            assert_eq!(entities.iter().find(|entity| entity.entity_id == 57), Some(&player));
            assert_eq!(session.entity(player.handle).unwrap().as_ref(), Some(&player));
            let target = entities.iter().find(|entity| entity.entity_id == 58).unwrap();
            assert_eq!(target.position.z, -50.0);
            assert_eq!(target.profile_name, None);
            assert_eq!(target.health, None);
            assert_eq!(target.equipment, None);
            assert_eq!(session.entity(target.handle).unwrap().as_ref(), Some(target));
            assert!(matches!(session.hit().unwrap(), Some(Hit::Entity { handle, .. }) if handle == target.handle));
            check_blocks_and_tab(&session);
            *fixture = Some(Fixture {
                session,
                generation: world.generation,
                target: target.handle,
            });
            return;
        }
        let Fixture {session, generation, target} = fixture.as_mut().unwrap();
        match stage {
            1 => {
                // The old hit still points to the removed entity.
                assert_eq!(session.entity(*target).unwrap(), None);
                assert_eq!(session.entities().unwrap().unwrap().len(), 1);
                assert_eq!(session.hit().unwrap(), Some(Hit::Miss));
            }
            2 | 3 | 4 | 6 => {
                // Same raw ID and UUID, freshly allocated object on stage 2.
                let replacement = session.entities().unwrap().unwrap().into_iter()
                    .find(|entity| entity.entity_id == 58).unwrap();
                assert_eq!(session.entity(*target).unwrap(), None);
                assert_ne!(replacement.handle, *target);
                assert_eq!(replacement.handle.generation() == *generation, stage == 2);
                let world = session.world().unwrap().unwrap();
                assert_eq!(world.dimension, if stage == 3 { "minecraft:the_nether" } else { "minecraft:overworld" });
                assert_eq!(replacement.handle.generation(), world.generation);
                *generation = world.generation;
                *target = replacement.handle;
            }
            5 => {
                assert!(!session.in_world().unwrap());
                assert_eq!(session.world().unwrap(), None);
                assert_eq!(session.entities().unwrap(), None);
                assert_eq!(session.entity(*target).unwrap(), None);
                assert_eq!(session.hit().unwrap(), None);
                assert_eq!(session.block(BlockPos { x: 0, y: 0, z: 0 }).unwrap(), None);
                assert_eq!(session.tab().unwrap(), None);
            }
            7 => {
                assert_eq!(session.entity(*target).unwrap(), None);
                assert_eq!(session.hit().unwrap(), Some(Hit::Miss));
                let replacement = session.entities().unwrap().unwrap().into_iter()
                    .find(|entity| entity.entity_id == 58).unwrap();
                assert_eq!(replacement.handle.generation(), *generation);
                assert_ne!(replacement.handle, *target);
                *target = replacement.handle;
            }
            8 => {
                session.disconnect().unwrap();
                assert_eq!(session.entity(*target), Err(BridgeError::Disconnected));
                let new_session = unsafe { Bridge::connect() }.unwrap();
                assert_ne!(new_session.world().unwrap().unwrap().generation, *generation);
                assert_eq!(new_session.entity(*target).unwrap(), None);
                new_session.disconnect().unwrap();
                *fixture = None;
            }
            _ => panic!("unexpected world fixture stage"),
        }
    })
    .is_ok()
}

fn check_blocks_and_tab(session: &Session) {
    let origin = BlockPos { x: 0, y: 0, z: 0 };
    let air = session.block(origin).unwrap().unwrap();
    assert!(air.air && air.collision_empty && air.replaceable && !air.fluid);
    let stone = session
        .block(BlockPos { y: -1, ..origin })
        .unwrap()
        .unwrap();
    assert!(!stone.air && !stone.collision_empty && !stone.replaceable && !stone.fluid);
    assert_eq!(stone.block_id, "block.minecraft.stone");
    let cube = session.blocks(origin, 1).unwrap().unwrap();
    assert_eq!(cube.len(), 27);
    assert_eq!(
        cube[0].0,
        BlockPos {
            x: -1,
            y: -1,
            z: -1
        }
    );
    assert_eq!(cube[1].0, BlockPos { x: 0, y: -1, z: -1 });
    assert_eq!(cube[3].0, BlockPos { x: -1, y: -1, z: 0 });
    assert_eq!(cube[9].0, BlockPos { x: -1, y: 0, z: -1 });
    assert!(matches!(
        session.blocks(origin, 33),
        Err(BridgeError::InvalidArgument { .. })
    ));
    assert!(matches!(
        session.blocks(
            BlockPos {
                x: i32::MAX,
                ..origin
            },
            1
        ),
        Err(BridgeError::InvalidArgument { .. })
    ));
    let from = Vec3 {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
    let to = Vec3 {
        x: 0.0,
        y: -1.0,
        z: 0.0,
    };
    assert_eq!(
        session.raycast(from, to, false, false).unwrap(),
        Some(Hit::Miss)
    );
    assert_eq!(
        session.raycast(from, to, true, true).unwrap(),
        Some(Hit::Block {
            pos: BlockPos { y: -1, ..origin },
            face: Direction::Up,
            location: to,
            inside: false,
        })
    );
    assert!(matches!(
        session.raycast(
            Vec3 {
                x: f64::NAN,
                ..from
            },
            to,
            false,
            false
        ),
        Err(BridgeError::InvalidArgument { .. })
    ));
    let tab = session.tab().unwrap().unwrap();
    assert_eq!(tab.len(), 2);
    assert_eq!(tab[0].name, "FixturePlayer");
    assert_eq!(tab[0].uuid, (0xabcdef_u128 << 64) | u128::from(u64::MAX));
    assert_eq!(tab[0].latency_ms, 25);
    assert_eq!(tab[0].game_mode, Some(GameMode::Creative));
    assert_eq!(tab[0].display_name.as_deref(), Some("Équipement"));
    assert_eq!(tab[1].game_mode, None);
    assert_eq!(tab[1].display_name, None);
}
