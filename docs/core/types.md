# Owned Types & Units

All public types in `mc-bridge` are owned Rust values (`Send + Sync` where applicable) re-exported
from the crate root (`mc_bridge::*`). No JNI references or JVM handles ever appear in public
structs or enums.

This document covers types shared across multiple domains. Domain-specific types live in their
respective `docs/api/` pages.

---

## Geometry & coordinates

### `Vec3`

```rust
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}
```

- **Units:** blocks for world positions; blocks per tick for velocities.

### `Rotation`

```rust
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rotation {
    pub yaw: f32,
    pub pitch: f32,
}
```

- **Units:** degrees.
- **Ranges:** `pitch` is in `[-90.0, 90.0]`; `yaw` is unbounded.

### `Aabb`

```rust
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}
```

- **Units:** blocks, axis-aligned bounding box in world coordinates.

### `BlockPos`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}
```

- **Units:** integer block coordinates.

### `Direction`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Down,  // 0
    Up,    // 1
    North, // 2
    South, // 3
    West,  // 4
    East,  // 5
}
```

- Matches Minecraft's 3D data values `0..=5`.

---

## Gameplay & items

### `GameMode`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameMode {
    Survival,
    Creative,
    Adventure,
    Spectator,
}
```

### `ItemStackInfo`

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemStackInfo {
    pub item_id: String,
    pub count: i32,
    pub damage: i32,
    pub max_damage: i32,
    pub enchantments: Vec<(String, i32)>,
}
```

| Field | Format & range |
| --- | --- |
| `item_id` | Translation key (e.g. `item.minecraft.stone`) |
| `count` | Stack size, always `>= 1` (empty stacks are represented as `None`) |
| `damage` | Current durability damage |
| `max_damage` | Maximum durability; `0` for items without durability |
| `enchantments` | Pairs of `(registered_name, level)` (e.g. `("minecraft:sharpness", 5)`) |

### `EquipmentInfo`

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EquipmentInfo {
    pub main_hand: Option<ItemStackInfo>,
    pub off_hand: Option<ItemStackInfo>,
    pub armor: [Option<ItemStackInfo>; 4],
}
```

- `armor` is ordered from feet to head: `[feet, legs, chest, head]`.

---

## Entities & ray hits

### `EntityHandle`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntityHandle { /* opaque */ }

impl EntityHandle {
    pub fn entity_id(self) -> i32;
    pub fn generation(self) -> WorldGeneration;
}
```

An opaque identity returned inside `EntitySnapshot.handle` and `Hit::Entity.handle`. Each handle is
bound to one `Session`, one `WorldGeneration`, and one underlying Java `Entity` object instance.
Pass it to `Session::entity(handle)` to re-sample the same entity safely.

### `EntitySnapshot`

```rust
#[derive(Debug, Clone, PartialEq)]
pub struct EntitySnapshot {
    pub handle: EntityHandle,
    pub entity_id: i32,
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
```

| Field | Notes |
| --- | --- |
| `uuid` | Java UUID bits in standard high-to-low order: `(most_sig << 64) \| least_sig` |
| `type_id` | Entity translation key (e.g. `entity.minecraft.zombie`) |
| `previous_position` | Entity position at the start of the current tick (`xo`, `yo`, `zo`) |
| `gliding` | Always `false` for non-living entities |
| `profile_name` | `Some(...)` for players only; `None` for other entities |
| `health`, `absorption`, `hurt_time`, `equipment` | `Some(...)` for `LivingEntity` instances only; `hurt_time` counts down from `10` |
| `vehicle_id` | Raw numeric ID of the entity being ridden, if any |

### `Hit`

```rust
#[derive(Debug, Clone, PartialEq)]
pub enum Hit {
    Miss,
    Block {
        pos: BlockPos,
        face: Direction,
        location: Vec3,
        inside: bool,
    },
    Entity {
        entity_id: i32,
        handle: EntityHandle,
        location: Vec3,
    },
}
```

---

## Snapshot consistency & identity lifetime

- **Single-call consistency** — Every snapshot (`PlayerSnapshot`, `EntitySnapshot`,
  `InventorySnapshot`, `MenuSnapshot`, `WorldInfo`, `Camera`, etc.) is read on Minecraft's game
  thread in a single dispatch and never mutated afterwards.
- **Cross-call sampling** — Separate calls may observe different game ticks or different worlds.
- **Avoid reusing raw IDs** — Minecraft can reuse numeric `entity_id` and `vehicle_id` values even
  within the same world generation. Always use `EntityHandle` with `Session::entity(handle)` for
  subsequent lookups; see [api/world.md](../api/world.md#snapshot--identity-lifetime).
