use crate::{
    BridgeError, Result, Session,
    runtime::{
        jni::mapped::Mapped,
        probe::{jstr, map_local_jni_error, msig},
    },
};
use jvm_link::jni::{
    objects::{JObject, JObjectArray, JValue},
    signature::{JavaType, Primitive, ReturnType},
};

/// Configurable keyboard and mouse bindings. Hotbar slots start at zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    Attack,
    Use,
    Forward,
    Back,
    Left,
    Right,
    Jump,
    Sneak,
    Sprint,
    Drop,
    SwapOffhand,
    Hotbar(u8),
}

const KEYS: [(Key, &str); 11] = [
    (Key::Attack, "minecraft.options.key_attack"),
    (Key::Use, "minecraft.options.key_use"),
    (Key::Forward, "minecraft.options.key_up"),
    (Key::Back, "minecraft.options.key_down"),
    (Key::Left, "minecraft.options.key_left"),
    (Key::Right, "minecraft.options.key_right"),
    (Key::Jump, "minecraft.options.key_jump"),
    (Key::Sneak, "minecraft.options.key_shift"),
    (Key::Sprint, "minecraft.options.key_sprint"),
    (Key::Drop, "minecraft.options.key_drop"),
    (Key::SwapOffhand, "minecraft.options.key_swap_offhand"),
];
pub(crate) const HOTBAR_SLOTS: u8 = 9;
const GLFW_KEY_RANGES: &[std::ops::RangeInclusive<i32>] = &[
    32..=32,
    39..=39,
    44..=57,
    59..=59,
    61..=61,
    65..=93,
    96..=96,
    161..=162,
    256..=269,
    280..=284,
    290..=314,
    320..=336,
    340..=348,
];

fn is_valid_glfw_key(code: i32) -> bool {
    GLFW_KEY_RANGES.iter().any(|range| range.contains(&code))
}

impl Session {
    /// Returns the logical state of all bindings this version has, including the nine hotbar
    /// slots (`Key::SwapOffhand` is left out before 1.9).
    pub fn input(&self) -> Result<Vec<(Key, bool)>> {
        self.with_game_thread(|env, members, client| {
            let mut game = Mapped { env, members };
            let options = game.field_object(client, "minecraft.client.options")?;
            KEYS.into_iter()
                .filter(|(_, symbol)| members.is_symbol_in_version(symbol))
                .map(|(key, _)| key)
                .chain((0..HOTBAR_SLOTS).map(Key::Hotbar))
                .map(|key| {
                    game.frame(12, |game| {
                        let binding = binding(game, &options, key)?;
                        Ok((
                            key,
                            // The field, not isDown(): Forge gates the method on the key conflict context.
                            game.field_bool(&binding, "minecraft.key_mapping.down")?,
                        ))
                    })
                })
                .collect()
        })
    }

    /// Reads the physical state of the currently bound input from GLFW.
    pub fn physical_key(&self, key: Key) -> Result<bool> {
        validate_key(key)?;
        self.with_game_thread(move |env, members, client| {
            let mut game = Mapped { env, members };
            let options = game.field_object(client, "minecraft.client.options")?;
            let binding = binding(&mut game, &options, key)?;
            if game.legacy() {
                return legacy_physical_key(&mut game, &binding);
            }
            let bound = game.field_object(&binding, "minecraft.key_mapping.key")?;
            let mut code = game.call_int(&bound, "minecraft.input_constants_key.get_value")?;
            if code < 0 {
                return Ok(false);
            }
            let kind = game.call_object(&bound, "minecraft.input_constants_key.get_type")?;
            let mouse = game.static_object("minecraft.input_constants_type.mouse")?;
            let is_mouse = game.same_object(&kind, &mouse)?;
            let glfw = members.class_by_runtime_name(game.env, "org/lwjgl/glfw/GLFW")?;
            if !is_mouse {
                let name = game.external_object(&kind, c"name", "()Ljava/lang/String;")?;
                if game.string(name)? == "SCANCODE" {
                    // GLFW polls key tokens, so translate a platform scancode back to its token.
                    let token = members.cached_scancode_key(code, || {
                        let get_scancode = game
                            .env
                            .get_static_method_id(
                                &glfw,
                                jstr(c"glfwGetKeyScancode"),
                                msig("(I)I").method_signature(),
                            )
                            .map_err(|error| map_local_jni_error(game.env, error))?;
                        for candidate in GLFW_KEY_RANGES.iter().flat_map(Clone::clone) {
                            let scancode = unsafe {
                                game.env.call_static_method_unchecked(
                                    &glfw,
                                    get_scancode,
                                    ReturnType::Primitive(Primitive::Int),
                                    &[JValue::Int(candidate).as_jni()],
                                )
                            }
                            .and_then(|value| value.i())
                            .map_err(|error| map_local_jni_error(game.env, error))?;
                            if scancode == code {
                                return Ok(Some(candidate));
                            }
                        }
                        Ok(None)
                    })?;
                    let Some(token) = token else { return Ok(false) };
                    code = token;
                }
            }
            if (is_mouse && code > 7) || (!is_mouse && !is_valid_glfw_key(code)) {
                return Ok(false);
            }
            let window = game.call_object(client, "minecraft.client.get_window")?;
            let handle = game.call_long(&window, "minecraft.window.get_window")?;
            if handle == 0 {
                return Ok(false);
            }
            let name = if is_mouse {
                c"glfwGetMouseButton"
            } else {
                c"glfwGetKey"
            };
            let state = game
                .env
                .call_static_method(
                    &glfw,
                    jstr(name),
                    msig("(JI)I").method_signature(),
                    &[handle.into(), code.into()],
                )
                .and_then(|value| value.i())
                .map_err(|error| map_local_jni_error(game.env, error))?;
            Ok(state == 1)
        })
    }

