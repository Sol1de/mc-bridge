# World & Entities

Reads for the client level, tracked entities, crosshair target, blocks, raycasts, and the player
tab list (`src/api/world.rs`, `src/runtime/world_cache.rs`). All operations run on the game thread
and return `Ok(None)` when outside a world.

---

## Types

### `WorldGeneration` & `WorldInfo`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WorldGeneration(/* opaque u64 */);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorldInfo {
    pub dimension: String,          // e.g. "minecraft:overworld"
    pub generation: WorldGeneration,
}
```

### `BlockSample`

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockSample {
    pub block_id: String,      // translation key, e.g. "block.minecraft.stone"
    pub air: bool,
    pub replaceable: bool,
    pub collision_empty: bool, // true when getCollisionShape().isEmpty()
    pub fluid: bool,           // true when !getFluidState().isEmpty()
}
```

### `TabEntry`

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabEntry {
    pub name: String,
    pub uuid: u128,
    pub latency_ms: i32,
    pub game_mode: Option<GameMode>,
    pub display_name: Option<String>,
}
```

Shared types (`EntitySnapshot`, `EntityHandle`, `BlockPos`, `Direction`, `Hit`, `Vec3`) are
documented in [core/types.md](../core/types.md).

---

## Snapshot & identity lifetime

- **Single-dispatch consistency** — Each operation collects its entire result on the game thread in
  one dispatch. Returned values are owned and immutable afterwards; separate calls may observe
  different ticks or worlds.
- **World generations** — `WorldGeneration` advances whenever:
  1. the `ClientLevel` Java object identity changes,
  2. the dimension resource location changes (e.g. crossing a portal),
  3. an absence of the level or local player is observed (disconnect / title screen), or
  4. a new `Session` is opened via `Bridge::connect()`.
- **Safe entity handles** — Numeric entity IDs can be reused even within one world generation.
  Every `EntityHandle` carries `(generation, entity_id, serial)` and is backed internally by a JNI
  weak reference to the exact Java `Entity` instance.
- **Automatic invalidation** — Weak world/entity references are cleared on world change or session
  disconnect. `entities()` prunes entries for entities no longer tracked, and `entity(handle)`
  returns `Ok(None)` if the entity was removed, replaced by a new object with the same ID/UUID, or
  belongs to an older generation/session.

---

## Operations

### `Session::world`

```rust
pub fn world(&self) -> Result<Option<WorldInfo>>
```

Returns the current dimension resource location and `WorldGeneration`.

- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `client.level`, `client.player`, `level.dimension`, `resource_key.location`,
  `resource_location` (`Object.toString`)

---

### `Session::entities`

```rust
pub fn entities(&self) -> Result<Option<Vec<EntitySnapshot>>>
```

Snapshots **every live entity tracked by the client** — both inside and outside the view frustum,
including the local player. Entities reporting `Entity.isRemoved() == true` are omitted.

> **Note:** `ClientLevel.entitiesForRendering()` returns `getEntities().getAll()` (all client-side
> tracked entities), **not** only the frustum-culled count shown on F3's `E:` line. If the local
> player is absent from the iterable but not removed, `mc-bridge` appends the local player
> explicitly.

- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `client_level.entities_for_rendering`, `entity.*`, `living_entity.*`, `aabb.*`,
  `entity_type.get_description_id`, `component.get_string`, `player.get_game_profile`,
  `equipment_slot.*`, `living_entity.get_item_by_slot`

---

### `Session::entity`

```rust
pub fn entity(&self, handle: EntityHandle) -> Result<Option<EntitySnapshot>>
```

Resolves a previously sampled `EntityHandle` in the current client level.

- **Out of world:** Returns `Ok(None)`.
- **Stale handles:** Removed entities, replaced entities reusing the same ID/UUID, and handles from
  older world generations or other sessions return `Ok(None)`. Calling on a closed session returns
  `Err(BridgeError::Disconnected)`.
- **Symbols:** `client_level.get_entity`, `entity.is_removed`, plus the `entities()` readers

---

### `Session::hit`

```rust
pub fn hit(&self) -> Result<Option<Hit>>
```

Reads the client's current crosshair target (`Minecraft.hitResult`).

- **Out of world:** Returns `Ok(None)`.
- **Null / stale targets:** A null `hitResult` or a hit pointing to a removed/untracked entity
  produces `Ok(Some(Hit::Miss))`.
- **Symbols:** `client.hit_result`, `hit_result.*`, `hit_result_type.*`, `block_hit_result.*`,
  `entity_hit_result.get_entity`, `client_level.get_entity`, `block_pos.*`, `direction.*`

---

### `Session::block`

```rust
pub fn block(&self, pos: BlockPos) -> Result<Option<BlockSample>>
```

Reads a single block state at `pos`. Unloaded positions return whatever state `Level.getBlockState`
reports (typically void air).

- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `level.get_block_state`, `block_state.*`, `block.get_description_id`,
  `fluid_state.is_empty`, `voxel_shape.is_empty`, `block_pos.new`

---

### `Session::blocks`

```rust
pub fn blocks(
    &self,
    center: BlockPos,
    radius: u8,
) -> Result<Option<Vec<(BlockPos, BlockSample)>>>
```

Samples a cube of side `2 * radius + 1` centered on `center` — up to `65³ = 274,625` samples — in
`x` fastest, then `z`, then `y` order. Uses a pre-resolved `BlockReader` with a small per-call
block description ID cache to minimize JNI overhead.

- **Validation:** `radius > 32` or `center.{x,y,z} ± radius` overflowing `i32` →
  `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Returns `Ok(None)`.
- **Symbols:** Same as `block()`

---

### `Session::raycast`

```rust
pub fn raycast(
    &self,
    from: Vec3,
    to: Vec3,
    blocks: bool,
    fluids: bool,
) -> Result<Option<Hit>>
```

Casts a block ray through `Level.clip(ClipContext)`:

| Parameter | `false` | `true` |
| --- | --- | --- |
| `blocks` | `ClipContext.Block.COLLIDER` (collision shapes) | `ClipContext.Block.OUTLINE` (visual outline shapes) |
| `fluids` | `ClipContext.Fluid.NONE` (ignore fluids) | `ClipContext.Fluid.ANY` (stop on any fluid) |

- **Validation:** Non-finite coordinates in `from` or `to` → `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Returns `Ok(None)`.
- **Symbols:** `level.clip`, `clip_context.new`, `clip_context_block.*`, `clip_context_fluid.*`,
  `vec3.new`, plus `hit()` readers

---

### `Session::tab`

```rust
pub fn tab(&self) -> Result<Option<Vec<TabEntry>>>
```

Reads all entries currently reported by the play connection's online player list.

- **Out of world:** Returns `Ok(None)`. If in world with a null `getConnection()`, returns
  `Ok(Some(Vec::new()))`.
- **Symbols:** `client.get_connection`, `client_packet_listener.get_online_players`,
  `player_info.*` (plus authlib `GameProfile` name/ID accessors)
