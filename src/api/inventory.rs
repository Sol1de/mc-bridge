use crate::{
    BridgeError, ItemStackInfo, Result, Session,
    api::player::{read_equipment_slot, read_item},
    runtime::{jni::mapped::Mapped, probe::map_local_jni_error},
};
use jvm_link::jni::{
    objects::{JObject, JValue},
    signature::{JavaType, Primitive, ReturnType},
};

/// Snapshot of the local player's inventory, independent of any open screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventorySnapshot {
    pub selected_hotbar_slot: u8,
    /// Main inventory slots (`0..=8` is the hotbar).
    pub main: [Option<ItemStackInfo>; 36],
    /// Armor slots in order from feet to head.
    pub armor: [Option<ItemStackInfo>; 4],
    pub offhand: Option<ItemStackInfo>,
}

/// Snapshot of `player.containerMenu` using the open menu's slot indices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuSnapshot {
    pub container_id: i32,
    pub slots: Vec<Option<ItemStackInfo>>,
    pub carried: Option<ItemStackInfo>,
}

/// Click mode passed to the game's inventory click handler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickAction {
    Pickup,
    QuickMove,
    Swap,
    Throw,
}

impl ClickAction {
    fn symbol(self) -> &'static str {
        match self {
            Self::Pickup => "minecraft.click_type.pickup",
            Self::QuickMove => "minecraft.click_type.quick_move",
            Self::Swap => "minecraft.click_type.swap",
            Self::Throw => "minecraft.click_type.throw",
        }
    }
}

/// Kind of the currently open Minecraft screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenKind {
    None,
    Chat,
    Inventory,
    Container,
    Other,
}

impl Session {
    /// Reads the local player's main inventory, armor and offhand, independent of any open screen.
    pub fn inventory(&self) -> Result<Option<InventorySnapshot>> {
        self.with_world(|game, _, _, player, _| read_inventory(game, player))
    }

    /// Selects a hotbar slot (`0..=8`); the game synchronizes the selection on its next tick.
    pub fn select_hotbar_slot(&self, slot: u8) -> Result<Option<()>> {
        validate_hotbar_slot(slot)?;
        self.with_world(move |game, _, _, player, _| {
            let inventory = player_inventory(game, player)?;
            game.write_fields(
                &inventory,
                Primitive::Int,
                [("minecraft.inventory.selected", i32::from(slot).into())],
            )
        })
    }

    /// Reads `player.containerMenu` in menu slot order, together with the carried stack.
    pub fn menu(&self) -> Result<Option<MenuSnapshot>> {
        self.with_world(|game, _, _, player, _| read_menu(game, player))
            .map(Option::flatten)
    }

    /// Clicks a slot of `player.containerMenu` through the game's synchronized click handler.
    pub fn click_slot(&self, slot: i32, button: u8, action: ClickAction) -> Result<Option<()>> {
        validate_click_slot_args(slot, button, action)?;
        self.with_world(move |game, client, _, player, _| {
            let menu = game.field_object(player, "minecraft.player.container_menu")?;
            if menu.is_null() {
                return Ok(None);
            }
            let slots = game.field_object(&menu, "minecraft.abstract_container_menu.slots")?;
            let slot_count = game
                .external(&slots, c"size", "()I")?
                .i()
                .map_err(|error| map_local_jni_error(game.env, error))?;
            if slot >= slot_count {
                return Err(BridgeError::invalid(
                    "slot",
                    "slot index is outside the open menu",
                ));
            }
            let game_mode = game.field_object(client, "minecraft.client.game_mode")?;
            if game_mode.is_null() {
                return Ok(None);
            }
            let container_id =
                game.field_int(&menu, "minecraft.abstract_container_menu.container_id")?;
            let symbol = "minecraft.multi_player_game_mode.handle_inventory_mouse_click";
            if game.legacy() {
                // `windowClick(windowId, slot, button, mode, player)` returns the clicked stack.
                if action == ClickAction::Swap && button == 40 {
                    return Err(BridgeError::invalid(
                        "button",
                        "this Minecraft version has no offhand",
                    ));
                }
                let mode = match action {
                    ClickAction::Pickup => 0,
                    ClickAction::QuickMove => 1,
                    ClickAction::Swap => 2,
                    ClickAction::Throw => 4,
                };
                let stack = game.call_object_args(
                    &game_mode,
                    symbol,
                    &[INT, INT, INT, INT, JavaType::Object],
                    &[
                        JValue::Int(container_id),
                        JValue::Int(slot),
                        JValue::Int(i32::from(button)),
                        JValue::Int(mode),
                        JValue::from(player),
                    ],
                )?;
                game.env.delete_local_ref(stack);
                return Ok(Some(()));
            }
            let click_type = game.static_object(action.symbol())?;
            game.call(
                &game_mode,
                symbol,
                &[INT, INT, INT, JavaType::Object, JavaType::Object],
                VOID,
                &[
                    JValue::Int(container_id).as_jni(),
                    JValue::Int(slot).as_jni(),
                    JValue::Int(i32::from(button)).as_jni(),
                    JValue::from(&click_type).as_jni(),
                    JValue::from(player).as_jni(),
                ],
            )?;
            Ok(Some(()))
        })
        .map(Option::flatten)
    }