    /// Sets the logical state of a binding.
    pub fn set_key(&self, key: Key, down: bool) -> Result<()> {
        validate_key(key)?;
        self.with_game_thread(move |env, members, client| {
            set_key(&mut Mapped { env, members }, client, key, down)
        })
    }

    /// Queues one press for the game to consume.
    pub fn click_key(&self, key: Key) -> Result<()> {
        validate_key(key)?;
        self.with_game_thread(move |env, members, client| {
            let mut game = Mapped { env, members };
            let options = game.field_object(client, "minecraft.client.options")?;
            let binding = binding(&mut game, &options, key)?;
            let field = "minecraft.key_mapping.click_count";
            let count = game.field_int(&binding, field)?.saturating_add(1);
            game.write_fields(&binding, Primitive::Int, [(field, count.into())])
        })
    }
}

pub(crate) fn set_key(
    game: &mut Mapped<'_, '_>,
    client: &JObject<'_>,
    key: Key,
    down: bool,
) -> Result<()> {
    let options = game.field_object(client, "minecraft.client.options")?;
    let binding = binding(game, &options, key)?;
    if game.legacy() {
        // 1.7.10 to 1.8.9 have no toggle bindings: the state is the `pressed` field.
        return game.write_fields(
            &binding,
            Primitive::Boolean,
            [("minecraft.key_mapping.down", down.into())],
        );
    }
    game.set_key_down(&binding, down)
}

/// LWJGL 2: keyboard codes are positive, mouse buttons are stored as `button - 100`.
fn legacy_physical_key(game: &mut Mapped<'_, '_>, binding: &JObject<'_>) -> Result<bool> {
    let code = game.field_int(binding, "minecraft.key_mapping.key")?;
    let (class, method, code) = match code {
        1..=255 => (c"org/lwjgl/input/Keyboard", c"isKeyDown", code),
        -100..=-85 => (c"org/lwjgl/input/Mouse", c"isButtonDown", code + 100),
        _ => return Ok(false),
    };
    let class = game
        .members
        .class_by_runtime_name(game.env, class.to_str().expect("ASCII class name"))?;
    let down = game
        .env
        .call_static_method(
            &class,
            jstr(method),
            msig("(I)Z").method_signature(),
            &[code.into()],
        )
        .and_then(|value| value.z())
        .map_err(|error| map_local_jni_error(game.env, error));
    game.env.delete_local_ref(class);
    down
}

fn validate_key(key: Key) -> Result<()> {
    if matches!(key, Key::Hotbar(slot) if slot >= HOTBAR_SLOTS) {
        return Err(BridgeError::invalid("key", "hotbar slot must be in 0..=8"));
    }
    Ok(())
}

fn binding<'local>(
    game: &mut Mapped<'_, 'local>,
    options: &JObject<'_>,
    key: Key,
) -> Result<JObject<'local>> {
    if let Key::Hotbar(slot) = key {
        let hotbar = game.field_reference(
            options,
            "minecraft.options.key_hotbar_slots",
            JavaType::Array,
        )?;
        let hotbar = game
            .env
            .cast_local::<JObjectArray>(hotbar)
            .map_err(|error| map_local_jni_error(game.env, error))?;
        return hotbar
            .get_element(game.env, usize::from(slot))
            .map_err(|error| map_local_jni_error(game.env, error));
    }
    let (_, symbol) = KEYS
        .iter()
        .find(|(candidate, _)| *candidate == key)
        .expect("known binding");
    game.field_object(options, symbol)
}

#[cfg(test)]
mod tests {
    use super::is_valid_glfw_key;

    #[test]
    fn glfw_key_table_excludes_unassigned_codes() {
        for valid in [32, 39, 44, 57, 65, 87, 93, 96, 161, 256, 290, 320, 348] {
            assert!(is_valid_glfw_key(valid), "expected {valid} to be valid");
        }
        for invalid in [
            -1, 0, 31, 33, 38, 40, 58, 60, 64, 94, 97, 255, 270, 339, 349,
        ] {
            assert!(
                !is_valid_glfw_key(invalid),
                "expected {invalid} to be invalid"
            );
        }
    }
}
