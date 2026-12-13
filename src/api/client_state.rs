use crate::{
    BridgeError, Result, Rotation, Session, Vec3,
    runtime::{
        hooks::timing::{BASE_MS_PER_TICK, BASE_TICK_RATE, MS_PER_TICK, TimingHook},
        jni::mapped::Mapped,
        probe::{fsig, jstr, map_local_jni_error, msig},
    },
};
use jvm_link::jni::{
    objects::{JObject, JValue},
    signature::{JavaType, Primitive, ReturnType},
};

/// Client camera position, orientation and effective field of view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub position: Vec3,
    pub rotation: Rotation,
    pub fov_degrees: f32,
    pub third_person: bool,
}

/// An active effect on the local player. A duration of -1 is infinite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effect {
    pub id: String,
    pub amplifier: i32,
    pub duration_ticks: i32,
}

/// An attribute instance and its value including modifiers.
#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    pub id: String,
    pub base: f64,
    pub value: f64,
}

/// Current mouse sensitivity, configured field of view and gamma.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GameOptions {
    pub sensitivity: f64,
    pub fov_degrees: i32,
    pub gamma: f64,
}

const VOID: ReturnType = ReturnType::Primitive(Primitive::Void);
const RIGHT_CLICK_DELAY: &str = "minecraft.client.right_click_delay";
const MISS_TIME: &str = "minecraft.client.miss_time";
const TIMER_SPEED: &str = "minecraft.delta_tracker_timer.timer_speed";

impl Session {
    /// Reads the main camera and the effective FOV from its last world render.
    pub fn camera(&self) -> Result<Option<Camera>> {
        let hooks = self.timing_hooks.clone();
        let backend = self.backend.clone();
        self.with_player(move |game, client, _| {
            let renderer = game.field_object(client, "minecraft.client.game_renderer")?;
            // Before the hook: versions without a camera object (1.8.9 and older) fail here
            // with `AbsentInVersion` instead of rewriting their differently shaped FOV method.
            let camera = game.call_object(&renderer, "minecraft.game_renderer.get_main_camera")?;
            let state = hooks.acquire(&backend, game.env, game.members, TimingHook::Fov)?;
            let position = game.call_object(&camera, "minecraft.camera.get_position")?;
            let rendered_fov = game
                .env
                .get_field(&state, jstr(c"fov"), fsig("F").field_signature())
                .and_then(|value| value.f())
                .map_err(|error| map_local_jni_error(game.env, error))?;
            let fov_degrees = if rendered_fov.is_nan() {
                // The session may open between frames, before it can observe a render.
                let fov = game
                    .members
                    .call_game_renderer_get_fov(game.env, &renderer, &camera, 1.0, true)?;
                game.env
                    .set_field(
                        &state,
                        jstr(c"fov"),
                        fsig("F").field_signature(),
                        f32::NAN.into(),
                    )
                    .map_err(|error| map_local_jni_error(game.env, error))?;
                fov
            } else {
                rendered_fov
            };
            Ok(Camera {
                position: game.vec3(&position)?,
                rotation: Rotation {
                    yaw: game.call_float(&camera, "minecraft.camera.get_y_rot")?,
                    pitch: game.call_float(&camera, "minecraft.camera.get_x_rot")?,
                },
                fov_degrees,
                third_person: game.call_bool(&camera, "minecraft.camera.is_detached")?,
            })
        })
    }

    /// Returns the local player's active effects.
    pub fn effects(&self) -> Result<Option<Vec<Effect>>> {
        self.with_player(|game, _, player| {
            let active = game.call_object(player, "minecraft.living_entity.get_active_effects")?;
            let mut effects = Vec::new();
            game.each(&active, 16, |game, entry| {
                let id = if game.legacy() {
                    // Potion ids name the effect through `Potion.getName` (`potion.moveSpeed`).
                    let id = game.call_int(entry, "minecraft.mob_effect_instance.get_effect")?;
                    let potion = game.static_array_element("minecraft.potion.potion_types", id)?;
                    if potion.is_null() {
                        id.to_string()
                    } else {
                        let name = game.call_object(&potion, "minecraft.potion.get_name")?;
                        game.string(name)?
                    }
                } else {
                    let holder =
                        game.call_object(entry, "minecraft.mob_effect_instance.get_effect")?;
                    registered_name(game, &holder)?
                };
                effects.push(Effect {
                    id,
                    amplifier: game
                        .call_int(entry, "minecraft.mob_effect_instance.get_amplifier")?,
                    duration_ticks: game
                        .call_int(entry, "minecraft.mob_effect_instance.get_duration")?,
                });
                Ok(())
            })?;
            Ok(effects)
        })
    }

