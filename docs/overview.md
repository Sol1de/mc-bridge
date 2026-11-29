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

### Platform & toolchain requirements

| Requirement | Value |
| --- | --- |
| Operating system & arch | Windows x64 (`x86_64-pc-windows-msvc` — enforced at compile time) |
| Host JVM | Java 21 |
| Rust edition | 2024 |
| Runtime dependencies | `jvm-link 0.2.0` (`features = ["jvmti"]`), `mc-mappings 0.1.1` (`data_version` 3), `serde_json 1` |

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
