# mc-bridge Documentation

Welcome to the `mc-bridge` documentation (`v0.1.0`).

`mc-bridge` is a safe, owned-value Rust façade for native code running inside a Minecraft Java 21
JVM on Windows x64. All public types and operations are re-exported from the crate root
(`mc_bridge::*`).

---

## Reading map

### 1. Foundations

| Document | Contents |
| --- | --- |
| [overview.md](overview.md) | What `mc-bridge` is, supported 10-profile matrix, design guarantees, and out-of-scope boundaries |
| [architecture.md](architecture.md) | Crate layout, `jvm-link` and `mc-mappings` integration, bootstrap detection, JVMTI/ASM hook pipeline, Java helpers, and external members |

### 2. Core rules

Rules shared across every domain of the façade:

| Document | Contents |
| --- | --- |
| [core/types.md](core/types.md) | Shared owned types (`Vec3`, `Rotation`, `Aabb`, `BlockPos`, `Direction`, `GameMode`, `EntitySnapshot`, `EntityHandle`, `ItemStackInfo`, `Hit`), units, and snapshot lifetimes |
| [core/errors.md](core/errors.md) | `BridgeError` (all 8 variants), `Result<T>`, the out-of-world `Ok(None)` rule, and argument validation |
| [core/threading.md](core/threading.md) | Game-thread dispatch (`BlockableEventLoop`), bounds/timeouts, tick/pre-tick/frame hooks, and `Subscription` lifecycle |

### 3. API reference

One file per domain, mirroring `src/api/`:

| Document | Source module | Contents |
| --- | --- | --- |
| [api/session.md](api/session.md) | `src/api/session.rs`, `environment.rs` | `Bridge::connect`, `Session`, `SessionState`, `Environment`, `UserInfo`, `disconnect`, `run_on_game_thread` |
| [api/player.md](api/player.md) | `src/api/player.rs` | `PlayerSnapshot`, rotation, mouse turn, velocity, position, ground/sprint/sneak state, respawn |
| [api/world.md](api/world.md) | `src/api/world.rs` | `WorldInfo`, `WorldGeneration`, `entities`, `entity(handle)`, crosshair `hit`, `block`, `blocks`, `raycast`, `tab` |
| [api/inventory.md](api/inventory.md) | `src/api/inventory.rs` | `InventorySnapshot`, `MenuSnapshot`, hotbar selection, `click_slot`, `ScreenKind`, `drop` |
| [api/actions.md](api/actions.md) | `src/api/actions.rs` | `Hand`, `attack`, `use_item`, `use_on`, `release_use`, `interact`, block breaking, `swing` |
| [api/input.md](api/input.md) | `src/api/input.rs` | `Key`, logical `input()`, physical GLFW `physical_key()`, `set_key`, `click_key` |
| [api/client-state.md](api/client-state.md) | `src/api/client_state.rs` | `Camera` (FOV hook), `Effect`, `Attribute`, cooldowns, `tick_scale` hook, `GameOptions`, `set_gamma`, `send_chat` |
| [api/packets.md](api/packets.md) | `src/api/packets.rs` | `PacketKind`, `PacketEvent`, `PacketDecision`, `subscribe_packets`, `release_held`, mutation & bypass rules |

### 4. Testing & symbol reference

| Document | Contents |
| --- | --- |
| [testing/java21-host.md](testing/java21-host.md) | Dedicated Java 21 host (`tests/java21-host`), `-HookProof`, real client JAR/bake checks, regenerating `java/bytecode/`, and CI checks |
| [testing/ingame-harness.md](testing/ingame-harness.md) | Staged in-game validation harness (`tests/ingame-harness`), `run.json` protocol, reports, and 10/10 matrix results |
| [reference/symbols.md](reference/symbols.md) | Complete appendix of all `mc-mappings` v3 symbols (automatically audited by `cargo test`) |
