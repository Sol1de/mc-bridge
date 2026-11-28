use crate::{
    BridgeError, EntitySnapshot, GameMode, Result, Session, Vec3,
    environment::map_local_jni_error,
    mapped::Mapped,
    members::ExpectedMethod,
    player::{component_text, profile_name, read_entity, read_mode, read_uuid},
};
use jvm_link::jni::{
    ids::JMethodID,
    objects::{JClass, JObject, JValue},
    refs::Weak,
    signature::{JavaType, Primitive, ReturnType},
};
use std::{
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
};

/// Identity of the client world observed by this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WorldGeneration(u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldInfo {
    pub dimension: String,
    pub generation: WorldGeneration,
}

/// Session-scoped entity identity. Use [Session::entity] to check whether it is still live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntityHandle {
    generation: WorldGeneration,
    entity_id: i32,
    serial: u64,
}

impl EntityHandle {
    pub fn entity_id(self) -> i32 {
        self.entity_id
    }

    pub fn generation(self) -> WorldGeneration {
        self.generation
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Down,
    Up,
    North,
    South,
    West,
    East,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockSample {
    pub block_id: String,
    pub air: bool,
    pub replaceable: bool,
    pub collision_empty: bool,
    pub fluid: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Hit {
    Miss,
    Block {
        pos: BlockPos,
        face: Direction,
        location: Vec3,
        inside: bool,
    },
    Entity {
        entity_id: i32,
        handle: EntityHandle,
        location: Vec3,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabEntry {
    pub name: String,
    pub uuid: u128,
    pub latency_ms: i32,
    pub game_mode: Option<GameMode>,
    pub display_name: Option<String>,
}

#[derive(Default)]
pub(crate) struct WorldCache(Option<CurrentWorld>);

pub(crate) struct CurrentWorld {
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

impl CurrentWorld {
    pub(crate) fn handle(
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
        let handle = EntityHandle {
            generation: self.info.generation,
            entity_id,
            serial: next_identity()?,
        };
        let reference = game
            .env
            .new_weak_ref(entity)
            .map_err(|error| map_local_jni_error(game.env, error))?;
        self.entities.insert(entity_id, (handle, reference));
        Ok(handle)
    }
}

impl Session {
    pub(crate) fn with_world<T: Send + 'static>(
        &self,
        operation: impl for<'local> FnOnce(
            &mut Mapped<'_, 'local>,
            &JObject<'local>,
            &JObject<'local>,
            &JObject<'local>,
            &mut CurrentWorld,
        ) -> Result<T>
        + Send
        + 'static,
    ) -> Result<Option<T>> {
        let cache = self.world_cache.clone();
        self.with_game_thread(move |env, members, client| {
            let mut game = Mapped { env, members };
            let level = game.field_object(client, "minecraft.client.level")?;
            let player = game.field_object(client, "minecraft.client.player")?;
            let mut cache = cache.lock().unwrap_or_else(|error| error.into_inner());
            if level.is_null() || player.is_null() {
                cache.0 = None;
                return Ok(None);
            }
            if let Some(world) = &cache.0
                && !same_target(&mut game, &world.level, &level)?
            {
                cache.0 = None;
            }
            let key = game.call_object(&level, "minecraft.level.dimension")?;
            let location = game.call_object(&key, "minecraft.resource_key.location")?;
            let dimension = game.external_object(&location, c"toString", "()Ljava/lang/String;")?;
            let dimension = game.string(dimension)?;
            if let Some(world) = &mut cache.0
                && world.info.dimension == dimension
            {
                return operation(&mut game, client, &level, &player, world).map(Some);
            }
            cache.0 = None;
            let level_ref = game
                .env
                .new_weak_ref(&level)
                .map_err(|error| map_local_jni_error(game.env, error))?;
            let world = cache.0.insert(CurrentWorld {
                level: level_ref,
                info: WorldInfo {
                    dimension,
                    generation: WorldGeneration(next_identity()?),
                },
                entities: HashMap::new(),
            });
            operation(&mut game, client, &level, &player, world).map(Some)
        })
    }

    /// Returns the current dimension and world generation.
    pub fn world(&self) -> Result<Option<WorldInfo>> {
        self.with_world(|_, _, _, _, world| Ok(world.info.clone()))
    }

    /// Whether the client has both a level and a local player.
    pub fn in_world(&self) -> Result<bool> {
        self.with_world(|_, _, _, _, _| Ok(()))
            .map(|world| world.is_some())
    }

    /// Snapshots every tracked entity, including the local player and entities outside the view.
    pub fn entities(&self) -> Result<Option<Vec<EntitySnapshot>>> {
        let legacy = self.environment().minecraft_version == "1.21";
        self.with_world(move |game, _, level, player, world| {
            let all = game.call_object(level, "minecraft.client_level.entities_for_rendering")?;
            let player_id = game.call_int(player, "minecraft.entity.get_id")?;
            let mut snapshots = Vec::new();
            game.each(&all, 96, |game, entity| {
                if !game.call_bool(entity, "minecraft.entity.is_removed")? {
                    let id = game.call_int(entity, "minecraft.entity.get_id")?;
                    let handle = world.handle(game, entity, id)?;
                    snapshots.push(read_entity(game, entity, handle, legacy)?);
                }
                Ok(())
            })?;
            if !snapshots.iter().any(|entity| entity.entity_id == player_id)
                && !game.call_bool(player, "minecraft.entity.is_removed")?
            {
                let handle = world.handle(game, player, player_id)?;
                snapshots.push(read_entity(game, player, handle, legacy)?);
            }
            let live: std::collections::HashSet<_> = snapshots.iter().map(|e| e.handle).collect();
            world
                .entities
                .retain(|_, (handle, _)| live.contains(handle));
            Ok(snapshots)
        })
    }

    /// Resolves an entity handle on the game thread. Returns `None` after removal or a world change.
    pub fn entity(&self, handle: EntityHandle) -> Result<Option<EntitySnapshot>> {
        let legacy = self.environment().minecraft_version == "1.21";
        self.with_world(move |game, _, level, player, world| {
            if handle.generation != world.info.generation {
                return Ok(None);
            }
            let Some((current, reference)) = world.entities.get(&handle.entity_id) else {
                return Ok(None);
            };
            if *current != handle {
                return Ok(None);
            }
            let entity = object_call(
                game,
                level,
                "minecraft.client_level.get_entity",
                &[INT],
                &[handle.entity_id.into()],
            )?;
            let entity = if entity.is_null()
                && game.call_int(player, "minecraft.entity.get_id")? == handle.entity_id
            {
                player
            } else {
                &entity
            };
            if entity.is_null()
                || !same_target(game, reference, entity)?
                || game.call_bool(entity, "minecraft.entity.is_removed")?
            {
                world.entities.remove(&handle.entity_id);
                return Ok(None);
            }
            read_entity(game, entity, handle, legacy).map(Some)
        })
        .map(Option::flatten)
    }

    /// Reads the crosshair target, or `Hit::Miss` if the game has no current target.
    pub fn hit(&self) -> Result<Option<Hit>> {
        self.with_world(|game, client, level, player, world| {
            let hit = game.field_object(client, "minecraft.client.hit_result")?;
            read_hit(game, &hit, level, player, world)
        })
    }

    pub fn block(&self, pos: BlockPos) -> Result<Option<BlockSample>> {
        self.with_world(move |game, _, level, _, _| read_block(game, level, pos))
    }

    /// Samples a cube in x, then z, then y order (x varies fastest).
    pub fn blocks(
        &self,
        center: BlockPos,
        radius: u8,
    ) -> Result<Option<Vec<(BlockPos, BlockSample)>>> {
        if radius > 32 {
            return Err(BridgeError::invalid("radius", "must be at most 32"));
        }
        let radius = i32::from(radius);
        if [center.x, center.y, center.z]
            .into_iter()
            .any(|axis| axis.checked_sub(radius).is_none() || axis.checked_add(radius).is_none())
        {
            return Err(BridgeError::invalid(
                "center",
                "cube exceeds i32 block coordinates",
            ));
        }
        self.with_world(move |game, _, level, _, _| {
            let reader = BlockReader::resolve(game)?;
            let mut samples = Vec::with_capacity((2 * radius + 1).pow(3) as usize);
            for y in center.y - radius..=center.y + radius {
                for z in center.z - radius..=center.z + radius {
                    for x in center.x - radius..=center.x + radius {
                        let pos = BlockPos { x, y, z };
                        let sample = game.frame(24, |game| reader.read(game, level, pos))?;
                        samples.push((pos, sample));
                    }
                }
            }
            Ok(samples)
        })
    }

    /// Clips a segment using the game's outline or collision shapes and optional fluid collisions.
    pub fn raycast(&self, from: Vec3, to: Vec3, blocks: bool, fluids: bool) -> Result<Option<Hit>> {
        if ![from.x, from.y, from.z, to.x, to.y, to.z]
            .into_iter()
            .all(f64::is_finite)
        {
            return Err(BridgeError::invalid("ray", "endpoints must be finite"));
        }
        self.with_world(move |game, _, level, player, world| {
            let start = new_vec3(game, from)?;
            let end = new_vec3(game, to)?;
            let block_mode = game.static_object(if blocks {
                "minecraft.clip_context_block.outline"
            } else {
                "minecraft.clip_context_block.collider"
            })?;
            let fluid_mode = game.static_object(if fluids {
                "minecraft.clip_context_fluid.any"
            } else {
                "minecraft.clip_context_fluid.none"
            })?;
            let context = game.construct(
                "minecraft.clip_context.new",
                &[JavaType::Object; 5],
                &[&start, &end, &block_mode, &fluid_mode, player]
                    .map(|obj| JValue::from(obj).as_jni()),
            )?;
            let hit = object_call(
                game,
                level,
                "minecraft.level.clip",
                &[JavaType::Object],
                &[(&context).into()],
            )?;
            read_hit(game, &hit, level, player, world)
        })
    }

    pub fn tab(&self) -> Result<Option<Vec<TabEntry>>> {
        let legacy = self.environment().minecraft_version == "1.21";
        self.with_world(move |game, client, _, _, _| {
            let connection = game.call_object(client, "minecraft.client.get_connection")?;
            if connection.is_null() {
                return Ok(Vec::new());
            }
            let players = game.call_object(
                &connection,
                "minecraft.client_packet_listener.get_online_players",
            )?;
            let mut entries = Vec::new();
            game.each(&players, 32, |game, info| {
                let profile = game.call_object(info, "minecraft.player_info.get_profile")?;
                let id = game.external_object(
                    &profile,
                    if legacy { c"getId" } else { c"id" },
                    "()Ljava/util/UUID;",
                )?;
                let mode = game.call_object(info, "minecraft.player_info.get_game_mode")?;
                let display =
                    game.call_object(info, "minecraft.player_info.get_tab_list_display_name")?;
                entries.push(TabEntry {
                    name: profile_name(game, &profile, legacy)?,
                    uuid: read_uuid(game, &id)?,
                    latency_ms: game.call_int(info, "minecraft.player_info.get_latency")?,
                    game_mode: read_mode(game, &mode)?,
                    display_name: component_text(game, &display)?,
                });
                Ok(())
            })?;
            Ok(entries)
        })
    }
}

const INT: JavaType = JavaType::Primitive(Primitive::Int);
const DOUBLE: JavaType = JavaType::Primitive(Primitive::Double);

pub(crate) fn object_call<'local, const N: usize>(
    game: &mut Mapped<'_, 'local>,
    receiver: &JObject<'_>,
    symbol: &str,
    types: &[JavaType; N],
    args: &[JValue<'_>; N],
) -> Result<JObject<'local>> {
    game.call(
        receiver,
        symbol,
        types,
        ReturnType::Object,
        &args.each_ref().map(JValue::as_jni),
    )?
    .l()
    .map_err(|error| map_local_jni_error(game.env, error))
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

struct BlockReader<'local> {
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
    fn resolve(game: &mut Mapped<'_, 'local>) -> Result<Self> {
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

    fn read(
        &self,
        game: &mut Mapped<'_, '_>,
        level: &JObject<'_>,
        pos: BlockPos,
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
        let id = call_obj(game.env, &block, self.get_description_id, &[])?;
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
        Ok(BlockSample {
            block_id: game.string(id)?,
            air: call_bool(game.env, &state, self.is_air)?,
            replaceable: call_bool(game.env, &state, self.can_be_replaced)?,
            collision_empty: call_bool(game.env, &shape, self.shape_is_empty)?,
            fluid: !call_bool(game.env, &fluid, self.fluid_is_empty)?,
        })
    }
}

fn read_block(
    game: &mut Mapped<'_, '_>,
    level: &JObject<'_>,
    pos: BlockPos,
) -> Result<BlockSample> {
    let reader = BlockReader::resolve(game)?;
    reader.read(game, level, pos)
}

fn read_hit(
    game: &mut Mapped<'_, '_>,
    hit: &JObject<'_>,
    level: &JObject<'_>,
    player: &JObject<'_>,
    world: &mut CurrentWorld,
) -> Result<Hit> {
    if hit.is_null() {
        return Ok(Hit::Miss);
    }
    let kind = game.call_object(hit, "minecraft.hit_result.get_type")?;
    let miss = game.static_object("minecraft.hit_result_type.miss")?;
    if game.same_object(&kind, &miss)? {
        return Ok(Hit::Miss);
    }
    let location = game.call_object(hit, "minecraft.hit_result.get_location")?;
    let location = game.vec3(&location)?;
    let block = game.static_object("minecraft.hit_result_type.block")?;
    if game.same_object(&kind, &block)? {
        let pos = game.call_object(hit, "minecraft.block_hit_result.get_block_pos")?;
        let face = game.call_object(hit, "minecraft.block_hit_result.get_direction")?;
        let direction = game.call_int(&face, "minecraft.direction.get_3d_data_value")?;
        let face = [
            Direction::Down,
            Direction::Up,
            Direction::North,
            Direction::South,
            Direction::West,
            Direction::East,
        ]
        .get(direction as usize)
        .copied()
        .ok_or_else(|| jvm_error("unknown block face"))?;
        return Ok(Hit::Block {
            pos: BlockPos {
                x: game.call_int(&pos, "minecraft.block_pos.get_x")?,
                y: game.call_int(&pos, "minecraft.block_pos.get_y")?,
                z: game.call_int(&pos, "minecraft.block_pos.get_z")?,
            },
            face,
            location,
            inside: game.call_bool(hit, "minecraft.block_hit_result.is_inside")?,
        });
    }
    let entity_type = game.static_object("minecraft.hit_result_type.entity")?;
    if !game.same_object(&kind, &entity_type)? {
        return Err(jvm_error("unknown hit type"));
    }
    let entity = game.call_object(hit, "minecraft.entity_hit_result.get_entity")?;
    if entity.is_null() || game.call_bool(&entity, "minecraft.entity.is_removed")? {
        return Ok(Hit::Miss);
    }
    let entity_id = game.call_int(&entity, "minecraft.entity.get_id")?;
    let current = object_call(
        game,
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
    let handle = world.handle(game, &entity, entity_id)?;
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
