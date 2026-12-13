# Overview

`mc-bridge` is a Rust façade for native code running inside a Minecraft Java 21 JVM on Windows x64.
It borrows the running JVM through [jvm-link](https://github.com/Sol1de/jvm-link) and resolves
runtime class, field, and method names through
[mc-mappings](https://github.com/Sol1de/mc-mappings).

---

## Design principles

- **Owned Rust API only** — Public functions and types expose plain Rust values (`String`, `u128`,
  `Vec`, `Option`, domain structs and enums). No `JNIEnv`, JNI handle, `jobject`, class loader, or
  obfuscated name leaks into the public surface.
- **Façade, not a client** — `mc-bridge` provides state reads, vanilla game actions, timing/frame
  subscriptions, and three structured packet hooks. It contains no automation, feature logic,
  rendering, or UI.
- **Vanilla client code paths** — Actions call the game's own methods (`MultiPlayerGameMode`,
  `LocalPlayer`, `MouseHandler`, `KeyMapping`, etc.). The server remains authoritative and may
  reject or correct client-side changes (attack reach, `on_ground`, velocity, position, attributes).
- **No raw networking** — `mc-bridge` never touches sockets or raw packet bytes. When a vanilla
  action causes the game to send a packet, it does so through Minecraft's own network stack.
- **Thread-safe and explicit lifecycle** — `Session` is `Send + Sync`. Every game-state access runs
  on Minecraft's game thread. Shutdown via `Session::disconnect` is explicit, retryable, and
  idempotent; reconnection always requires a new `Bridge::connect` call.

---

## Supported matrix

Every operation in this documentation is supported across all ten configurations — with no partial
support — and validated in-game with `tests/ingame-harness`:

| Minecraft version | Standard Vanilla | Standard Fabric | Standard Forge | Lunar | Lunar + Fabric |
| --- | :---: | :---: | :---: | :---: | :---: |
| **1.21** | Validated | Validated | Validated | Validated | Validated |
| **1.21.11** | Validated | Validated | Validated | Validated | Validated |

### Legacy versions (1.7.10, 1.8, 1.8.9)

`mc-mappings` `0.3.0` (`data_version` 6) maps seven configurations: Standard Vanilla and Standard
Forge for 1.7.10, 1.8 and 1.8.9, plus Lunar 1.8.9. `Bridge::connect` detects them (these client jars
ship no `version.json`, see [architecture.md](architecture.md#bootstrap-without-circular-resolution)).
The API reads the MCP fields and helpers of those versions (`Mapped::legacy`): entity position,
motion and riding fields, `MovingObjectPosition` fields, `ItemStack.stackSize`, `EnchantmentHelper`,
`Potion.potionTypes`, block materials, `World.rayTraceBlocks`, `Timer.timerSpeed`, float options,
`EntityPlayerSP.sendChatMessage`. This is validated on a 1.8.9 Lunar fixture
([java21-host.md](testing/java21-host.md)) and in-game on Standard Vanilla and Lunar 1.8.9
([ingame-harness.md](testing/ingame-harness.md#legacy-versions)). Differences from 1.21:

- Values keep their legacy form: dimensions are mapped from the dimension id
  (`minecraft:overworld`, `minecraft:the_nether`, `minecraft:the_end`, else the number); entity
  types are `EntityList` names (`Zombie`, `Player` for players); item and block ids, enchantments,
  effects and attributes are translation keys (`item.swordDiamond`, `tile.stone`,
  `enchantment.damage.all`, `potion.moveSpeed`, `generic.maxHealth`); unknown numeric ids are
  returned as the number.
- Concepts that did not exist read as their neutral value: `swimming`, `gliding`, `glowing` and
  `Hit::Block.inside` are `false`, `attack_strength` is `1.0`, `item_cooldown` is `0.0`, offhand
  slots are `None`. `Hand::Off` and swap button `40` are `InvalidArgument`.
- Chat messages are limited to 100 UTF-16 units and sent as typed (commands included).
- `camera`, `turn`, `Key::SwapOffhand`, `subscribe_packets` with `EntityMotion` or `EntityPosition`
  (no packet getters are mapped), and symbols missing in 1.7.10 (`use_on`, block-destroy calls,
  `tab`, `set_sprinting`) fail with `BridgeError::Mapping` and `ResolveError::AbsentInVersion`;
  nothing is guessed. `input` leaves out `Key::SwapOffhand` (19 bindings). Tick, frame and
  `MovePlayer` packet hooks are validated in-game on 1.8.9 only.
- Game-thread dispatch uses `IThreadListener.addScheduledTask` (1.8 and later). 1.7.10 has no
  equivalent: operations work only when called on the client thread.
- `jvm-link 0.2.0` only attaches to a Java 21 JVM; Standard Vanilla and Forge normally run these
  versions on Java 8.

### Platform & toolchain requirements

| Requirement | Value |
| --- | --- |
| Operating system & arch | Windows x64 (`x86_64-pc-windows-msvc` — enforced at compile time) |
| Host JVM | Java 21 |
| Rust edition | 2024 |
| Runtime dependencies | `jvm-link 0.2.0` (`features = ["jvmti"]`), `mc-mappings 0.3.0` (`data_version` 6), `serde_json 1` |

Unsupported configurations (such as Lunar + Forge, Quilt, NeoForge, or other Minecraft versions)
are rejected explicitly during `Bridge::connect` with `BridgeError::UnsupportedEnvironment`.

---

## Conventions

- **API re-exports** — Every public type mentioned in `docs/core/` and `docs/api/` is re-exported
  at the crate root (`mc_bridge::*`), along with `mc_mappings::Launcher` and `mc_mappings::Loader`.
- **Symbol identifiers** — **Symbols** lines in the API docs list `mc-mappings` identifiers without
  the `minecraft.` prefix. The complete catalog with Mojang names and version differences lives in
  [reference/symbols.md](reference/symbols.md).
- **Out-of-world convention** — Operations requiring a loaded world and local player return
  `Result<Option<T>>`, yielding `Ok(None)` on menus, title screens, or loading screens instead of
  fabricating default values. See [core/errors.md](core/errors.md).

---

## Out of scope

The following are intentionally excluded from `mc-bridge`:

- OpenGL / graphics hooks, ESP, chams, X-ray renderers, animations, client GUIs, or overlays
- Feature modules, combat/movement automation, or friends lists
- Raw sockets, arbitrary packet interception, or packet byte serialization
- DLL injectors or launcher wrappers
