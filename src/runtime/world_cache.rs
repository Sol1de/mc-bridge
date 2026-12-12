use crate::{
    BlockPos, BlockSample, BridgeError, Direction, EntityHandle, Hit, Result, Vec3,
    WorldGeneration, WorldInfo,
    runtime::{
        jni::{mapped::Mapped, members::ExpectedMethod},
        probe::map_local_jni_error,
    },
};
use jvm_link::jni::{
    ids::JMethodID,
    objects::{JClass, JObject, JValue},
    refs::Weak,
    signature::{JavaType, Primitive, ReturnType},
};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

const INT: JavaType = JavaType::Primitive(Primitive::Int);
const DOUBLE: JavaType = JavaType::Primitive(Primitive::Double);

#[derive(Default)]
pub(crate) struct WorldCache(Option<CurrentWorld>);

struct CurrentWorld {
    level: Weak<JObject<'static>>,
    info: WorldInfo,
    entities: HashMap<i32, (EntityHandle, Weak<JObject<'static>>)>,
}

fn next_identity() -> Result<u64> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .map_err(|_| jvm_error("world/entity identities exhausted"))
}

fn same_target(
    game: &mut Mapped<'_, '_>,
    reference: &Weak<JObject<'static>>,
    object: &JObject<'_>,
) -> Result<bool> {
    let Some(current) = reference
        .upgrade_local(game.env)
        .map_err(|error| map_local_jni_error(game.env, error))?
    else {
        return Ok(false);
    };
    let same = game.same_object(&current, object);
    game.env.delete_local_ref(current);
    same
}

impl WorldCache {
    pub(crate) fn handle(
        cache: &Mutex<Self>,
        game: &mut Mapped<'_, '_>,
        entity: &JObject<'_>,
        entity_id: i32,
    ) -> Result<EntityHandle> {
        let mut guard = cache.lock().unwrap_or_else(|error| error.into_inner());
        let world = guard
            .0
            .as_mut()
            .ok_or_else(|| jvm_error("world cache cleared during operation"))?;
        world.handle(game, entity, entity_id)
    }

    pub(crate) fn sync(
        cache: &Mutex<Self>,
        game: &mut Mapped<'_, '_>,
        level: &JObject<'_>,
        player: &JObject<'_>,
    ) -> Result<Option<WorldInfo>> {
        if level.is_null() || player.is_null() {
            cache.lock().unwrap_or_else(|error| error.into_inner()).0 = None;
            return Ok(None);
        }
        let dimension = if game.legacy() {
            let provider = game.field_object(level, "minecraft.level.provider")?;
            legacy_dimension(game.field_int(&provider, "minecraft.world_provider.dimension_id")?)
        } else {
            let key = game.call_object(level, "minecraft.level.dimension")?;
            let location = game.call_object(&key, "minecraft.resource_key.location")?;
            let dimension = game.external_object(&location, c"toString", "()Ljava/lang/String;")?;
            game.string(dimension)?
        };
        let mut guard = cache.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(world) = &guard.0
            && same_target(game, &world.level, level)?
            && world.info.dimension == dimension
        {
            return Ok(Some(world.info.clone()));
        }
        guard.0 = None;
        let level_ref = game
            .env
            .new_weak_ref(level)
            .map_err(|error| map_local_jni_error(game.env, error))?;
        let info = WorldInfo {
            dimension,
            generation: WorldGeneration::new(next_identity()?),
        };
        guard.0 = Some(CurrentWorld {
            level: level_ref,
            info: info.clone(),
            entities: HashMap::new(),
        });
        Ok(Some(info))
    }

    pub(crate) fn retain_live(cache: &Mutex<Self>, live: &HashSet<EntityHandle>) {
        if let Some(world) = &mut cache.lock().unwrap_or_else(|error| error.into_inner()).0 {
            world
                .entities
                .retain(|_, (handle, _)| live.contains(handle));
        }
    }

    pub(crate) fn has_handle(cache: &Mutex<Self>, handle: EntityHandle) -> bool {
        let guard = cache.lock().unwrap_or_else(|error| error.into_inner());
        let Some(world) = &guard.0 else {
            return false;
        };
        handle.generation() == world.info.generation
            && world
                .entities
                .get(&handle.entity_id())
                .is_some_and(|(current, _)| *current == handle)
    }

