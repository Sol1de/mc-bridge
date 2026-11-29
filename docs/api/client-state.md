# Client State, Camera, Timing & Chat

Camera state, active status effects, entity attributes, item & click cooldowns, client tick speed,
game options, and chat/command dispatch (`src/api/client_state.rs`, `src/runtime/hooks/timing.rs`).

---

## Types

### `Camera`

```rust
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub position: Vec3,
    pub rotation: Rotation,
    pub fov_degrees: f32,
    pub third_person: bool,
}
```

### `Effect`

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effect {
    pub id: String,          // e.g. "minecraft:speed"
    pub amplifier: i32,      // 0 = level I, 1 = level II, ...
    pub duration_ticks: i32, // -1 = infinite
}
```

### `Attribute`

```rust
#[derive(Debug, Clone, PartialEq)]
pub struct Attribute {
    pub id: String, // e.g. "minecraft:movement_speed"
    pub base: f64,
    pub value: f64, // effective value including modifiers
}
```

### `GameOptions`

```rust
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GameOptions {
    pub sensitivity: f64, // typically 0.0..=1.0
    pub fov_degrees: i32, // typically 30..=110
    pub gamma: f64,       // as currently stored in memory
}
```

---

## Operations

### `Session::camera`

```rust
pub fn camera(&self) -> Result<Option<Camera>>
```

Reads the main camera's position, rotation, third-person state (`Camera.isDetached()`), and
effective FOV (including sprint/speed/underwater modifiers).

- **Lazy FOV timing hook:** On first call, `camera()` installs a pure-Java JVMTI hook on
  `GameRenderer.getFov` (`McBridgeTiming.recordFov`) that records the last finite FOV computed with
  `worldFov == true`. Until the session observes its first world render, it falls back to calling
  `GameRenderer.getFov(camera, 1.0, true)`.
- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `client.game_renderer`, `game_renderer.get_main_camera`, `camera.*`,
  `game_renderer.get_fov` (versioned return type: `double` in 1.21, `float` in 1.21.11)

---

### `Session::effects`

```rust
pub fn effects(&self) -> Result<Option<Vec<Effect>>>
```

Returns all active `MobEffectInstance` entries on the local player.

- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `living_entity.get_active_effects`, `mob_effect_instance.*`,
  `holder.get_registered_name`

---

### `Session::attributes` & `Session::set_attribute`

```rust
pub fn attributes(&self) -> Result<Option<Vec<Attribute>>>
pub fn set_attribute(&self, id: impl Into<String>, base: f64) -> Result<Option<()>>
```

Reads the local player's `AttributeInstance` list, or updates the client-side base value of an
existing attribute (the server may recompute or override it).

- **Validation (`set_attribute`):** Non-finite `base` or an `id` not present on the player →
  `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `living_entity.get_attributes`, `attribute_map.attributes`, `attribute_instance.*`,
  `holder.get_registered_name`

---

### `Session::item_cooldown`

```rust
pub fn item_cooldown(&self) -> Result<Option<f32>>
```

Returns the cooldown fraction in `[0.0, 1.0]` for the local player's main-hand item at the current
tick (`0.0` when not on cooldown).

- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `player.get_cooldowns`, `item_cooldowns.get_cooldown_percent` (versioned parameter:
  `Item` in 1.21, `ItemStack` in 1.21.11), `living_entity.get_main_hand_item`

---

### `Session::right_click_delay` & `Session::set_right_click_delay`

```rust
pub fn right_click_delay(&self) -> Result<i32>
pub fn set_right_click_delay(&self, ticks: i32) -> Result<()>
```

Reads or writes Minecraft's item-use cooldown (`Minecraft.rightClickDelay`) in ticks.

