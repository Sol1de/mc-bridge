use crate::{BridgeError, Result, Session, environment::map_local_jni_error, mapped::Mapped};
use jvm_link::jni::{
    objects::{JObject, JValue},
    signature::{JavaType, Primitive, ReturnType},
};

/// Position in blocks, or velocity in blocks per tick.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

/// Rotation in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rotation {
    pub yaw: f32,
    pub pitch: f32,
}

/// Axis-aligned bounding box in world coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameMode {
    Survival,
    Creative,
    Adventure,
    Spectator,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemStackInfo {
    pub item_id: String,
    pub count: i32,
    pub damage: i32,
    pub max_damage: i32,
    pub enchantments: Vec<(String, i32)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EquipmentInfo {
    pub main_hand: Option<ItemStackInfo>,
    pub off_hand: Option<ItemStackInfo>,
    /// In order from feet to head.
    pub armor: [Option<ItemStackInfo>; 4],
}

#[derive(Debug, Clone, PartialEq)]
pub struct EntitySnapshot {
    pub entity_id: i32,
    /// Java UUID bits in standard high-to-low order.
    pub uuid: u128,
    pub type_id: String,
    pub position: Vec3,
    pub previous_position: Vec3,
    pub velocity: Vec3,
    pub rotation: Rotation,
    pub aabb: Aabb,
    pub eye_height: f32,
    pub tick_count: i32,
    pub alive: bool,
    pub on_ground: bool,
    pub sneaking: bool,
    pub sprinting: bool,
    pub swimming: bool,
    pub gliding: bool,
    pub invisible: bool,
    pub glowing: bool,
    pub custom_name: Option<String>,
    pub profile_name: Option<String>,
    pub health: Option<f32>,
    pub absorption: Option<f32>,
    pub hurt_time: Option<i32>,
    pub equipment: Option<EquipmentInfo>,
    pub vehicle_id: Option<i32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlayerSnapshot {
    pub entity: EntitySnapshot,
    pub max_health: f32,
    pub fall_distance: f64,
    pub food: i32,
    pub saturation: f32,
    pub using_item: bool,
    pub use_ticks_remaining: i32,
    pub game_mode: GameMode,
    pub flying: bool,
    pub may_fly: bool,
    pub instabuild: bool,
    pub attack_strength: f32,
}

impl Session {
    /// Reads a single owned snapshot of the local player, or `None` outside a world.
    pub fn player(&self) -> Result<Option<PlayerSnapshot>> {
        let legacy_profile = self.environment().minecraft_version == "1.21";
        self.with_player(move |game, client, player| {
            read_player(game, client, player, legacy_profile)
        })
    }

    /// Sets current and previous rotation so the camera turns without interpolation.
    pub fn set_rotation(&self, rotation: Rotation) -> Result<Option<()>> {
        if !rotation.yaw.is_finite() || !rotation.pitch.is_finite() {
            return Err(invalid("rotation", "angles must be finite"));
        }
        if !(-90.0..=90.0).contains(&rotation.pitch) {
            return Err(invalid("pitch", "must be between -90 and 90 degrees"));
        }
        self.with_player(move |game, _, player| {
            game.write_fields(
                player,
                Primitive::Float,
                [
                    ("minecraft.entity.y_rot", rotation.yaw.into()),
                    ("minecraft.entity.x_rot", rotation.pitch.into()),
                    ("minecraft.entity.y_rot_o", rotation.yaw.into()),
                    ("minecraft.entity.x_rot_o", rotation.pitch.into()),
                ],
            )
        })
    }

    /// Applies mouse deltas using the game's sensitivity, inversion and pitch clamp.
    pub fn turn(&self, dyaw: f64, dpitch: f64) -> Result<Option<()>> {
        if !dyaw.is_finite() || !dpitch.is_finite() {
            return Err(invalid("mouse delta", "both deltas must be finite"));
        }
        self.with_player(move |game, client, _| {
            let mouse = game.field_object(client, "minecraft.client.mouse_handler")?;
            let dx = "minecraft.mouse_handler.accumulated_dx";
            let dy = "minecraft.mouse_handler.accumulated_dy";
            let pending_x = game.field_double(&mouse, dx)?;
            let pending_y = game.field_double(&mouse, dy)?;
            game.write_fields(
                &mouse,
                Primitive::Double,
                [(dx, dyaw.into()), (dy, dpitch.into())],
            )?;
            // Use one nominal game tick for the smooth-camera time step.
            let result = game.call(
                &mouse,
                "minecraft.mouse_handler.turn_player",
                &[JavaType::Primitive(Primitive::Double)],
                VOID,
                &[JValue::Double(0.05).as_jni()],
            );
            // Preserve real mouse movement queued for the next frame.
            let restore = game.write_fields(
                &mouse,
                Primitive::Double,
                [(dx, pending_x.into()), (dy, pending_y.into())],
            );
            result?;
            restore
        })
    }

    /// Sets the velocity used for the next movement update.
    pub fn set_velocity(&self, velocity: Vec3) -> Result<Option<()>> {
        self.set_player_vector("minecraft.entity.set_delta_movement", "velocity", velocity)
    }

    /// Sets the client-side position.
    pub fn set_position(&self, position: Vec3) -> Result<Option<()>> {
        self.set_player_vector("minecraft.entity.set_pos", "position", position)
    }

    /// Sets the client-side on-ground flag.
    pub fn set_on_ground(&self, on_ground: bool) -> Result<Option<()>> {
        self.with_player(move |game, _, player| {
            set_flag(game, player, "minecraft.entity.set_on_ground", on_ground)
        })
    }

    /// Starts or stops sprinting through the local player's own state change.
    pub fn set_sprinting(&self, sprinting: bool) -> Result<Option<()>> {
        self.with_player(move |game, _, player| {
            set_flag(
                game,
                player,
                "minecraft.local_player.set_sprinting",
                sprinting,
            )
        })
    }

    /// Holds or releases the logical Sneak key.
    pub fn set_sneaking(&self, sneaking: bool) -> Result<Option<()>> {
        self.with_player(move |game, client, _| {
            let options = game.field_object(client, "minecraft.client.options")?;
            let key = game.field_object(&options, "minecraft.options.key_shift")?;
            game.set_key_down(&key, sneaking)
        })
    }

    /// Requests a respawn when the local player is dead.
    pub fn respawn(&self) -> Result<Option<()>> {
        self.with_player(|game, _, player| {
            let health = game.call_float(player, "minecraft.living_entity.get_health")?;
            if health.is_nan() || health > 0.0 {
                return Err(invalid("player", "must be dead to respawn"));
            }
            game.call(player, "minecraft.local_player.respawn", &[], VOID, &[])?;
            Ok(())
        })
    }

    fn set_player_vector(
        &self,
        symbol: &'static str,
        argument: &'static str,
        value: Vec3,
    ) -> Result<Option<()>> {
        let values = [value.x, value.y, value.z];
        if !values.into_iter().all(f64::is_finite) {
            return Err(invalid(argument, "all coordinates must be finite"));
        }
        self.with_player(move |game, _, player| {
            game.call(
                player,
                symbol,
                &[JavaType::Primitive(Primitive::Double); 3],
                VOID,
                &values.map(|value| JValue::Double(value).as_jni()),
            )?;
            Ok(())
        })
    }

    fn with_player<T: Send + 'static>(
        &self,
        operation: impl for<'local> FnOnce(
            &mut Mapped<'_, 'local>,
            &JObject<'local>,
            &JObject<'local>,
        ) -> Result<T>
        + Send
        + 'static,
    ) -> Result<Option<T>> {
        self.with_game_thread(move |env, members, client| {
            let mut game = Mapped { env, members };
            let level = game.field_object(client, "minecraft.client.level")?;
            if level.is_null() {
                return Ok(None);
            }
            let player = game.field_object(client, "minecraft.client.player")?;
            if player.is_null() {
                return Ok(None);
            }
            operation(&mut game, client, &player).map(Some)
        })
    }
}

