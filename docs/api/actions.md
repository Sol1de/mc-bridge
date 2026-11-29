# Combat, Item Use & Block Breaking

Gameplay actions executed through `MultiPlayerGameMode` and `LivingEntity.swing`
(`src/api/actions.rs`), following Minecraft's own mouse-input code paths. All operations run on the
game thread and return `Ok(None)` outside a world (or if `client.gameMode` is null).

---

## Types

### `Hand`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hand {
    Main,
    Off,
}
```

---

## Operations

### `Session::attack`

```rust
pub fn attack(&self, entity_id: i32) -> Result<Option<()>>
```

Attacks the tracked entity with numeric ID `entity_id` via `MultiPlayerGameMode.attack`, then
swings the main hand (vanilla attack order).

- **Validation:** Unknown or removed `entity_id` → `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `client.game_mode`, `client_level.get_entity`, `entity.is_removed`,
  `multi_player_game_mode.attack`, `living_entity.swing`, `interaction_hand.main_hand`

---

### `Session::use_item`

```rust
pub fn use_item(&self, hand: Hand) -> Result<Option<()>>
```

Uses the item held in `hand` (e.g., eating, drawing a bow, drinking a potion, throwing an ender
pearl).

- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `client.game_mode`, `multi_player_game_mode.use_item`, `interaction_hand.*`,
  `interaction_result`

---

### `Session::use_on`

```rust
pub fn use_on(&self, hand: Hand, hit: Hit) -> Result<Option<()>>
```

Uses the item in `hand` against a block hit (e.g., placing a block, opening a chest, pressing a
button).

- **Validation:** `hit` must be `Hit::Block { .. }` with finite `location` coordinates; otherwise
  returns `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `client.game_mode`, `multi_player_game_mode.use_item_on`, `block_hit_result.new`,
  `block_pos.new`, `vec3.new`, `direction.from_3d_data_value`, `interaction_hand.*`

---

### `Session::release_use`

```rust
pub fn release_use(&self) -> Result<Option<()>>
```

Releases the item currently being used (e.g., fires a drawn bow or stops blocking with a shield).

- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `client.game_mode`, `multi_player_game_mode.release_using_item`

---

### `Session::interact`

```rust
pub fn interact(&self, entity_id: i32, hand: Hand) -> Result<Option<()>>
```

Interacts with the entity identified by `entity_id` using `hand` (e.g., trading with a villager or
mounting a horse).

- **Validation:** Unknown or removed `entity_id` → `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `client.game_mode`, `client_level.get_entity`, `entity.is_removed`,
  `multi_player_game_mode.interact`, `interaction_hand.*`

---

### `Session::start_destroy`, `continue_destroy`, `stop_destroy`

```rust
pub fn start_destroy(&self, pos: BlockPos, face: Direction) -> Result<Option<()>>
pub fn continue_destroy(&self, pos: BlockPos, face: Direction) -> Result<Option<()>>
pub fn stop_destroy(&self) -> Result<Option<()>>
```

Starts, continues, or stops breaking a block on `face`, matching a held attack button. When
`startDestroyBlock` or `continueDestroyBlock` returns `true`, `mc-bridge` automatically swings the
main hand to match vanilla client behavior.

- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `client.game_mode`, `multi_player_game_mode.start_destroy_block`,
  `multi_player_game_mode.continue_destroy_block`, `multi_player_game_mode.stop_destroy_block`,
  `block_pos.new`, `direction.from_3d_data_value`, `living_entity.swing`,
  `interaction_hand.main_hand`

---

### `Session::destroy_progress`

```rust
pub fn destroy_progress(&self) -> Result<Option<f32>>
```

Reads the current block-breaking progress (`0.0..=1.0`). Returns `Ok(Some(0.0))` when
`MultiPlayerGameMode.isDestroying()` is `false`.

- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `client.game_mode`, `multi_player_game_mode.is_destroying`,
  `multi_player_game_mode.destroy_progress`

---

### `Session::swing`

```rust
pub fn swing(&self, hand: Hand) -> Result<Option<()>>
```

Triggers the arm-swing animation and sends the swing packet for `hand`.

- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `living_entity.swing`, `interaction_hand.*`
