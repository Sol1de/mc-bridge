# Errors & the Out-of-World Rule

Every fallible operation in `mc-bridge` returns `mc_bridge::Result<T>`:

```rust
pub type Result<T> = std::result::Result<T, BridgeError>;
```

---

## `BridgeError`

`BridgeError` is `#[non_exhaustive]` and contains owned Rust values only (`Debug`, `Clone`,
`PartialEq`, `Eq`, `Display`, `std::error::Error`):

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum BridgeError {
    Disconnected,
    InvalidArgument {
        argument: &'static str,
        reason: &'static str,
    },
    GameThreadUnavailable,
    Cancelled,
    UnsupportedEnvironment {
        detected: Option<Environment>,
        reason: String,
    },
    Mapping {
        symbol: String,
        source: mc_mappings::ResolveError,
    },
    Java {
        class: String,
        message: Option<String>,
    },
    Jvm {
        message: String,
    },
}
```

| Variant | When it occurs |
| --- | --- |
| `Disconnected` | The session is closed (`Disconnected`), currently closing (`Disconnecting`), or has no active connection. |
| `InvalidArgument` | A caller argument violates the operation's contract (non-finite float, out-of-range index/radius/scale, invalid chat text, unknown entity/attribute ID, player not dead for `respawn`, empty packet kinds, etc.). |
| `GameThreadUnavailable` | The game thread did not start a dispatched operation within the 5-second start timeout, the off-thread dispatch queue reached its limit (64 pending jobs), or the callback thread was not the game thread. |
| `Cancelled` | A queued game-thread task was cancelled before starting (for example, when `Session::disconnect` closes the dispatcher). |
| `UnsupportedEnvironment` | The host JVM does not match a supported 10-profile configuration, has an ambiguous loader/version/classloader, fails bootstrap proof, contains stale bootstrap helper classes from another `mc-bridge` build, or another copy of `mc-bridge` owns the hooks. |
| `Mapping` | `mc-mappings` failed to resolve a semantic identifier (`std::error::Error::source()` returns `Some(source)`). |
| `Java` | A Java exception was thrown while executing JNI/game code, converted to its binary class name and optional `getMessage()` text. |
| `Jvm` | A `jvm-link` connection, scope, JVMTI, cleanup, or internal bridge error (including busy/re-entrant `disconnect`, drain timeout, or a Rust panic caught inside a subscription callback). |

---

## The out-of-world rule (`Result<Option<T>>`)

Operations that require a loaded client world (`ClientLevel`) and local player (`LocalPlayer`)
return `Result<Option<T>>`:

- When **no world or local player is present** (title screen, loading screen, disconnected from a
  server), the operation returns `Ok(None)`.
- `mc-bridge` **never** fabricates zeroed or default snapshots in place of a missing world/player.
- Some operations additionally require an active `MultiPlayerGameMode`, `containerMenu`, or play
  `ClientPacketListener` and likewise return `Ok(None)` if that object is null.

Operations that work without a world (such as `environment`, `state`, `is_connected`, `user`,
`in_world`, `run_on_game_thread`, `screen`, `input`, `physical_key`, `set_key`, `click_key`,
`options`, `set_gamma`, `right_click_delay`, `miss_time`, `tick_scale`, `set_tick_scale`, and
`subscribe_*`) return `Result<T>` directly.

---

## Argument validation order

Arguments are validated **before** dispatching to the game thread whenever validation does not
depend on live game state:

- Non-finite floats (`NaN`, `±∞`) are always rejected with `InvalidArgument`.
- Out-of-range hotbar indices (`> 8`), cube radii (`> 32` or `i32` overflow), negative delays,
  non-positive or overflowing tick scales, negative gamma, invalid `click_slot` buttons, empty
  packet kind slices, and disallowed chat messages are rejected immediately with `InvalidArgument`
  — even while on the title screen.
- State-dependent checks (unknown `entity_id` in `attack`/`interact`, `slot >= menu.slots.len()` in
  `click_slot`, unknown attribute ID in `set_attribute`, living player in `respawn`) are validated
  on the game thread and return `Ok(None)` if out of world, or `Err(BridgeError::InvalidArgument)`
  if in world and invalid.
