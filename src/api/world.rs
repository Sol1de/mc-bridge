use crate::{
    BridgeError, EntitySnapshot, GameMode, Result, Session, Vec3,
    api::player::{component_text, profile_name, read_entity, read_mode, read_uuid},
    runtime::{
        jni::mapped::Mapped,
        probe::map_local_jni_error,
        world_cache::{
            BlockReader, WorldCache, is_removed, new_vec3, read_block, read_hit, read_legacy_block,
        },
    },
};
use jvm_link::jni::{
    objects::{JObject, JValue},
    signature::{JavaType, Primitive, ReturnType},
};

const INT: JavaType = JavaType::Primitive(Primitive::Int);
const BOOLEAN: JavaType = JavaType::Primitive(Primitive::Boolean);

/// Identity of the client world observed by this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WorldGeneration(u64);

impl WorldGeneration {
    pub(crate) fn new(id: u64) -> Self {
        Self(id)
    }
}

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
    pub(crate) fn new(generation: WorldGeneration, entity_id: i32, serial: u64) -> Self {
        Self {
            generation,
            entity_id,
            serial,
        }
    }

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

impl Session {
    pub(crate) fn with_world<T: Send + 'static>(
        &self,
        operation: impl for<'local> FnOnce(
            &mut Mapped<'_, 'local>,
            &JObject<'local>,
            &JObject<'local>,
            &JObject<'local>,
            &std::sync::Mutex<WorldCache>,
        ) -> Result<T>
        + Send
        + 'static,
    ) -> Result<Option<T>> {
        let cache = self.world_cache.clone();
        self.with_game_thread(move |env, members, client| {
            let mut game = Mapped { env, members };
            let level = game.field_object(client, "minecraft.client.level")?;
            let player = game.field_object(client, "minecraft.client.player")?;
            if WorldCache::sync(&cache, &mut game, &level, &player)?.is_none() {
                return Ok(None);
            }
            // Drop world_cache before invoking Java methods so re-entrant hooks never deadlock.
            operation(&mut game, client, &level, &player, &cache).map(Some)
        })
    }

    /// Returns the current dimension and world generation.
    pub fn world(&self) -> Result<Option<WorldInfo>> {
        let cache = self.world_cache.clone();
        self.with_game_thread(move |env, members, client| {
            let mut game = Mapped { env, members };
            let level = game.field_object(client, "minecraft.client.level")?;
            let player = game.field_object(client, "minecraft.client.player")?;
            WorldCache::sync(&cache, &mut game, &level, &player)
        })
    }

    /// Whether the client has both a level and a local player.
    pub fn in_world(&self) -> Result<bool> {
        self.with_world(|_, _, _, _, _| Ok(()))
            .map(|world| world.is_some())
    }

    /// Snapshots every tracked entity, including the local player and entities outside the view.
    pub fn entities(&self) -> Result<Option<Vec<EntitySnapshot>>> {
        let legacy = self.legacy_profile();
        self.with_world(move |game, _, level, player, cache| {
            let all = game.call_object(level, "minecraft.client_level.entities_for_rendering")?;
            let player_id = game.call_int(player, "minecraft.entity.get_id")?;
            let mut snapshots = Vec::new();
            game.each(&all, 96, |game, entity| {
                if !is_removed(game, entity)? {
                    let id = game.call_int(entity, "minecraft.entity.get_id")?;
                    let handle = WorldCache::handle(cache, game, entity, id)?;
                    snapshots.push(read_entity(game, entity, handle, legacy)?);
                }
                Ok(())
            })?;
            if !snapshots.iter().any(|entity| entity.entity_id == player_id)
                && !is_removed(game, player)?
            {
                let handle = WorldCache::handle(cache, game, player, player_id)?;
                snapshots.push(read_entity(game, player, handle, legacy)?);
            }
            let live: std::collections::HashSet<_> = snapshots.iter().map(|e| e.handle).collect();
            WorldCache::retain_live(cache, &live);
            Ok(snapshots)
        })
    }

    /// Resolves an entity handle on the game thread. Returns `None` after removal or a world change.
    pub fn entity(&self, handle: EntityHandle) -> Result<Option<EntitySnapshot>> {
        let legacy = self.legacy_profile();
        self.with_world(move |game, _, level, player, cache| {
            if !WorldCache::has_handle(cache, handle) {
                return Ok(None);
            }
            let entity = game.call_object_args(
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
            let matches = if entity.is_null() {
                false
            } else {
                WorldCache::matches_entity(cache, game, handle, entity)?
            };
            if !matches || is_removed(game, entity)? {
                WorldCache::remove_entity(cache, handle.entity_id);
                return Ok(None);
            }
            read_entity(game, entity, handle, legacy).map(Some)
        })
        .map(Option::flatten)
    }

    /// Reads the crosshair target, or `Hit::Miss` if the game has no current target.
    pub fn hit(&self) -> Result<Option<Hit>> {
        self.with_world(|game, client, level, player, cache| {
            let hit = game.field_object(client, "minecraft.client.hit_result")?;
            read_hit(game, &hit, level, player, cache)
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
            let reader = if game.legacy() {
                None
            } else {
                Some(BlockReader::resolve(game)?)
            };
            let mut samples = Vec::with_capacity((2 * radius + 1).pow(3) as usize);
            game.frame(32, |game| {
                let mut block_ids = Vec::with_capacity(8);
                for y in center.y - radius..=center.y + radius {
                    for z in center.z - radius..=center.z + radius {
                        for x in center.x - radius..=center.x + radius {
                            let pos = BlockPos { x, y, z };
                            let sample = match &reader {
                                Some(reader) => {
                                    reader.read(game, level, pos, Some(&mut block_ids))?
                                }
                                None => read_legacy_block(game, level, pos)?,
                            };
                            samples.push((pos, sample));
                        }
                    }
                }
                Ok(())
            })?;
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
            if game.legacy() {
                // (start, end, stopOnLiquid, ignoreBlockWithoutBoundingBox, returnLastUncollidableBlock)
                let hit = game
                    .call(
                        level,
                        "minecraft.level.ray_trace_blocks",
                        &[
                            JavaType::Object,
                            JavaType::Object,
                            BOOLEAN,
                            BOOLEAN,
                            BOOLEAN,
                        ],
                        ReturnType::Object,
                        &[
                            JValue::from(&start).as_jni(),
                            JValue::from(&end).as_jni(),
                            JValue::from(fluids).as_jni(),
                            JValue::from(!blocks).as_jni(),
                            JValue::from(false).as_jni(),
                        ],
                    )?
                    .l()
                    .map_err(|error| map_local_jni_error(game.env, error))?;
                return read_hit(game, &hit, level, player, world);
            }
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
            let hit = game.call_object_args(
                level,
                "minecraft.level.clip",
                &[JavaType::Object],
                &[(&context).into()],
            )?;
            read_hit(game, &hit, level, player, world)
        })
    }

    pub fn tab(&self) -> Result<Option<Vec<TabEntry>>> {
        let legacy = self.legacy_profile();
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
