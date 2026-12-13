# Session & Lifecycle

`Bridge` and `Session` manage the connection to the host JVM, environment detection, game-thread
dispatch, and orderly, retryable shutdown.

Hook subscriptions (`subscribe_pre_tick`, `subscribe_ticks`, `subscribe_frames`) are also methods
on `Session` and are documented in [core/threading.md](../core/threading.md). Packet hooks
(`subscribe_packets`, `release_held`) are documented in [api/packets.md](packets.md).

---

## Types

### `SessionState`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    Connected,
    Disconnecting,
    Disconnected,
}
```

| Variant | Meaning |
| --- | --- |
| `Connected` | Session is initialized and accepts operations. |
| `Disconnecting` | Disconnect is in progress or failed partway and needs a retry; new operations are rejected with `BridgeError::Disconnected`. Do **not** unload the native library in this state. |
| `Disconnected` | All session resources, hooks, and the borrowed `jvm-link` connection are closed. |

### `Environment`

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Environment {
    pub minecraft_version: String,
    pub launcher: Launcher, // mc_mappings::Launcher::{Standard, Lunar}
    pub loader: Loader,     // mc_mappings::Loader::{None, Fabric, Forge}
}
```

- Implements `Display`: e.g. `Minecraft 1.21.11 (launcher: lunar, loader: fabric)`.

### `UserInfo`

```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserInfo {
    pub name: String,
    pub uuid: u128, // Java UUID bits in high-to-low order
}
```

---

## Operations

### `Bridge::connect`

```rust
pub unsafe fn connect() -> Result<Session>
```

Borrows the existing Java 21 host JVM via `jvm_link::Connection::connect_existing()`, detects the
Minecraft environment (version, launcher, loader), selects the `mc-mappings` profile, proves the
loaded `minecraft.client` class and its defining classloader, and opens a `Session`.

- **Never** creates or destroys a JVM, and never installs a parallel JNI attach mechanism.
- **Atomic failure cleanup:** If any step fails (or panics), every already-acquired resource and
  the borrowed `jvm-link` connection are cleaned up before returning `Err`.
- **Reconnection:** Always explicit via a new `Bridge::connect()` call after a failure or
  `Session::disconnect()`.
- **Out of world:** Works on any screen (title screen or in-world).
- **Errors:** Returns `UnsupportedEnvironment` for unknown, ambiguous, or unsupported environments
  (e.g. Quilt, NeoForge, Lunar + Forge, Fabric before 1.21, conflicting `version.json`, no
  `version.json` nor recognizable legacy client, or multiple loaded
  `minecraft.client` classes); `Jvm` if no host JVM is present or cleanup fails.
- **Symbols:** `client`

> **Safety:** The host process must keep its JVM and `jvm.dll` alive until `Session::disconnect()`
> returns `Ok(())` and the `Session` is dropped. If `connect`, `disconnect`, or `Drop` leaves
> `jvm-link` cleanup pending, the host must keep the JVM and `jvm.dll` alive until cleanup succeeds
> (or process exit).

---

### `Session::disconnect`

```rust
pub fn disconnect(&self) -> Result<()>
```

Stops all bridge activity, releases session-owned resources, and closes the borrowed `jvm-link`
connection without affecting the running Minecraft client.

**Shutdown order:**

1. Transitions state to `SessionState::Disconnecting` and rejects new operations (`Disconnected`).
2. Closes the game-thread dispatcher and wakes unstarted queued tasks with `BridgeError::Cancelled`.
3. Drains in-flight operations (up to a 5-second timeout; fails immediately if called re-entrantly
   from an active operation or callback on the current thread).
4. Releases all held packets on the game thread.
5. Releases session resources in LIFO order: hook subscriptions (restoring bytecode and
   unregistering native hook methods) → discard remaining packet refs → timing hooks (restoring
   bytecode and resetting `msPerTick` to vanilla `50.0` ms) → dispatcher `GameTask` class →
   `WorldCache` weak refs → `MemberCache` globals.
6. Closes the `jvm-link` connection and transitions to `SessionState::Disconnected`.

- **Idempotent:** Calling `disconnect()` once already `Disconnected` returns `Ok(())`.
- **Retryable:** If draining, resource cleanup, or `jvm-link` close fails, the session remains in
  `SessionState::Disconnecting` (keeping remaining resources intact) so `disconnect()` can be
  retried safely.
- **`Drop` behavior:** Dropping a `Session` that is not yet `Disconnected` performs best-effort
  cleanup. Prefer calling `disconnect()?` explicitly before unloading your native library.

---

### `Session::state` & `Session::is_connected`

```rust
pub fn state(&self) -> SessionState
pub fn is_connected(&self) -> bool
```

- Local state queries; make no game or JNI call.
- `is_connected()` returns `true` only when `state() == SessionState::Connected`.

---

### `Session::environment`

```rust
pub fn environment(&self) -> &Environment
```

- Returns the detected `Environment` cached during `Bridge::connect()`. Makes no game call.

---

### `Session::user`

```rust
pub fn user(&self) -> Result<UserInfo>
```

Reads the signed-in account name and 128-bit UUID from `Minecraft.getUser()` on the game thread.

- **Out of world:** Works on any screen (title screen and in-world).
- **Symbols:** `client.get_instance`, `client.get_user`, `user.get_name`, `user.get_profile_id`

---

### `Session::in_world`

```rust
pub fn in_world(&self) -> Result<bool>
```

Returns `true` when both `Minecraft.level` and `Minecraft.player` are non-null (and synchronizes
the internal world generation cache).

- **Out of world:** Returns `Ok(false)`.
- **Symbols:** `client.level`, `client.player`

---

### `Session::run_on_game_thread`

```rust
pub fn run_on_game_thread<T: Send + 'static>(
    &self,
    operation: impl FnOnce() -> T + Send + 'static,
) -> Result<T>
```

Executes `operation` on Minecraft's game thread and returns its value. Runs inline without queueing
when already called from the game thread.

- **Out of world:** Works on any screen.
- **Symbols:** `client.get_instance`, `blockable_event_loop.is_same_thread`,
  `blockable_event_loop.execute`