const VOID: ReturnType = ReturnType::Primitive(Primitive::Void);

fn invalid(argument: &'static str, reason: &'static str) -> BridgeError {
    BridgeError::InvalidArgument { argument, reason }
}

fn set_flag(
    game: &mut Mapped<'_, '_>,
    object: &JObject<'_>,
    symbol: &str,
    value: bool,
) -> Result<()> {
    game.call(
        object,
        symbol,
        &[JavaType::Primitive(Primitive::Boolean)],
        VOID,
        &[JValue::from(value).as_jni()],
    )?;
    Ok(())
}

fn read_player<'local>(
    game: &mut Mapped<'_, 'local>,
    client: &JObject<'local>,
    player: &JObject<'local>,
    legacy_profile: bool,
) -> Result<PlayerSnapshot> {
    game.env
        .ensure_local_capacity(96)
        .map_err(|error| map_local_jni_error(game.env, error))?;
    let food = game.call_object(player, "minecraft.player.get_food_data")?;
    let abilities = game.call_object(player, "minecraft.player.get_abilities")?;
    let attack_strength = game
        .call(
            player,
            "minecraft.player.get_attack_strength_scale",
            &[JavaType::Primitive(Primitive::Float)],
            ReturnType::Primitive(Primitive::Float),
            &[JValue::Float(0.0).as_jni()],
        )?
        .f()
        .map_err(|error| map_local_jni_error(game.env, error))?;
    Ok(PlayerSnapshot {
        entity: read_entity(game, player, legacy_profile)?,
        max_health: game.call_float(player, "minecraft.living_entity.get_max_health")?,
        fall_distance: game.members.read_entity_fall_distance(game.env, player)?,
        food: game.call_int(&food, "minecraft.food_data.get_food_level")?,
        saturation: game.call_float(&food, "minecraft.food_data.get_saturation_level")?,
        using_item: game.call_bool(player, "minecraft.living_entity.is_using_item")?,
        use_ticks_remaining: game.call_int(
            player,
            "minecraft.living_entity.get_use_item_remaining_ticks",
        )?,
        game_mode: read_game_mode(game, client)?,
        flying: game.field_bool(&abilities, "minecraft.abilities.flying")?,
        may_fly: game.field_bool(&abilities, "minecraft.abilities.mayfly")?,
        instabuild: game.field_bool(&abilities, "minecraft.abilities.instabuild")?,
        attack_strength,
    })
}