    /// Returns the local player's attribute instances.
    pub fn attributes(&self) -> Result<Option<Vec<Attribute>>> {
        self.with_player(|game, _, player| {
            let mut attributes = Vec::new();
            each_attribute(game, player, |game, entry, id| {
                attributes.push(Attribute {
                    id,
                    base: game.call_double(entry, "minecraft.attribute_instance.get_base_value")?,
                    value: game.call_double(entry, "minecraft.attribute_instance.get_value")?,
                });
                Ok(())
            })?;
            Ok(attributes)
        })
    }

    /// Sets the client-side base value of an existing local player attribute.
    pub fn set_attribute(&self, id: impl Into<String>, base: f64) -> Result<Option<()>> {
        if !base.is_finite() {
            return Err(BridgeError::invalid("base", "must be finite"));
        }
        let id = id.into();
        self.with_player(move |game, _, player| {
            let mut updated = false;
            each_attribute(game, player, |game, entry, name| {
                if !updated && name == id {
                    game.call(
                        entry,
                        "minecraft.attribute_instance.set_base_value",
                        &[JavaType::Primitive(Primitive::Double)],
                        VOID,
                        &[JValue::Double(base).as_jni()],
                    )?;
                    updated = true;
                }
                Ok(())
            })?;
            if updated {
                Ok(())
            } else {
                Err(BridgeError::invalid("id", "unknown attribute"))
            }
        })
    }

    /// Returns the main-hand item's cooldown fraction at the current tick.
    pub fn item_cooldown(&self) -> Result<Option<f32>> {
        self.with_player(|game, _, player| {
            if game.legacy() {
                // 1.7.10 to 1.8.9 have no item cooldowns.
                return Ok(0.0);
            }
            let cooldowns = game.call_object(player, "minecraft.player.get_cooldowns")?;
            let item = game.call_object(player, "minecraft.living_entity.get_main_hand_item")?;
            game.members
                .call_item_cooldown_percent(game.env, &cooldowns, &item, 0.0)
        })
    }

    /// Reads the use cooldown in ticks.
    pub fn right_click_delay(&self) -> Result<i32> {
        self.client_delay(RIGHT_CLICK_DELAY)
    }

    /// Sets the use cooldown in ticks.
    pub fn set_right_click_delay(&self, ticks: i32) -> Result<()> {
        self.set_client_delay(RIGHT_CLICK_DELAY, ticks)
    }

    /// Reads the attack miss cooldown in ticks.
    pub fn miss_time(&self) -> Result<i32> {
        self.client_delay(MISS_TIME)
    }

    /// Sets the attack miss cooldown in ticks.
    pub fn set_miss_time(&self, ticks: i32) -> Result<()> {
        self.set_client_delay(MISS_TIME, ticks)
    }

    fn client_delay(&self, field: &'static str) -> Result<i32> {
        self.with_game_thread(move |env, members, client| {
            Mapped { env, members }.field_int(client, field)
        })
    }

    fn set_client_delay(&self, field: &'static str, ticks: i32) -> Result<()> {
        if ticks < 0 {
            return Err(BridgeError::invalid("ticks", "must be non-negative"));
        }
        self.with_game_thread(move |env, members, client| {
            Mapped { env, members }.write_fields(client, Primitive::Int, [(field, ticks.into())])
        })
    }

    /// Reads the client timer speed relative to 20 ticks per second.
    pub fn tick_scale(&self) -> Result<f32> {
        let hooks = self.timing_hooks.clone();
        self.with_game_thread(move |env, members, client| {
            hooks.check_tick_error(env, members)?;
            let mut game = Mapped { env, members };
            let timer = game.field_object(client, "minecraft.client.timer")?;
            if game.legacy() {
                return game.field_float(&timer, TIMER_SPEED);
            }
            Ok(BASE_MS_PER_TICK / game.field_float(&timer, MS_PER_TICK)?)
        })
    }