- **Validation:** `ticks < 0` → `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Works on any screen.
- **Symbols:** `client.right_click_delay`

---

### `Session::miss_time` & `Session::set_miss_time`

```rust
pub fn miss_time(&self) -> Result<i32>
pub fn set_miss_time(&self, ticks: i32) -> Result<()>
```

Reads or writes Minecraft's attack-miss cooldown (`Minecraft.missTime`) in ticks.

> **Note:** While any GUI screen is open (including the title screen), `Minecraft.tick()` resets
> `missTime` to `10000` every tick.

- **Validation:** `ticks < 0` → `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Works on any screen.
- **Symbols:** `client.miss_time`

---

### `Session::tick_scale` & `Session::set_tick_scale`

```rust
pub fn tick_scale(&self) -> Result<f32>
pub fn set_tick_scale(&self, scale: f32) -> Result<()>
```

Reads or writes client tick speed relative to vanilla (`1.0` = 20 ticks/second, `2.0` = 40 tps,
`0.5` = 10 tps).

**How it works:**

- Minecraft computes effective tick duration as the slower of the client timer (`msPerTick`) and
  the level's `TickRateManager` rate (`Math.max`).
- `set_tick_scale(scale)` sets `msPerTick = 50.0 / scale` and sets the level tick rate to
  `20.0 * scale.max(1.0)`.
- The level tick rate is **never lowered below vanilla 20 tps**: slow scales (`< 1.0`) rely solely
  on `msPerTick`, so releasing the hook or disconnecting never leaves a slow server-side level rate
  behind.
- On first call, `set_tick_scale` lazily installs a pure-Java JVMTI hook on `Minecraft.tick()`
  (`McBridgeTiming.onTick`) that automatically reapplies the configured level rate whenever a world
  is joined, the `ClientLevel` changes, or the server pushes a tick-rate update. Any Java exception
  from that hook is surfaced on the next `tick_scale()` call.
- On `Session::disconnect()`, when the last owner releases the tick hook, `msPerTick` is reset back
  to `50.0` (vanilla 20 tps) and the bytecode is restored.

- **Validation:** `scale <= 0.0`, non-finite `scale`, or values producing a non-finite `msPerTick`
  or tick rate → `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Works on the title screen; the configured rate is applied automatically as soon
  as a world loads.
- **Symbols:** `client.timer`, `delta_tracker_timer.ms_per_tick`, `client.level`, `client.tick`,
  `client_level.tick_rate_manager`, `tick_rate_manager.tickrate`, `tick_rate_manager.set_tick_rate`

---

### `Session::options` & `Session::set_gamma`

```rust
pub fn options(&self) -> Result<GameOptions>
pub fn set_gamma(&self, gamma: f64) -> Result<()>
```

Reads sensitivity, configured FOV, and gamma from `Minecraft.options`. `set_gamma` writes
`OptionInstance.value` directly in memory without range clamping (allowing values `> 1.0`) and
without persisting to `options.txt`.

- **Validation (`set_gamma`):** Non-finite or negative `gamma` →
  `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Works on any screen.
- **Symbols:** `client.options`, `options.sensitivity`, `options.fov`, `options.gamma`,
  `option_instance.get`, `option_instance.value`

---

### `Session::send_chat`

```rust
pub fn send_chat(&self, message: String) -> Result<Option<()>>
```

Sends a chat message through `ClientPacketListener.sendChat`, or — when `message` starts with `/` —
strips the leading `/` and sends a command through `ClientPacketListener.sendCommand`.

- **Validation:** Rejects messages with `Err(BridgeError::InvalidArgument)` if:
  - empty (`""`) or bare slash (`"/"`),
  - longer than **256 UTF-16 code units** (matching Java's `String.length()`), or
  - containing characters vanilla servers disconnect for (`< U+0020`, `U+007F`, or `§`).
- **Out of world:** Returns `Ok(None)` (also returns `Ok(None)` if `client.getConnection()` is
  null).
- **Symbols:** `client.get_connection`, `client_packet_listener.send_chat`,
  `client_packet_listener.send_command`
