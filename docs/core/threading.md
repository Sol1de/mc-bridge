# Threading, Dispatch & Lifecycle Hooks

Minecraft's client state is not thread-safe. `mc-bridge` ensures that every read, write, and hook
callback interacting with game state runs on Minecraft's game (render) thread.

---

## Game-thread dispatch

`Session` is `Send + Sync` and can be called concurrently from any thread:

- **Inline on the game thread** — `Dispatcher` checks `BlockableEventLoop.isSameThread()`. When
  already on the game thread (including inside `run_on_game_thread` or a hook callback), operations
  execute inline with no queueing and no deadlock.
- **Submitted from foreign threads** — Off-thread callers enqueue a `mcbridge.GameTask`
  (`Runnable`, defined in a per-session `URLClassLoader`) via `BlockableEventLoop.execute(Runnable)`
  and block on a Rust `mpsc` channel until the game thread completes the job.

### Dispatcher bounds & cancellation

| Parameter | Value | Behavior |
| --- | --- | --- |
| Queue limit (`QUEUE_LIMIT`) | `64` pending off-thread jobs | Returns `Err(BridgeError::GameThreadUnavailable)` when full. |
| Start timeout (`START_TIMEOUT`) | `5 seconds` | If the job has not started on the game thread within 5 s, it is removed from the table and returns `Err(BridgeError::GameThreadUnavailable)`. Once claimed by the game thread, the caller waits for completion so the session lifecycle guard stays accurate. |
| Shutdown (`Session::disconnect`) | Immediate queue close | Unstarted queued jobs are woken immediately with `Err(BridgeError::Cancelled)`. |

> **Panic isolation:** Native completion entry points catch panics with `catch_unwind` so a Rust
> panic never unwinds across a JNI frame.

---

## Hook types

### `GameTick`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GameTick {
    pub index: u64,
}
```

- `index` starts at `0` for each subscription and increments by `1` per tick (wrapping on overflow).

### `Frame`

```rust
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frame {
    pub partial_tick: f32,
}
```

- `partial_tick` is in `[0.0, 1.0)` — the interpolation argument passed to `GameRenderer.pick(float)`
  during frame rendering.

### `Subscription`

```rust
#[derive(Debug)]
pub struct Subscription { /* opaque */ }

impl Subscription {
    pub fn unsubscribe(&self) -> Result<()>;
    pub fn is_active(&self) -> bool;
    pub fn take_error(&self) -> Option<BridgeError>;
}
```

| Method | Behavior |
| --- | --- |
| `unsubscribe(&self)` | Marks the subscription inactive immediately, waits for any in-flight callback on another thread to finish, releases held packets for any `PacketKind` with no remaining active subscribers, and restores hooked bytecode when no subscribers remain. **Idempotent and retryable.** |
| `is_active(&self)` | Returns `true` while the subscription can still deliver callbacks. |
| `take_error(&self)` | Pops the oldest error recorded for this subscription (ring buffer of up to 16 entries — oldest evicted on overflow). Captures callback panics, skipped re-entrant invocations, JNI/decoding errors, and invalid packet mutations. |
| `Drop` | Calls `unsubscribe()` on a best-effort basis, ignoring errors. Call `unsubscribe()?` explicitly when you want error propagation. |

---

## Lifecycle hooks

Three observation hooks are exposed on `Session`, installed lazily through JVMTI class
retransformation (`jvm-link` `0.2.0`) and restored automatically when the last subscriber leaves.

| Operation | Injection point | Ordering & scope |
| --- | --- | --- |
| `subscribe_pre_tick(cb)` | Entry of `LocalPlayer.sendPosition()` | Runs after the player's tick movement and **before** the outgoing movement packet (`MovePlayer`). Does **not** fire while riding a vehicle (Minecraft sends vehicle packets instead) or out of world. |
| `subscribe_ticks(cb)` | Normal return of `Minecraft.tick()` | Runs **after** the movement packet, at `20 ± 1` ticks/second at tick scale `1.0`. Continues firing on the title screen and menus. |
| `subscribe_frames(cb)` | Normal return of `GameRenderer.pick(float)` | Runs once per rendered frame after the crosshair target is updated. Only fires in world. `pick(1.0F)` calls originating from `Minecraft.tick()` are filtered out automatically via a try/finally tick guard on `Minecraft.tick()`. |

---

## Operations

### `Session::subscribe_pre_tick`

```rust
pub fn subscribe_pre_tick(
    &self,
    cb: impl FnMut() + Send + 'static,
) -> Result<Subscription>
```

- **Out of world:** Subscription succeeds; callback stays silent until a client level and local
  player exist.
- **Symbols:** `local_player.send_position`

---

### `Session::subscribe_ticks`

```rust
pub fn subscribe_ticks(
    &self,
    cb: impl FnMut(GameTick) + Send + 'static,
) -> Result<Subscription>
```

- **Out of world:** Fires on every client tick, including on the title screen.
- **Symbols:** `client.tick`

---

### `Session::subscribe_frames`

```rust
pub fn subscribe_frames(
    &self,
    cb: impl FnMut(Frame) + Send + 'static,
) -> Result<Subscription>
```

- **Out of world:** Subscription succeeds; callback stays silent outside a world.
- **Implementation note:** Preserves `pick(float)`'s original argument in a new local variable to
  satisfy the HotSpot verifier on Vanilla 1.21 bytecode, and installs a `FrameTickGuard` on
  `Minecraft.tick()` so tick-time `pick(1.0F)` calls never emit `Frame` events.
- **Symbols:** `game_renderer.pick`, `client.tick`

---

## Callback guarantees & rules

- **Game thread only** — Every callback runs on Minecraft's game thread. Keep callbacks fast and
  non-blocking.
- **No delivery after unsubscribe** — Once `unsubscribe()` returns `Ok(())`, no further callback
  invocation occurs for that subscription. Calling `unsubscribe()` from *inside* its own callback
  deactivates it immediately without deadlocking on itself.
- **No unwinding across JNI** — Panics inside `cb` are caught via `catch_unwind` and recorded as
  `BridgeError::Jvm` readable via `Subscription::take_error()`.
- **Re-entrancy protection** — If a callback triggers a re-entrant call to the *same* subscription
  on the same thread, the nested invocation is skipped and an error is recorded in `take_error()`.
- **Do not call `Session::disconnect()` inside a callback** — `disconnect()` detects active
  operations on the current thread and returns an error (`session busy`) rather than deadlocking.
  Route disconnect requests to another thread or run them after the callback returns.