    /// Sets the client timer and maintains the level tick rate while the hook is active.
    pub fn set_tick_scale(&self, scale: f32) -> Result<()> {
        let (ms, rate) = tick_timing(scale)?;
        let hooks = self.timing_hooks.clone();
        let backend = self.backend.clone();
        self.with_game_thread(move |env, members, client| {
            if (Mapped { env, members }).legacy() {
                // `Timer.timerSpeed` scales ticks directly; the world has no tick rate manager.
                let mut game = Mapped { env, members };
                let timer = game.field_object(client, "minecraft.client.timer")?;
                return game.write_fields(&timer, Primitive::Float, [(TIMER_SPEED, scale.into())]);
            }
            let state = hooks.acquire(&backend, env, members, TimingHook::Tick)?;
            let mut game = Mapped { env, members };
            let timer = game.field_object(client, "minecraft.client.timer")?;
            let previous = game.field_float(&timer, MS_PER_TICK)?;
            let level = game.field_object(client, "minecraft.client.level")?;
            let manager = if level.is_null() {
                None
            } else {
                Some(game.call_object(&level, "minecraft.client_level.tick_rate_manager")?)
            };
            game.write_fields(&timer, Primitive::Float, [(MS_PER_TICK, ms.into())])?;
            if let Some(manager) = manager
                && let Err(error) = game.call(
                    &manager,
                    "minecraft.tick_rate_manager.set_tick_rate",
                    &[JavaType::Primitive(Primitive::Float)],
                    VOID,
                    &[JValue::Float(rate).as_jni()],
                )
            {
                game.write_fields(&timer, Primitive::Float, [(MS_PER_TICK, previous.into())])?;
                return Err(error);
            }
            game.env
                .call_method(
                    &state,
                    jstr(c"setRate"),
                    msig("(F)V").method_signature(),
                    &[rate.into()],
                )
                .map_err(|error| map_local_jni_error(game.env, error))?;
            Ok(())
        })
    }

    /// Reads sensitivity, configured FOV and gamma, including on the title screen.
    pub fn options(&self) -> Result<GameOptions> {
        self.with_game_thread(|env, members, client| {
            let mut game = Mapped { env, members };
            let options = game.field_object(client, "minecraft.client.options")?;
            if game.legacy() {
                let mut float = |symbol| game.field_float(&options, symbol).map(f64::from);
                return Ok(GameOptions {
                    sensitivity: float("minecraft.options.mouse_sensitivity")?,
                    fov_degrees: float("minecraft.options.fov_setting")?.round() as i32,
                    gamma: float("minecraft.options.gamma_setting")?,
                });
            }
            let sensitivity = option_value(&mut game, &options, "minecraft.options.sensitivity")?;
            let fov = option_value(&mut game, &options, "minecraft.options.fov")?;
            let gamma = option_value(&mut game, &options, "minecraft.options.gamma")?;
            Ok(GameOptions {
                sensitivity: game
                    .external(&sensitivity, c"doubleValue", "()D")?
                    .d()
                    .map_err(|error| map_local_jni_error(game.env, error))?,
                fov_degrees: game
                    .external(&fov, c"intValue", "()I")?
                    .i()
                    .map_err(|error| map_local_jni_error(game.env, error))?,
                gamma: game
                    .external(&gamma, c"doubleValue", "()D")?
                    .d()
                    .map_err(|error| map_local_jni_error(game.env, error))?,
            })
        })
    }

    /// Sets gamma in memory, bypassing the game's range check.
    pub fn set_gamma(&self, gamma: f64) -> Result<()> {
        if !gamma.is_finite() || gamma < 0.0 {
            return Err(BridgeError::invalid(
                "gamma",
                "must be finite and non-negative",
            ));
        }
        self.with_game_thread(move |env, members, client| {
            let mut game = Mapped { env, members };
            let options = game.field_object(client, "minecraft.client.options")?;
            if game.legacy() {
                return game.write_fields(
                    &options,
                    Primitive::Float,
                    [("minecraft.options.gamma_setting", (gamma as f32).into())],
                );
            }
            let option = game.call_object(&options, "minecraft.options.gamma")?;
            let value = game
                .env
                .call_static_method(
                    jstr(c"java/lang/Double"),
                    jstr(c"valueOf"),
                    msig("(D)Ljava/lang/Double;").method_signature(),
                    &[gamma.into()],
                )
                .and_then(|value| value.l())
                .map_err(|error| map_local_jni_error(game.env, error))?;
            game.write_typed_fields(
                &option,
                JavaType::Object,
                [("minecraft.option_instance.value", (&value).into())],
            )
        })
    }

    /// Sends a chat message or a slash-prefixed command through the play connection.
    pub fn send_chat(&self, message: String) -> Result<Option<()>> {
        let (symbol, prefix_len) = chat_payload(&message)?;
        self.with_player(move |game, client, player| {
            if game.legacy() {
                // `sendChatMessage` sends chat and commands alike, cut by servers at 100 characters.
                if message.encode_utf16().count() > 100 {
                    return Err(BridgeError::invalid(
                        "message",
                        "must contain at most 100 UTF-16 units in this Minecraft version",
                    ));
                }
                let text = game
                    .env
                    .new_string(&message)
                    .map_err(|error| map_local_jni_error(game.env, error))?;
                game.call(
                    player,
                    "minecraft.local_player.send_chat_message",
                    &[JavaType::Object],
                    VOID,
                    &[JValue::Object(text.as_ref()).as_jni()],
                )?;
                return Ok(Some(()));
            }
            let connection = game.call_object(client, "minecraft.client.get_connection")?;
            if connection.is_null() {
                return Ok(None);
            }
            let text = game
                .env
                .new_string(&message[prefix_len..])
                .map_err(|error| map_local_jni_error(game.env, error))?;
            game.call(
                &connection,
                symbol,
                &[JavaType::Object],
                VOID,
                &[JValue::Object(text.as_ref()).as_jni()],
            )?;
            Ok(Some(()))
        })
        .map(Option::flatten)
    }
}