    pub(crate) fn matches_entity(
        cache: &Mutex<Self>,
        game: &mut Mapped<'_, '_>,
        handle: EntityHandle,
        entity: &JObject<'_>,
    ) -> Result<bool> {
        let guard = cache.lock().unwrap_or_else(|error| error.into_inner());
        guard
            .0
            .as_ref()
            .and_then(|world| world.entities.get(&handle.entity_id()))
            .filter(|(current, _)| *current == handle)
            .map(|(_, reference)| same_target(game, reference, entity))
            .transpose()
            .map(|matched| matched.unwrap_or(false))
    }

    pub(crate) fn remove_entity(cache: &Mutex<Self>, entity_id: i32) {
        if let Some(world) = &mut cache.lock().unwrap_or_else(|error| error.into_inner()).0 {
            world.entities.remove(&entity_id);
        }
    }
}

impl CurrentWorld {
    fn handle(
        &mut self,
        game: &mut Mapped<'_, '_>,
        entity: &JObject<'_>,
        entity_id: i32,
    ) -> Result<EntityHandle> {
        if let Some((handle, reference)) = self.entities.get(&entity_id)
            && same_target(game, reference, entity)?
        {
            return Ok(*handle);
        }
        if self.entities.len() >= 256 && self.entities.len().is_power_of_two() {
            self.entities.retain(|_, (_, reference)| {
                let Ok(Some(local)) = reference.upgrade_local(game.env) else {
                    return false;
                };
                game.env.delete_local_ref(local);
                true
            });
        }
        let handle = EntityHandle::new(self.info.generation, entity_id, next_identity()?);
        let reference = game
            .env
            .new_weak_ref(entity)
            .map_err(|error| map_local_jni_error(game.env, error))?;
        self.entities.insert(entity_id, (handle, reference));
        Ok(handle)
    }
}

pub(crate) fn new_vec3<'local>(
    game: &mut Mapped<'_, 'local>,
    value: Vec3,
) -> Result<JObject<'local>> {
    game.construct(
        "minecraft.vec3.new",
        &[DOUBLE; 3],
        &[value.x, value.y, value.z].map(|axis| JValue::Double(axis).as_jni()),
    )
}

pub(crate) fn new_block_pos<'local>(
    game: &mut Mapped<'_, 'local>,
    pos: BlockPos,
) -> Result<JObject<'local>> {
    game.construct(
        "minecraft.block_pos.new",
        &[INT; 3],
        &[pos.x, pos.y, pos.z].map(|axis| JValue::Int(axis).as_jni()),
    )
}

pub(crate) struct BlockReader<'local> {
    block_pos_cls: JClass<'local>,
    block_pos_new: JMethodID,
    get_block_state: JMethodID,
    get_block: JMethodID,
    get_description_id: JMethodID,
    get_collision_shape: JMethodID,
    get_fluid_state: JMethodID,
    is_air: JMethodID,
    can_be_replaced: JMethodID,
    shape_is_empty: JMethodID,
    fluid_is_empty: JMethodID,
}

