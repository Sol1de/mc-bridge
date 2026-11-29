# Local Player

Reads and writes for the local `LocalPlayer` instance (`src/api/player.rs`). All operations in this
domain run on the game thread and return `Result<Option<_>>` (yielding `Ok(None)` outside a world).

---

## Types

### `PlayerSnapshot`

```rust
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
```

| Field | Units & notes |
| --- | --- |
| `entity` | Full [`EntitySnapshot`](../core/types.md#entitysnapshot) for the local player (including its `EntityHandle`) |
| `fall_distance` | Blocks (`f32` in 1.21 and `f64` in 1.21.11, normalized to `f64`) |
| `food` | Hunger level in `0..=20` |
| `attack_strength` | Melee attack recharge scale in `[0.0, 1.0]`, sampled at partial tick `0.0` |

---

## Operations

### `Session::player`

```rust
pub fn player(&self) -> Result<Option<PlayerSnapshot>>
```

Reads a single consistent snapshot of the local player's state.

- **Out of world:** Returns `Ok(None)` (also returns `Ok(None)` if `client.gameMode` is null).
- **Symbols:** entity readers (see [`entities()`](world.md#sessionentities)), `client.game_mode`,
  `player.get_food_data`, `food_data.*`, `living_entity.get_max_health`,
  `living_entity.is_using_item`, `living_entity.get_use_item_remaining_ticks`,
  `multi_player_game_mode.get_player_mode`, `game_type.*`, `player.get_abilities`, `abilities.*`,
  `player.get_attack_strength_scale`, `entity.fall_distance` (versioned type)

---

### `Session::set_rotation`

```rust
pub fn set_rotation(&self, rotation: Rotation) -> Result<Option<()>>
```

Writes `yRot`, `xRot`, `yRotO`, and `xRotO` directly so the camera snaps to the target rotation
without frame interpolation.

- **Validation:** Non-finite `yaw`/`pitch` or `pitch` outside `[-90.0, 90.0]` →
  `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `entity.y_rot`, `entity.x_rot`, `entity.y_rot_o`, `entity.x_rot_o`

---

### `Session::turn`

```rust
pub fn turn(&self, dyaw: f64, dpitch: f64) -> Result<Option<()>>
```

Applies mouse deltas through `MouseHandler.turnPlayer(0.05)` using the game's configured mouse
sensitivity, inversion, smooth-camera step, and `±90°` pitch clamping.

Existing queued mouse movement in `accumulatedDX` / `accumulatedDY` is saved before the call and
restored afterwards so real user mouse input for the next frame is preserved.

- **Validation:** Non-finite `dyaw` or `dpitch` → `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `client.mouse_handler`, `mouse_handler.accumulated_dx`,
  `mouse_handler.accumulated_dy`, `mouse_handler.turn_player`

---

### `Session::set_velocity`

```rust
pub fn set_velocity(&self, velocity: Vec3) -> Result<Option<()>>
```

Sets the local player's delta movement (blocks per tick) for the next movement step.

> **Timing note:** Calling `set_velocity` from `subscribe_ticks` does **not** undo knockback that
> was already integrated during that tick's movement. Intercept incoming knockback with the
> `PacketKind::EntityMotion` [packet hook](packets.md) instead.

- **Validation:** Non-finite `x`, `y`, or `z` → `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `entity.set_delta_movement`

---

### `Session::set_position`

```rust
pub fn set_position(&self, position: Vec3) -> Result<Option<()>>
```

Sets the local player's client-side position (`Entity.setPos`). The server remains authoritative
and may correct large or invalid moves.

- **Validation:** Non-finite `x`, `y`, or `z` → `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `entity.set_pos`

---

### `Session::set_on_ground`

```rust
pub fn set_on_ground(&self, on_ground: bool) -> Result<Option<()>>
```

Sets the client-side `onGround` flag, sent with the next outgoing movement packet (subject to
server validation).

- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `entity.set_on_ground`

---

### `Session::set_sprinting`

```rust
pub fn set_sprinting(&self, sprinting: bool) -> Result<Option<()>>
```

Starts or stops sprinting through `LocalPlayer.setSprinting(bool)` so Minecraft updates sprint
state and notifies the server.

- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `local_player.set_sprinting`

---

### `Session::set_sneaking`

```rust
pub fn set_sneaking(&self, sneaking: bool) -> Result<Option<()>>
```

Holds or releases the logical `Key::Sneak` binding (see [api/input.md](input.md)) so Minecraft's
input pipeline drives sneaking and its network packets cleanly.

- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `client.options`, `options.key_shift`, `key_mapping.set_down`

---

### `Session::respawn`

```rust
pub fn respawn(&self) -> Result<Option<()>>
```

Requests a player respawn through `LocalPlayer.respawn()`.

- **Validation:** Checks `LivingEntity.getHealth()` on the game thread; if health is `NaN` or
  `> 0.0` (player is alive), returns `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `living_entity.get_health`, `local_player.respawn`