    /// Returns the kind of the currently open screen (works outside a world, e.g. title screen).
    pub fn screen(&self) -> Result<ScreenKind> {
        self.with_game_thread(|env, members, client| {
            let mut game = Mapped { env, members };
            let screen = game.field_object(client, "minecraft.client.screen")?;
            if screen.is_null() {
                return Ok(ScreenKind::None);
            }
            if game.is_instance(&screen, "minecraft.chat_screen")? {
                return Ok(ScreenKind::Chat);
            }
            // Inventory screens inherit from AbstractContainerScreen, so check them first.
            if game.is_instance(&screen, "minecraft.inventory_screen")?
                || game.is_instance(&screen, "minecraft.creative_mode_inventory_screen")?
            {
                return Ok(ScreenKind::Inventory);
            }
            if game.is_instance(&screen, "minecraft.abstract_container_screen")? {
                return Ok(ScreenKind::Container);
            }
            Ok(ScreenKind::Other)
        })
    }

    /// Drops the selected hotbar item (or entire stack) through `LocalPlayer.drop`.
    pub fn drop(&self, entire_stack: bool) -> Result<Option<()>> {
        self.with_world(move |game, _, _, player, _| {
            if game.legacy() {
                let item = game.call_object_args(
                    player,
                    "minecraft.local_player.drop_one_item",
                    &[JavaType::Primitive(Primitive::Boolean)],
                    &[JValue::from(entire_stack)],
                )?;
                game.env.delete_local_ref(item);
                return Ok(());
            }
            game.call(
                player,
                "minecraft.local_player.drop",
                &[JavaType::Primitive(Primitive::Boolean)],
                ReturnType::Primitive(Primitive::Boolean),
                &[JValue::from(entire_stack).as_jni()],
            )?;
            Ok(())
        })
    }
}

const INT: JavaType = JavaType::Primitive(Primitive::Int);
const VOID: ReturnType = ReturnType::Primitive(Primitive::Void);

fn validate_hotbar_slot(slot: u8) -> Result<()> {
    if slot >= crate::api::input::HOTBAR_SLOTS {
        return Err(BridgeError::invalid(
            "slot",
            "hotbar slot must be between 0 and 8",
        ));
    }
    Ok(())
}

fn validate_click_slot_args(slot: i32, button: u8, action: ClickAction) -> Result<()> {
    if slot < 0 {
        return Err(BridgeError::invalid(
            "slot",
            "slot index must be non-negative",
        ));
    }
    let valid_button = match action {
        ClickAction::Pickup | ClickAction::QuickMove | ClickAction::Throw => button <= 1,
        ClickAction::Swap => button <= 8 || button == 40,
    };
    if !valid_button {
        return Err(BridgeError::invalid(
            "button",
            match action {
                ClickAction::Swap => "swap button must be 0..=8 or 40 (offhand)",
                _ => "button must be 0 or 1 for this click action",
            },
        ));
    }
    Ok(())
}

/// `Player.getInventory`; the `inventory` field in 1.7.10 to 1.8.9.
fn player_inventory<'local>(
    game: &mut Mapped<'_, 'local>,
    player: &JObject<'_>,
) -> Result<JObject<'local>> {
    if game.legacy() {
        game.field_object(player, "minecraft.player.inventory")
    } else {
        game.call_object(player, "minecraft.player.get_inventory")
    }
}