impl<'local> BlockReader<'local> {
    pub(crate) fn resolve(game: &mut Mapped<'_, 'local>) -> Result<Self> {
        let method = |game: &mut Mapped<'_, 'local>, symbol: &str, args: &[JavaType], ret| {
            game.members
                .method(game.env, symbol, ExpectedMethod::instance(args, ret))?
                .instance_id(symbol)
        };
        let bool_ret = ReturnType::Primitive(Primitive::Boolean);
        let pos_ctor = game.members.method(
            game.env,
            "minecraft.block_pos.new",
            ExpectedMethod::instance(&[INT; 3], ReturnType::Primitive(Primitive::Void)),
        )?;
        let block_pos_cls = game.members.method_owner_class(game.env, &pos_ctor)?;
        Ok(Self {
            block_pos_cls,
            block_pos_new: pos_ctor.instance_id("minecraft.block_pos.new")?,
            get_block_state: method(
                game,
                "minecraft.level.get_block_state",
                &[JavaType::Object],
                ReturnType::Object,
            )?,
            get_block: method(
                game,
                "minecraft.block_state.get_block",
                &[],
                ReturnType::Object,
            )?,
            get_description_id: method(
                game,
                "minecraft.block.get_description_id",
                &[],
                ReturnType::Object,
            )?,
            get_collision_shape: method(
                game,
                "minecraft.block_state.get_collision_shape",
                &[JavaType::Object; 2],
                ReturnType::Object,
            )?,
            get_fluid_state: method(
                game,
                "minecraft.block_state.get_fluid_state",
                &[],
                ReturnType::Object,
            )?,
            is_air: method(game, "minecraft.block_state.is_air", &[], bool_ret)?,
            can_be_replaced: method(game, "minecraft.block_state.can_be_replaced", &[], bool_ret)?,
            shape_is_empty: method(game, "minecraft.voxel_shape.is_empty", &[], bool_ret)?,
            fluid_is_empty: method(game, "minecraft.fluid_state.is_empty", &[], bool_ret)?,
        })
    }

    pub(crate) fn read<'frame>(
        &self,
        game: &mut Mapped<'_, 'frame>,
        level: &JObject<'_>,
        pos: BlockPos,
        block_ids: Option<&mut Vec<(JObject<'frame>, String)>>,
    ) -> Result<BlockSample> {
        fn call_obj<'local>(
            env: &mut jvm_link::jni::Env<'local>,
            obj: &JObject<'_>,
            mid: JMethodID,
            args: &[jvm_link::jni::sys::jvalue],
        ) -> Result<JObject<'local>> {
            if obj.is_null() {
                return Err(jvm_error("null block object"));
            }
            unsafe { env.call_method_unchecked(obj, mid, ReturnType::Object, args) }
                .and_then(|v| v.l())
                .map_err(|error| map_local_jni_error(env, error))
        }
        fn call_bool(
            env: &mut jvm_link::jni::Env<'_>,
            obj: &JObject<'_>,
            mid: JMethodID,
        ) -> Result<bool> {
            if obj.is_null() {
                return Err(jvm_error("null block object"));
            }
            unsafe {
                env.call_method_unchecked(obj, mid, ReturnType::Primitive(Primitive::Boolean), &[])
            }
            .and_then(|v| v.z())
            .map_err(|error| map_local_jni_error(env, error))
        }
        let pos_obj = unsafe {
            game.env.new_object_unchecked(
                &self.block_pos_cls,
                self.block_pos_new,
                &[pos.x, pos.y, pos.z].map(|axis| JValue::Int(axis).as_jni()),
            )
        }
        .map_err(|error| map_local_jni_error(game.env, error))?;
        let state = call_obj(
            game.env,
            level,
            self.get_block_state,
            &[JValue::Object(&pos_obj).as_jni()],
        )?;
        let block = call_obj(game.env, &state, self.get_block, &[])?;
        let block_id = if let Some(cache) = block_ids {
            let mut found = None;
            for (cached_block, cached_id) in cache.iter() {
                if game.same_object(&block, cached_block)? {
                    found = Some(cached_id.clone());
                    break;
                }
            }
            if let Some(id) = found {
                game.env.delete_local_ref(block);
                id
            } else {
                let id_obj = call_obj(game.env, &block, self.get_description_id, &[])?;
                let id = game.string(id_obj)?;
                if cache.len() < 8 {
                    cache.push((block, id.clone()));
                } else {
                    game.env.delete_local_ref(block);
                }
                id
            }
        } else {
            let id_obj = call_obj(game.env, &block, self.get_description_id, &[])?;
            game.env.delete_local_ref(block);
            game.string(id_obj)?
        };
        let shape = call_obj(
            game.env,
            &state,
            self.get_collision_shape,
            &[
                JValue::Object(level).as_jni(),
                JValue::Object(&pos_obj).as_jni(),
            ],
        )?;
        let fluid = call_obj(game.env, &state, self.get_fluid_state, &[])?;
        let sample = Ok(BlockSample {
            block_id,
            air: call_bool(game.env, &state, self.is_air)?,
            replaceable: call_bool(game.env, &state, self.can_be_replaced)?,
            collision_empty: call_bool(game.env, &shape, self.shape_is_empty)?,
            fluid: !call_bool(game.env, &fluid, self.fluid_is_empty)?,
        });
        game.env.delete_local_ref(fluid);
        game.env.delete_local_ref(shape);
        game.env.delete_local_ref(state);
        game.env.delete_local_ref(pos_obj);
        sample
    }
}