fn read_game_mode(game: &mut Mapped<'_, '_>, client: &JObject<'_>) -> Result<GameMode> {
    let controller = game.field_object(client, "minecraft.client.game_mode")?;
    let mode = game.call_object(
        &controller,
        "minecraft.multi_player_game_mode.get_player_mode",
    )?;
    for (symbol, value) in [
        ("minecraft.game_type.survival", GameMode::Survival),
        ("minecraft.game_type.creative", GameMode::Creative),
        ("minecraft.game_type.adventure", GameMode::Adventure),
        ("minecraft.game_type.spectator", GameMode::Spectator),
    ] {
        let constant = game.static_object(symbol)?;
        if game
            .env
            .is_same_object(&mode, &constant)
            .map_err(|error| map_local_jni_error(game.env, error))?
        {
            return Ok(value);
        }
    }
    Err(BridgeError::Jvm {
        message: "unknown local player game mode".to_owned(),
    })
}

fn read_entity<'local>(
    game: &mut Mapped<'_, 'local>,
    player: &JObject<'local>,
    legacy_profile: bool,
) -> Result<EntitySnapshot> {
    let uuid = game.call_object(player, "minecraft.entity.get_uuid")?;
    let high = game
        .external(&uuid, c"getMostSignificantBits", "()J")?
        .j()
        .map_err(|error| map_local_jni_error(game.env, error))?;
    let low = game
        .external(&uuid, c"getLeastSignificantBits", "()J")?
        .j()
        .map_err(|error| map_local_jni_error(game.env, error))?;
    let entity_type = game.call_object(player, "minecraft.entity.get_type")?;
    let type_id = game.call_object(&entity_type, "minecraft.entity_type.get_description_id")?;
    let velocity = game.call_object(player, "minecraft.entity.get_delta_movement")?;
    let aabb = game.call_object(player, "minecraft.entity.get_bounding_box")?;
    let custom_name = game.call_object(player, "minecraft.entity.get_custom_name")?;
    let custom_name = if custom_name.is_null() {
        None
    } else {
        let name = game.call_object(&custom_name, "minecraft.component.get_string")?;
        Some(game.string(name)?)
    };
    let profile = game.call_object(player, "minecraft.player.get_game_profile")?;
    let profile_name_accessor = if legacy_profile { c"getName" } else { c"name" };
    let profile_name =
        game.external_object(&profile, profile_name_accessor, "()Ljava/lang/String;")?;
    let vehicle = game.call_object(player, "minecraft.entity.get_vehicle")?;
    let vehicle_id = if vehicle.is_null() {
        None
    } else {
        Some(game.call_int(&vehicle, "minecraft.entity.get_id")?)
    };
    Ok(EntitySnapshot {
        entity_id: game.call_int(player, "minecraft.entity.get_id")?,
        uuid: (u128::from(high as u64) << 64) | u128::from(low as u64),
        type_id: game.string(type_id)?,
        position: Vec3 {
            x: game.call_double(player, "minecraft.entity.get_x")?,
            y: game.call_double(player, "minecraft.entity.get_y")?,
            z: game.call_double(player, "minecraft.entity.get_z")?,
        },
        previous_position: Vec3 {
            x: game.field_double(player, "minecraft.entity.xo")?,
            y: game.field_double(player, "minecraft.entity.yo")?,
            z: game.field_double(player, "minecraft.entity.zo")?,
        },
        velocity: Vec3 {
            x: game.field_double(&velocity, "minecraft.vec3.x")?,
            y: game.field_double(&velocity, "minecraft.vec3.y")?,
            z: game.field_double(&velocity, "minecraft.vec3.z")?,
        },
        rotation: Rotation {
            yaw: game.call_float(player, "minecraft.entity.get_y_rot")?,
            pitch: game.call_float(player, "minecraft.entity.get_x_rot")?,
        },
        aabb: Aabb {
            min: Vec3 {
                x: game.field_double(&aabb, "minecraft.aabb.min_x")?,
                y: game.field_double(&aabb, "minecraft.aabb.min_y")?,
                z: game.field_double(&aabb, "minecraft.aabb.min_z")?,
            },
            max: Vec3 {
                x: game.field_double(&aabb, "minecraft.aabb.max_x")?,
                y: game.field_double(&aabb, "minecraft.aabb.max_y")?,
                z: game.field_double(&aabb, "minecraft.aabb.max_z")?,
            },
        },
        eye_height: game.call_float(player, "minecraft.entity.get_eye_height")?,
        tick_count: game.field_int(player, "minecraft.entity.tick_count")?,
        alive: game.call_bool(player, "minecraft.entity.is_alive")?,
        on_ground: game.call_bool(player, "minecraft.entity.on_ground")?,
        sneaking: game.call_bool(player, "minecraft.entity.is_shift_key_down")?,
        sprinting: game.call_bool(player, "minecraft.entity.is_sprinting")?,
        swimming: game.call_bool(player, "minecraft.entity.is_swimming")?,
        gliding: game.call_bool(player, "minecraft.living_entity.is_fall_flying")?,
        invisible: game.call_bool(player, "minecraft.entity.is_invisible")?,
        glowing: game.call_bool(player, "minecraft.entity.is_currently_glowing")?,
        custom_name,
        profile_name: Some(game.string(profile_name)?),
        health: Some(game.call_float(player, "minecraft.living_entity.get_health")?),
        absorption: Some(game.call_float(player, "minecraft.living_entity.get_absorption_amount")?),
        hurt_time: Some(game.field_int(player, "minecraft.living_entity.hurt_time")?),
        equipment: Some(read_equipment(game, player)?),
        vehicle_id,
    })
}