fn option_value<'local>(
    game: &mut Mapped<'_, 'local>,
    options: &JObject<'_>,
    symbol: &str,
) -> Result<JObject<'local>> {
    let option = game.call_object(options, symbol)?;
    game.call_object(&option, "minecraft.option_instance.get")
}

fn each_attribute(
    game: &mut Mapped<'_, '_>,
    player: &JObject<'_>,
    mut visit: impl FnMut(&mut Mapped<'_, '_>, &JObject<'_>, String) -> Result<()>,
) -> Result<()> {
    let map = game.call_object(player, "minecraft.living_entity.get_attributes")?;
    let map = game.field_object(&map, "minecraft.attribute_map.attributes")?;
    let values = game.external_object(&map, c"values", "()Ljava/util/Collection;")?;
    game.each(&values, 16, |game, entry| {
        let holder = game.call_object(entry, "minecraft.attribute_instance.get_attribute")?;
        let id = if game.legacy() {
            let id = game.call_object(
                &holder,
                "minecraft.attribute.get_attribute_unlocalized_name",
            )?;
            game.string(id)?
        } else {
            registered_name(game, &holder)?
        };
        visit(game, entry, id)
    })
}

fn registered_name(game: &mut Mapped<'_, '_>, holder: &JObject<'_>) -> Result<String> {
    let id = game.call_object(holder, "minecraft.holder.get_registered_name")?;
    game.string(id)
}

fn tick_timing(scale: f32) -> Result<(f32, f32)> {
    let ms = BASE_MS_PER_TICK / scale;
    // The slower of timer and level rate wins, so the timer alone slows the game; never
    // lowering the level rate means a leftover rate cannot keep it slow after release.
    let rate = BASE_TICK_RATE * scale.max(1.0);
    if scale <= 0.0 || !ms.is_finite() || !rate.is_finite() {
        return Err(BridgeError::invalid(
            "scale",
            "must produce a positive, finite tick interval and rate",
        ));
    }
    Ok((ms, rate))
}

fn chat_payload(message: &str) -> Result<(&'static str, usize)> {
    if message.is_empty()
        || message.encode_utf16().count() > 256
        // Vanilla servers disconnect the player for these characters (StringUtil.isAllowedChatCharacter).
        || message.chars().any(|c| c < ' ' || c == '\u{7f}' || c == '§')
    {
        return Err(BridgeError::invalid(
            "message",
            "must contain 1 to 256 UTF-16 units without control characters or §",
        ));
    }
    match message.strip_prefix('/') {
        Some("") => Err(BridgeError::invalid("message", "command must not be empty")),
        Some(_) => Ok(("minecraft.client_packet_listener.send_command", 1)),
        None => Ok(("minecraft.client_packet_listener.send_chat", 0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_scale_converts_to_matching_timer_and_level_rates() {
        assert_eq!(tick_timing(2.0).unwrap(), (25.0, 40.0));
        assert_eq!(tick_timing(0.5).unwrap(), (100.0, 20.0));
        for invalid in [
            0.0,
            -1.0,
            f32::NAN,
            f32::INFINITY,
            f32::MAX,
            f32::from_bits(1),
        ] {
            assert!(tick_timing(invalid).is_err());
        }
    }

    #[test]
    fn chat_routes_commands_and_checks_the_java_length_limit() {
        assert_eq!(
            chat_payload("/say hi").unwrap(),
            ("minecraft.client_packet_listener.send_command", 1)
        );
        assert_eq!(
            chat_payload("hi").unwrap(),
            ("minecraft.client_packet_listener.send_chat", 0)
        );
        assert!(chat_payload(&"😀".repeat(128)).is_ok());
        assert!(chat_payload(&"😀".repeat(129)).is_err());
        assert!(chat_payload("caf\u{e9} \u{85}").is_ok());
        for invalid in ["", "/", "hi\n", "\u{7f}", "§aHi", "/say §c"] {
            assert!(chat_payload(invalid).is_err());
        }
    }
}