fn read_inventory(game: &mut Mapped<'_, '_>, player: &JObject<'_>) -> Result<InventorySnapshot> {
    let inventory = player_inventory(game, player)?;
    let selected = game.field_int(&inventory, "minecraft.inventory.selected")?;
    let selected_hotbar_slot = u8::try_from(selected)
        .ok()
        .filter(|&slot| slot <= 8)
        .ok_or_else(|| BridgeError::Jvm {
            message: format!("selected hotbar slot out of range: {selected}"),
        })?;
    let mut main = std::array::from_fn(|_| None);
    for (index, slot) in main.iter_mut().enumerate() {
        *slot = game.frame(32, |game| {
            let stack = game.call_object_args(
                &inventory,
                "minecraft.inventory.get_item",
                &[INT],
                &[JValue::Int(index as i32)],
            )?;
            read_item(game, &stack)
        })?;
    }
    let armor = [
        read_equipment_slot(game, player, "minecraft.equipment_slot.feet")?,
        read_equipment_slot(game, player, "minecraft.equipment_slot.legs")?,
        read_equipment_slot(game, player, "minecraft.equipment_slot.chest")?,
        read_equipment_slot(game, player, "minecraft.equipment_slot.head")?,
    ];
    let offhand = read_equipment_slot(game, player, "minecraft.equipment_slot.offhand")?;
    Ok(InventorySnapshot {
        selected_hotbar_slot,
        main,
        armor,
        offhand,
    })
}

fn read_menu(game: &mut Mapped<'_, '_>, player: &JObject<'_>) -> Result<Option<MenuSnapshot>> {
    let menu = game.field_object(player, "minecraft.player.container_menu")?;
    if menu.is_null() {
        return Ok(None);
    }
    let container_id = game.field_int(&menu, "minecraft.abstract_container_menu.container_id")?;
    let slot_list = game.field_object(&menu, "minecraft.abstract_container_menu.slots")?;
    let mut slots = Vec::new();
    game.each(&slot_list, 32, |game, slot| {
        let stack = game.call_object(slot, "minecraft.slot.get_item")?;
        slots.push(read_item(game, &stack)?);
        Ok(())
    })?;
    let carried = game.frame(32, |game| {
        // 1.7.10 to 1.8.9 carry the stack in the player inventory.
        let stack = if game.legacy() {
            let inventory = player_inventory(game, player)?;
            game.call_object(&inventory, "minecraft.inventory.get_item_stack")?
        } else {
            game.call_object(&menu, "minecraft.abstract_container_menu.get_carried")?
        };
        read_item(game, &stack)
    })?;
    Ok(Some(MenuSnapshot {
        container_id,
        slots,
        carried,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotbar_slot_bounds() {
        for slot in 0..=8 {
            assert!(validate_hotbar_slot(slot).is_ok());
        }
        assert!(matches!(
            validate_hotbar_slot(9),
            Err(BridgeError::InvalidArgument {
                argument: "slot",
                ..
            })
        ));
        assert!(matches!(
            validate_hotbar_slot(u8::MAX),
            Err(BridgeError::InvalidArgument {
                argument: "slot",
                ..
            })
        ));
    }

    #[test]
    fn click_slot_argument_validation() {
        assert!(matches!(
            validate_click_slot_args(-1, 0, ClickAction::Pickup),
            Err(BridgeError::InvalidArgument {
                argument: "slot",
                ..
            })
        ));
        assert!(matches!(
            validate_click_slot_args(-999, 0, ClickAction::Pickup),
            Err(BridgeError::InvalidArgument {
                argument: "slot",
                ..
            })
        ));
        for action in [
            ClickAction::Pickup,
            ClickAction::QuickMove,
            ClickAction::Throw,
        ] {
            assert!(validate_click_slot_args(0, 0, action).is_ok());
            assert!(validate_click_slot_args(0, 1, action).is_ok());
            assert!(matches!(
                validate_click_slot_args(0, 2, action),
                Err(BridgeError::InvalidArgument {
                    argument: "button",
                    ..
                })
            ));
        }
        for button in 0..=8 {
            assert!(validate_click_slot_args(0, button, ClickAction::Swap).is_ok());
        }
        assert!(validate_click_slot_args(0, 40, ClickAction::Swap).is_ok());
        for button in [9, 39, 41, 255] {
            assert!(matches!(
                validate_click_slot_args(0, button, ClickAction::Swap),
                Err(BridgeError::InvalidArgument {
                    argument: "button",
                    ..
                })
            ));
        }
    }
}