fn read_equipment(game: &mut Mapped<'_, '_>, player: &JObject<'_>) -> Result<EquipmentInfo> {
    let mut item = |slot| {
        let key = game.static_object(slot)?;
        let stack = game
            .call(
                player,
                "minecraft.living_entity.get_item_by_slot",
                &[JavaType::Object],
                ReturnType::Object,
                &[JValue::from(&key).as_jni()],
            )?
            .l()
            .map_err(|error| map_local_jni_error(game.env, error))?;
        read_item(game, &stack)
    };
    Ok(EquipmentInfo {
        main_hand: item("minecraft.equipment_slot.mainhand")?,
        off_hand: item("minecraft.equipment_slot.offhand")?,
        armor: [
            item("minecraft.equipment_slot.feet")?,
            item("minecraft.equipment_slot.legs")?,
            item("minecraft.equipment_slot.chest")?,
            item("minecraft.equipment_slot.head")?,
        ],
    })
}

fn read_item(game: &mut Mapped<'_, '_>, stack: &JObject<'_>) -> Result<Option<ItemStackInfo>> {
    if game.call_bool(stack, "minecraft.item_stack.is_empty")? {
        return Ok(None);
    }
    let item = game.call_object(stack, "minecraft.item_stack.get_item")?;
    let item_id = game.call_object(&item, "minecraft.item.get_description_id")?;
    let enchantments = game.call_object(stack, "minecraft.item_stack.get_enchantments")?;
    let entries = game.call_object(&enchantments, "minecraft.item_enchantments.entry_set")?;
    let iterator = game.external_object(&entries, c"iterator", "()Ljava/util/Iterator;")?;
    let mut enchantments = Vec::new();
    while game
        .external(&iterator, c"hasNext", "()Z")?
        .z()
        .map_err(|error| map_local_jni_error(game.env, error))?
    {
        let entry = game.external_object(&iterator, c"next", "()Ljava/lang/Object;")?;
        let holder = game.external_object(&entry, c"getKey", "()Ljava/lang/Object;")?;
        let name = game.call_object(&holder, "minecraft.holder.get_registered_name")?;
        let level = game
            .external(&entry, c"getIntValue", "()I")?
            .i()
            .map_err(|error| map_local_jni_error(game.env, error))?;
        enchantments.push((game.string(name)?, level));
        game.env.delete_local_ref(holder);
        game.env.delete_local_ref(entry);
    }
    Ok(Some(ItemStackInfo {
        item_id: game.string(item_id)?,
        count: game.call_int(stack, "minecraft.item_stack.get_count")?,
        damage: game.call_int(stack, "minecraft.item_stack.get_damage_value")?,
        max_damage: game.call_int(stack, "minecraft.item_stack.get_max_damage")?,
        enchantments,
    }))
}
