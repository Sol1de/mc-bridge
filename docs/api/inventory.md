# Inventory & Menus

Inventory inspection, hotbar selection, synchronized menu clicks, screen classification, and item
dropping (`src/api/inventory.rs`).

---

## Types

### `InventorySnapshot`

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventorySnapshot {
    pub selected_hotbar_slot: u8,          // 0..=8
    pub main: [Option<ItemStackInfo>; 36], // 0..=8 = hotbar, 9..=35 = main bag
    pub armor: [Option<ItemStackInfo>; 4], // feet -> legs -> chest -> head
    pub offhand: Option<ItemStackInfo>,
}
```

### `MenuSnapshot`

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuSnapshot {
    pub container_id: i32,
    pub slots: Vec<Option<ItemStackInfo>>,
    pub carried: Option<ItemStackInfo>,
}
```

> **Slot numbering warning:** `MenuSnapshot.slots` uses **`player.containerMenu` slot indices**
> (the player inventory menu when no chest/container is open, or the open container's menu). These
> indices match `Session::click_slot` and are **not** the same as `InventorySnapshot.main` indices.

### `ClickAction`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClickAction {
    Pickup,
    QuickMove,
    Swap,
    Throw,
}
```

### `ScreenKind`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenKind {
    None,
    Chat,
    Inventory, // Survival or Creative inventory screen
    Container, // Any other AbstractContainerScreen (chests, furnaces, etc.)
    Other,     // Title screen, pause menu, options, sign editor, etc.
}
```

---

## Operations

### `Session::inventory`

```rust
pub fn inventory(&self) -> Result<Option<InventorySnapshot>>
```

Reads `Inventory.getItem(0..36)` for `main`, `Inventory.selected` for the hotbar index, and the
player's equipment slots for `armor` and `offhand`. Works identically whether a container screen is
open or closed.

- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `player.get_inventory`, `inventory.get_item`, `inventory.selected`,
  `living_entity.get_item_by_slot`, `equipment_slot.*`, `item_stack.*`, `item.get_description_id`,
  `item_enchantments.entry_set`, `holder.get_registered_name`

---

### `Session::select_hotbar_slot`

```rust
pub fn select_hotbar_slot(&self, slot: u8) -> Result<Option<()>>
```

Selects a hotbar slot (`0..=8`), equivalent to scrolling the hotbar. Minecraft synchronizes the
selection change to the server on its next tick.

- **Validation:** `slot > 8` → `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `player.get_inventory`, `inventory.selected`

---

### `Session::menu`

```rust
pub fn menu(&self) -> Result<Option<MenuSnapshot>>
```

Snapshots `player.containerMenu`: its `containerId`, every slot in menu order, and the cursor's
`carried` item stack.

- **Out of world:** Returns `Ok(None)` (also `Ok(None)` if `player.containerMenu` is null).
- **Symbols:** `player.container_menu`, `abstract_container_menu.*`, `slot.get_item`, item readers

---

### `Session::click_slot`

```rust
pub fn click_slot(
    &self,
    slot: i32,
    button: u8,
    action: ClickAction,
) -> Result<Option<()>>
```

Clicks `slot` of `player.containerMenu` via `MultiPlayerGameMode.handleInventoryMouseClick`,
keeping client and server inventory state synchronized.

**Argument validation:**

| Argument | Valid values | Invalid error |
| --- | --- | --- |
| `slot` | `0 <= slot < containerMenu.slots.size()` | `InvalidArgument` |
| `button` with `Pickup`, `QuickMove`, `Throw` | `0` or `1` (left / right click, or single / full stack throw) | `InvalidArgument` |
| `button` with `Swap` | `0..=8` (hotbar slots) or `40` (offhand) | `InvalidArgument` |

- **Out of world:** Returns `Ok(None)` (also `Ok(None)` if `player.containerMenu` or
  `client.gameMode` is null).
- **Symbols:** `player.container_menu`, `abstract_container_menu.container_id`,
  `abstract_container_menu.slots`, `client.game_mode`,
  `multi_player_game_mode.handle_inventory_mouse_click`, `click_type.*`

---

### `Session::screen`

```rust
pub fn screen(&self) -> Result<ScreenKind>
```

Classifies `Minecraft.screen` into `ScreenKind`. Checks `InventoryScreen` and
`CreativeModeInventoryScreen` before `AbstractContainerScreen` (since inventory screens extend
`AbstractContainerScreen`).

- **Out of world:** Works on any screen. Returns `ScreenKind::Other` on the title screen, and
  `ScreenKind::None` only when no screen is open.
- **Symbols:** `client.screen`, `chat_screen`, `inventory_screen`,
  `creative_mode_inventory_screen`, `abstract_container_screen`

---

### `Session::drop`

```rust
pub fn drop(&self, entire_stack: bool) -> Result<Option<()>>
```

Drops one item (`false`) or the entire selected hotbar stack (`true`) via `LocalPlayer.drop(bool)`.

- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `local_player.drop`