pub(crate) fn read_block(
    game: &mut Mapped<'_, '_>,
    level: &JObject<'_>,
    pos: BlockPos,
) -> Result<BlockSample> {
    if game.legacy() {
        return read_legacy_block(game, level, pos);
    }
    let reader = BlockReader::resolve(game)?;
    reader.read(game, level, pos, None)
}

/// 1.7.10 to 1.8.9: block and material queries replace block states, shapes and fluid states.
pub(crate) fn read_legacy_block(
    game: &mut Mapped<'_, '_>,
    level: &JObject<'_>,
    pos: BlockPos,
) -> Result<BlockSample> {
    game.frame(16, |game| {
        let (block, replaceable, collision) = if game.has("minecraft.level.get_block") {
            let xyz = [pos.x, pos.y, pos.z].map(JValue::Int);
            let block =
                game.call_object_args(level, "minecraft.level.get_block", &[INT; 3], &xyz)?;
            let collision = game.call_object_args(
                &block,
                "minecraft.block.get_collision_bounding_box_from_pool",
                &[JavaType::Object, INT, INT, INT],
                &[JValue::from(level), xyz[0], xyz[1], xyz[2]],
            )?;
            (block, None, collision)
        } else {
            let pos_obj = new_block_pos(game, pos)?;
            let state = game.call_object_args(
                level,
                "minecraft.level.get_block_state",
                &[JavaType::Object],
                &[JValue::from(&pos_obj)],
            )?;
            let block = game.call_object(&state, "minecraft.block_state.get_block")?;
            let replaceable = game
                .call(
                    &block,
                    "minecraft.block.is_replaceable",
                    &[JavaType::Object; 2],
                    ReturnType::Primitive(Primitive::Boolean),
                    &[
                        JValue::from(level).as_jni(),
                        JValue::from(&pos_obj).as_jni(),
                    ],
                )?
                .z()
                .map_err(|error| map_local_jni_error(game.env, error))?;
            let collision = game.call_object_args(
                &block,
                "minecraft.block.get_collision_bounding_box",
                &[JavaType::Object; 3],
                &[
                    JValue::from(level),
                    JValue::from(&pos_obj),
                    JValue::from(&state),
                ],
            )?;
            (block, Some(replaceable), collision)
        };
        let material = game.call_object(&block, "minecraft.block.get_material")?;
        let air = game.static_object("minecraft.material.air")?;
        let block_id = game.call_object(&block, "minecraft.block.get_description_id")?;
        Ok(BlockSample {
            block_id: game.string(block_id)?,
            air: game.same_object(&material, &air)?,
            replaceable: match replaceable {
                Some(replaceable) => replaceable,
                None => game.call_bool(&material, "minecraft.material.is_replaceable")?,
            },
            collision_empty: collision.is_null(),
            fluid: game.call_bool(&material, "minecraft.material.is_liquid")?,
        })
    })
}

/// Legacy dimension ids as the resource locations of later versions.
fn legacy_dimension(id: i32) -> String {
    match id {
        0 => "minecraft:overworld".to_owned(),
        -1 => "minecraft:the_nether".to_owned(),
        1 => "minecraft:the_end".to_owned(),
        other => other.to_string(),
    }
}

/// `Entity.isRemoved`; the `isDead` field in 1.7.10 to 1.8.9.
pub(crate) fn is_removed(game: &mut Mapped<'_, '_>, entity: &JObject<'_>) -> Result<bool> {
    if game.legacy() {
        game.field_bool(entity, "minecraft.entity.is_dead")
    } else {
        game.call_bool(entity, "minecraft.entity.is_removed")
    }
}

