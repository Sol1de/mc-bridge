use crate::{
    BlockPos, BridgeError, Direction, Hit, Result, Session,
    runtime::{
        jni::mapped::Mapped,
        probe::map_local_jni_error,
        world_cache::{is_removed, new_block_pos, new_vec3},
    },
};
use jvm_link::jni::{
    objects::{JObject, JValue},
    signature::{JavaType, Primitive, ReturnType},
};

/// The main or off hand used for an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hand {
    Main,
    Off,
}

const OBJECT: JavaType = JavaType::Object;
const INT: JavaType = JavaType::Primitive(Primitive::Int);
const BOOLEAN: JavaType = JavaType::Primitive(Primitive::Boolean);
const VOID: ReturnType = ReturnType::Primitive(Primitive::Void);

impl Session {
    /// Attacks the current entity with this ID and then swings the main hand.
    pub fn attack(&self, entity_id: i32) -> Result<Option<()>> {
        self.with_controller(move |game, mode, level, player| {
            let target = entity(game, level, entity_id)?;
            game.call(
                mode,
                "minecraft.multi_player_game_mode.attack",
                &[OBJECT; 2],
                VOID,
                &[player.into(), (&target).into()].map(|value: JValue| value.as_jni()),
            )?;
            swing(game, player, Hand::Main)
        })
    }

    /// Uses the item held in the selected hand.
    pub fn use_item(&self, hand: Hand) -> Result<Option<()>> {
        self.with_controller(move |game, mode, level, player| {
            if game.legacy() {
                main_hand_only(hand)?;
                let held =
                    game.call_object(player, "minecraft.living_entity.get_main_hand_item")?;
                // `sendUseItem` dereferences the stack; an empty hand has nothing to use.
                if held.is_null() {
                    return Ok(());
                }
                game.call(
                    mode,
                    "minecraft.multi_player_game_mode.use_item",
                    &[OBJECT; 3],
                    ReturnType::Primitive(Primitive::Boolean),
                    &[player.into(), level.into(), (&held).into()]
                        .map(|value: JValue| value.as_jni()),
                )?;
                return Ok(());
            }
            let hand = hand_object(game, hand)?;
            game.call(
                mode,
                "minecraft.multi_player_game_mode.use_item",
                &[OBJECT; 2],
                ReturnType::Object,
                &[player.into(), (&hand).into()].map(|value: JValue| value.as_jni()),
            )?;
            Ok(())
        })
    }

    /// Uses the item in hand on a block hit.
    pub fn use_on(&self, hand: Hand, hit: Hit) -> Result<Option<()>> {
        let Hit::Block {
            pos,
            face,
            location,
            inside,
        } = hit
        else {
            return Err(BridgeError::invalid("hit", "expected a block hit"));
        };
        if ![location.x, location.y, location.z]
            .into_iter()
            .all(f64::is_finite)
        {
            return Err(BridgeError::invalid(
                "hit",
                "location coordinates must be finite",
            ));
        }
        self.with_controller(move |game, mode, level, player| {
            let pos = new_block_pos(game, pos)?;
            let face = direction(game, face)?;
            let location = new_vec3(game, location)?;
            if game.legacy() {
                // 1.8 to 1.8.9 `onPlayerRightClick(player, world, held, pos, side, hitVec)`.
                main_hand_only(hand)?;
                let held =
                    game.call_object(player, "minecraft.living_entity.get_main_hand_item")?;
                game.call(
                    mode,
                    "minecraft.multi_player_game_mode.use_item_on",
                    &[OBJECT; 6],
                    ReturnType::Primitive(Primitive::Boolean),
                    &[
                        player.into(),
                        level.into(),
                        (&held).into(),
                        (&pos).into(),
                        (&face).into(),
                        (&location).into(),
                    ]
                    .map(|value: JValue| value.as_jni()),
                )?;
                return Ok(());
            }
            let hit = game.construct(
                "minecraft.block_hit_result.new",
                &[OBJECT, OBJECT, OBJECT, BOOLEAN],
                &[
                    (&location).into(),
                    (&face).into(),
                    (&pos).into(),
                    inside.into(),
                ]
                .map(|value: JValue| value.as_jni()),
            )?;
            let hand = hand_object(game, hand)?;
            game.call(
                mode,
                "minecraft.multi_player_game_mode.use_item_on",
                &[OBJECT; 3],
                ReturnType::Object,
                &[player.into(), (&hand).into(), (&hit).into()].map(|value: JValue| value.as_jni()),
            )?;
            Ok(())
        })
    }

    /// Releases the item the local player is using.
    pub fn release_use(&self) -> Result<Option<()>> {
        self.with_controller(|game, mode, _, player| {
            game.call(
                mode,
                "minecraft.multi_player_game_mode.release_using_item",
                &[OBJECT],
                VOID,
                &[JValue::Object(player).as_jni()],
            )?;
            Ok(())
        })
    }

    /// Interacts with the current entity with this ID.
    pub fn interact(&self, entity_id: i32, hand: Hand) -> Result<Option<()>> {
        self.with_controller(move |game, mode, level, player| {
            let target = entity(game, level, entity_id)?;
            if game.legacy() {
                main_hand_only(hand)?;
                game.call(
                    mode,
                    "minecraft.multi_player_game_mode.interact",
                    &[OBJECT; 2],
                    ReturnType::Primitive(Primitive::Boolean),
                    &[player.into(), (&target).into()].map(|value: JValue| value.as_jni()),
                )?;
                return Ok(());
            }
            let hand = hand_object(game, hand)?;
            game.call(
                mode,
                "minecraft.multi_player_game_mode.interact",
                &[OBJECT; 3],
                ReturnType::Object,
                &[player.into(), (&target).into(), (&hand).into()]
                    .map(|value: JValue| value.as_jni()),
            )?;
            Ok(())
        })
    }

