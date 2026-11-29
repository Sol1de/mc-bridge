# Input

Logical key-binding state and physical GLFW keyboard/mouse polling (`src/api/input.rs`). Every
operation in this domain works on any screen, including the title screen.

---

## Types

### `Key`

```rust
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
    Hotbar(u8), // 0..=8
}
```

Each variant maps to the player's currently configured `KeyMapping` in `Minecraft.options`
(`Hotbar(0)` = first hotbar slot, `Hotbar(8)` = ninth hotbar slot).

---

## Operations

### `Session::input`

```rust
pub fn input(&self) -> Result<Vec<(Key, bool)>>
```

Returns the logical state of all 20 supported bindings (the 11 named keys followed by
`Key::Hotbar(0)` through `Key::Hotbar(8)`).

> **Forge compatibility note:** `input()` reads the `KeyMapping.isDown` **field** directly rather
> than calling `KeyMapping.isDown()`. Forge patches `isDown()` to check key-conflict contexts (so
> in-game keys report `false` whenever a screen is open). Reading the field keeps logical state
> consistent across Vanilla, Fabric, Forge, and Lunar and guarantees that `input()` always reflects
> `set_key()`.

- **Out of world:** Works on any screen.
- **Symbols:** `client.options`, `options.key_*`, `options.key_hotbar_slots`, `key_mapping.down`

---

### `Session::physical_key`

```rust
pub fn physical_key(&self, key: Key) -> Result<bool>
```

Polls the **physical** state of the keyboard key or mouse button bound to `key` directly from GLFW
(`org.lwjgl.glfw.GLFW.glfwGetKey` / `glfwGetMouseButton`) against Minecraft's window handle.

- **Independent of logical overrides:** Remains `true` while physically held even after
  `set_key(key, false)`.
- **Scancode bindings:** When a binding uses `InputConstants.Type.SCANCODE`, `mc-bridge` translates
  the platform scancode back to a GLFW key token via `glfwGetKeyScancode` and caches the result in
  the session's `MemberCache`.
- **Unbound / invalid codes:** Returns `Ok(false)` if the binding is unbound (`code < 0`), outside
  valid GLFW mouse (`0..=7`) or keyboard key ranges, or if the window handle is `0`.
- **Validation:** `Key::Hotbar(slot)` with `slot > 8` → `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Works on any screen.
- **Symbols:** `client.options`, `options.key_*`, `options.key_hotbar_slots`, `key_mapping.key`,
  `input_constants_key.get_value`, `input_constants_key.get_type`, `input_constants_type.mouse`,
  `client.get_window`, `window.get_window` (plus external LWJGL `GLFW` static methods)

---

### `Session::set_key`

```rust
pub fn set_key(&self, key: Key, down: bool) -> Result<()>
```

Sets the logical pressed state of `key` via `KeyMapping.setDown(bool)`. The state persists until
changed again or overwritten by the next physical event on that binding.

- **Validation:** `Key::Hotbar(slot)` with `slot > 8` → `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Works on any screen.
- **Symbols:** `client.options`, `options.key_*`, `options.key_hotbar_slots`, `key_mapping.set_down`

---

### `Session::click_key`

```rust
pub fn click_key(&self, key: Key) -> Result<()>
```

Increments `KeyMapping.clickCount` by `1` (saturating) so the game consumes a single press on its
next input poll, just like a physical tap.

- **Validation:** `Key::Hotbar(slot)` with `slot > 8` → `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Works on any screen.
- **Symbols:** `client.options`, `options.key_*`, `options.key_hotbar_slots`,
  `key_mapping.click_count`