fn face(index: i32) -> Result<Direction> {
    [
        Direction::Down,
        Direction::Up,
        Direction::North,
        Direction::South,
        Direction::West,
        Direction::East,
    ]
    .get(index as usize)
    .copied()
    .ok_or_else(|| jvm_error("unknown block face"))
}

pub(crate) fn read_hit(
    game: &mut Mapped<'_, '_>,
    hit: &JObject<'_>,
    level: &JObject<'_>,
    player: &JObject<'_>,
    cache: &Mutex<WorldCache>,
) -> Result<Hit> {
    if hit.is_null() {
        return Ok(Hit::Miss);
    }
    // 1.7.10 to 1.8.9: `MovingObjectPosition` exposes its content as fields.
    let legacy = game.legacy();
    let kind = if legacy {
        game.field_object(hit, "minecraft.hit_result.type_of_hit")?
    } else {
        game.call_object(hit, "minecraft.hit_result.get_type")?
    };
    let miss = game.static_object("minecraft.hit_result_type.miss")?;
    if kind.is_null() || game.same_object(&kind, &miss)? {
        return Ok(Hit::Miss);
    }
    let location = if legacy {
        game.field_object(hit, "minecraft.hit_result.hit_vec")?
    } else {
        game.call_object(hit, "minecraft.hit_result.get_location")?
    };
    let location = game.vec3(&location)?;
    let block = game.static_object("minecraft.hit_result_type.block")?;
    if game.same_object(&kind, &block)? {
        if legacy && !game.has("minecraft.hit_result.get_block_pos") {
            return Ok(Hit::Block {
                pos: BlockPos {
                    x: game.field_int(hit, "minecraft.hit_result.block_x")?,
                    y: game.field_int(hit, "minecraft.hit_result.block_y")?,
                    z: game.field_int(hit, "minecraft.hit_result.block_z")?,
                },
                face: face(game.field_int(hit, "minecraft.hit_result.side_hit")?)?,
                location,
                inside: false,
            });
        }
        let (pos, side) = if legacy {
            (
                game.call_object(hit, "minecraft.hit_result.get_block_pos")?,
                game.field_object(hit, "minecraft.hit_result.side_hit")?,
            )
        } else {
            (
                game.call_object(hit, "minecraft.block_hit_result.get_block_pos")?,
                game.call_object(hit, "minecraft.block_hit_result.get_direction")?,
            )
        };
        let direction = game.call_int(&side, "minecraft.direction.get_3d_data_value")?;
        return Ok(Hit::Block {
            pos: BlockPos {
                x: game.call_int(&pos, "minecraft.block_pos.get_x")?,
                y: game.call_int(&pos, "minecraft.block_pos.get_y")?,
                z: game.call_int(&pos, "minecraft.block_pos.get_z")?,
            },
            face: face(direction)?,
            location,
            inside: !legacy && game.call_bool(hit, "minecraft.block_hit_result.is_inside")?,
        });
    }
    let entity_type = game.static_object("minecraft.hit_result_type.entity")?;
    if !game.same_object(&kind, &entity_type)? {
        return Err(jvm_error("unknown hit type"));
    }
    let entity = if legacy {
        game.field_object(hit, "minecraft.hit_result.entity_hit")?
    } else {
        game.call_object(hit, "minecraft.entity_hit_result.get_entity")?
    };
    if entity.is_null() || is_removed(game, &entity)? {
        return Ok(Hit::Miss);
    }
    let entity_id = game.call_int(&entity, "minecraft.entity.get_id")?;
    let current = game.call_object_args(
        level,
        "minecraft.client_level.get_entity",
        &[INT],
        &[entity_id.into()],
    )?;
    if !game.same_object(&entity, &current)?
        && !(current.is_null() && game.same_object(&entity, player)?)
    {
        return Ok(Hit::Miss);
    }
    let handle = WorldCache::handle(cache, game, &entity, entity_id)?;
    Ok(Hit::Entity {
        entity_id,
        handle,
        location,
    })
}

fn jvm_error(message: &str) -> BridgeError {
    BridgeError::Jvm {
        message: message.to_owned(),
    }
}