    /// Starts breaking the block on the selected face.
    pub fn start_destroy(&self, pos: BlockPos, face: Direction) -> Result<Option<()>> {
        self.destroy_block(
            pos,
            face,
            "minecraft.multi_player_game_mode.start_destroy_block",
        )
    }

    /// Continues breaking the block on the selected face.
    pub fn continue_destroy(&self, pos: BlockPos, face: Direction) -> Result<Option<()>> {
        self.destroy_block(
            pos,
            face,
            "minecraft.multi_player_game_mode.continue_destroy_block",
        )
    }

    fn destroy_block(
        &self,
        pos: BlockPos,
        face: Direction,
        symbol: &'static str,
    ) -> Result<Option<()>> {
        self.with_controller(move |game, mode, _, player| {
            let pos = new_block_pos(game, pos)?;
            let face = direction(game, face)?;
            let accepted = game
                .call(
                    mode,
                    symbol,
                    &[OBJECT; 2],
                    ReturnType::Primitive(Primitive::Boolean),
                    &[(&pos).into(), (&face).into()].map(|value: JValue| value.as_jni()),
                )?
                .z()
                .map_err(|error| map_local_jni_error(game.env, error))?;
            if accepted {
                swing(game, player, Hand::Main)?;
            }
            Ok(())
        })
    }

    /// Stops the current block-breaking action.
    pub fn stop_destroy(&self) -> Result<Option<()>> {
        self.with_controller(|game, mode, _, _| {
            game.call(
                mode,
                "minecraft.multi_player_game_mode.stop_destroy_block",
                &[],
                VOID,
                &[],
            )?;
            Ok(())
        })
    }

    /// Returns the current progress, or zero when no block is being broken.
    pub fn destroy_progress(&self) -> Result<Option<f32>> {
        self.with_controller(|game, mode, _, _| {
            let destroying = if game.legacy() {
                game.field_bool(mode, "minecraft.multi_player_game_mode.is_hitting_block")?
            } else {
                game.call_bool(mode, "minecraft.multi_player_game_mode.is_destroying")?
            };
            if destroying {
                game.field_float(mode, "minecraft.multi_player_game_mode.destroy_progress")
            } else {
                Ok(0.0)
            }
        })
    }

    /// Swings the selected hand.
    pub fn swing(&self, hand: Hand) -> Result<Option<()>> {
        self.with_player(move |game, _, player| swing(game, player, hand))
    }

    fn with_controller<T: Send + 'static>(
        &self,
        operation: impl for<'local> FnOnce(
            &mut Mapped<'_, 'local>,
            &JObject<'local>,
            &JObject<'local>,
            &JObject<'local>,
        ) -> Result<T>
        + Send
        + 'static,
    ) -> Result<Option<T>> {
        self.with_world(move |game, client, level, player, _| {
            let mode = game.field_object(client, "minecraft.client.game_mode")?;
            if mode.is_null() {
                return Ok(None);
            }
            operation(game, &mode, level, player).map(Some)
        })
        .map(Option::flatten)
    }
}

fn entity<'local>(
    game: &mut Mapped<'_, 'local>,
    level: &JObject<'_>,
    id: i32,
) -> Result<JObject<'local>> {
    let target = game.call_object_args(
        level,
        "minecraft.client_level.get_entity",
        &[INT],
        &[id.into()],
    )?;
    if target.is_null() || is_removed(game, &target)? {
        return Err(BridgeError::invalid("entity_id", "unknown entity"));
    }
    Ok(target)
}

fn direction<'local>(game: &mut Mapped<'_, 'local>, face: Direction) -> Result<JObject<'local>> {
    game.call_static(
        "minecraft.direction.from_3d_data_value",
        &[INT],
        ReturnType::Object,
        &[JValue::Int(face as i32).as_jni()],
    )?
    .l()
    .map_err(|error| map_local_jni_error(game.env, error))
}

fn hand_object<'local>(game: &mut Mapped<'_, 'local>, hand: Hand) -> Result<JObject<'local>> {
    game.static_object(match hand {
        Hand::Main => "minecraft.interaction_hand.main_hand",
        Hand::Off => "minecraft.interaction_hand.off_hand",
    })
}

/// 1.7.10 to 1.8.9 have no offhand.
fn main_hand_only(hand: Hand) -> Result<()> {
    match hand {
        Hand::Main => Ok(()),
        Hand::Off => Err(BridgeError::invalid(
            "hand",
            "this Minecraft version has no offhand",
        )),
    }
}

fn swing(game: &mut Mapped<'_, '_>, player: &JObject<'_>, hand: Hand) -> Result<()> {
    let symbol = "minecraft.living_entity.swing";
    if game.legacy() {
        main_hand_only(hand)?;
        game.call(player, symbol, &[], VOID, &[])?;
        return Ok(());
    }
    let hand = hand_object(game, hand)?;
    game.call(
        player,
        symbol,
        &[OBJECT],
        VOID,
        &[JValue::Object(&hand).as_jni()],
    )?;
    Ok(())
}
