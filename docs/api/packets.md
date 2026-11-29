# Packets

`mc-bridge` provides structured interception for **three specific gameplay packet categories**
(`src/api/packets.rs`, `src/runtime/packets/`). There is no generic packet hook, no raw socket
access, and no packet byte exposure.

---

## Types

### `PacketKind`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PacketKind {
    EntityMotion,
    EntityPosition,
    MovePlayer,
}
```

### `PacketEvent`

```rust
#[derive(Debug, Clone, PartialEq)]
pub enum PacketEvent {
    EntityMotion {
        entity_id: i32, // read-only
        velocity: Vec3, // mutable
    },
    EntityPosition {
        entity_id: i32,     // read-only
        position: Vec3,     // read-only
        rotation: Rotation, // read-only
        on_ground: bool,    // read-only
        teleport: bool,     // read-only
    },
    MovePlayer {
        position: Option<Vec3>,     // mutable (Some <-> None cannot change)
        rotation: Option<Rotation>, // mutable (Some <-> None cannot change)
        on_ground: bool,            // mutable
    },
}
```

### `PacketDecision`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketDecision {
    Pass,
    Drop,
    Hold,
}
```

---

## Intercepted packet categories

### 1. `PacketKind::EntityMotion` (incoming, mutable velocity)

- **Hook point:** Entry of `ClientPacketListener.handleSetEntityMotion` on the game thread
  (`ClientboundSetEntityMotionPacket`). Calls on Netty/non-game threads pass through untouched so
  Minecraft's own game-thread dispatch runs first.
- **Mutability:** `velocity` is mutable; `entity_id` is read-only. If `velocity` changes,
  `mc-bridge` constructs a replacement `ClientboundSetEntityMotionPacket(entity_id, velocity)`
  before Minecraft processes it.
- **Version handling:** Reads `getXa`/`getYa`/`getZa` on 1.21 and `getMovement()` on 1.21.11.

### 2. `PacketKind::EntityPosition` (incoming, read-only)

- **Hook points:** Entry of `ClientPacketListener.handleTeleportEntity`, `handleMoveEntity`, and
  (on 1.21.11) `handleEntityPositionSync` on the game thread.
- **Decoding:**
  - `handleMoveEntity`: decodes relative offsets with `Entity.getPositionCodec().decode(...)`; uses
    the entity's current position/rotation for absent parts when `hasPosition` / `hasRotation` is
    `false`. Skipped if the client level or target entity is null. `teleport` is `false`.
  - `handleTeleportEntity`: `teleport` is `true`. On 1.21.11, resolves `relatives` (`X`, `Y`, `Z`,
    `Y_ROT`, `X_ROT`) against the entity's current coordinates/rotation.
  - `handleEntityPositionSync` (1.21.11): decodes absolute `PositionMoveRotation`, sets `teleport`
    to `true`.
- **Mutability:** Entirely read-only; mutating any field is rejected as an invalid mutation.

### 3. `PacketKind::MovePlayer` (outgoing, mutable fields)

- **Hook point:** Entry of `ClientCommonPacketListenerImpl.send(Packet)` on the game thread,
  filtered to the active play `ClientPacketListener` and `ServerboundMovePlayerPacket` instances.
- **Mutability:** `position` (when `Some`), `rotation` (when `Some`), and `on_ground` are mutable
  and written back directly to the packet's fields (`x`, `y`, `z`, `yRot`, `xRot`, `onGround`).
  Parts absent from the packet (`None`) must remain `None` (and `Some` parts must remain `Some`).

---

## Operations

### `Session::subscribe_packets`

```rust
pub fn subscribe_packets(
    &self,
    kinds: &[PacketKind],
    cb: impl FnMut(&mut PacketEvent) -> PacketDecision + Send + 'static,
) -> Result<Subscription>
```

Installs the JVMTI bytecode hooks needed for the requested `kinds` (deduplicated) and returns a
[`Subscription`](../core/threading.md#subscription).

- **Validation:** Empty `kinds` slice → `Err(BridgeError::InvalidArgument)`.
- **Out of world:** Subscription succeeds; callbacks only fire while an active play connection
  exists on the game thread.

---

### `Session::release_held`

```rust
pub fn release_held(&self, kind: PacketKind) -> Result<()>
```

Delivers all packets of `kind` currently held by this session, in arrival order, on the game
thread:

- **Incoming packets:** Re-invoked on the active `ClientPacketListener` handler method.
- **Outgoing packets:** Re-invoked on `ClientPacketListener.send(Packet)`.
- **One-use bypass:** Each replayed packet registers an exact `(InterceptKind, listener, packet)`
  identity bypass so it does not re-enter the packet hook — while any *different* packet sent
  nested during replay still invokes active callbacks normally.

---

## Decisions, mutations & edge cases

### Combining multiple subscribers

When multiple packet subscriptions are active for the same kind, callbacks run in subscription
order and their decisions combine with priority **`Drop` > `Hold` > `Pass`**.

### Mutation validation

Before applying changes to a Java packet, `mc-bridge` validates the mutated `PacketEvent`:

- Floats are compared **bitwise** (`to_bits()`), so a `NaN` originally sent by the server and left
  untouched by the callback is *not* flagged as an invalid edit.
- Changing the `PacketEvent` variant, modifying read-only fields (`EntityMotion.entity_id`, any
  field of `EntityPosition`), toggling `MovePlayer` `Some`/`None` presence, or writing non-finite
  (`NaN`, `±∞`) coordinates/angles is rejected:
  - `BridgeError::InvalidArgument` is recorded on that subscription (retrieve via
    `Subscription::take_error()`), and
  - the original packet passes through **unchanged** (`Pass`).

### Held-packet lifecycle

- **Unsubscribe:** Calling `Subscription::unsubscribe()` (or dropping the subscription) delivers
  all held packets for any `PacketKind` that no longer has an active subscriber on the session.
- **Session disconnect:** `Session::disconnect()` delivers all remaining held packets before
  restoring bytecode and closing the connection.
- **Server disconnect / connection change:** Held packets are tied to the `ClientPacketListener`
  instance that produced them. When Minecraft closes or replaces the play connection, stale held
  packets are discarded automatically (never replayed onto a new server connection).
- **Callback errors & panics:** Callbacks run on the game thread and must not block. Panics are
  caught via `catch_unwind`, recorded via `Subscription::take_error()`, and do not crash the JVM.
