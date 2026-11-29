# mc-bridge

Minecraft façade for native code running inside the game's JVM (Windows x64, Java 21), built on
[jvm-link](https://github.com/Sol1de/jvm-link) and [mc-mappings](https://github.com/Sol1de/mc-mappings).

The façade includes session bootstrap, game-thread dispatch, player, world, inventory, actions,
input and client-state APIs. mc-mappings `data_version` 3 provides the catalog symbols.

The Java 21 technical host exercises both Minecraft versions with isolated fixtures. Run it with
`tests/java21-host/run.ps1 -JavaHome <JDK 21 path>`.

Camera reads and tick-scale writes install their timing hooks on demand through jvm-link 0.2.
Camera reads use the FOV computed by the world renderer, with a tick-end estimate until the first
observed render. The tick hook reapplies the configured rate when the level or its tick rate
changes, including after setting the scale on the title screen.

## Repository layout

- `java/src/` — minimal Java 21 helper sources (`GameTask`, `McBridgeHooks`, `McBridgeTiming`, `BridgeTransform`)
- `java/bytecode/` — precompiled `.class` helpers embedded by Rust (verified against `java/src/` by `tests/java21-host/run.ps1`)
- `src/lib.rs`, `src/error.rs` — crate entry point, public re-exports, and `BridgeError`
- `src/api/` — public façade types and `Session` operations, mirroring `spec/api/`
- `src/runtime/` — crate-private JVM/JNI/JVMTI plumbing (`assets`, `backend`, `lifecycle`, `dispatch`, `probe`, `world_cache`, `jni/`, `hooks/`, `packets/`)
- `spec/` — frozen API catalog and integration contracts
- `tests/` — Java 21 technical host (`java21-host`) and in-game validation harness (`ingame-harness`)

## Specification

The API catalog lives in [spec/](spec/), in reading order:

1. [overview.md](spec/overview.md) — what mc-bridge is, coverage matrix, conventions, out of scope

`core/` — rules shared by every operation:

2. [core/types.md](spec/core/types.md) — owned types shared by several domains, snapshot consistency
3. [core/errors.md](spec/core/errors.md) — `BridgeError` and the out-of-world rule
4. [core/threading.md](spec/core/threading.md) — game thread, tick/frame hooks and their subscriptions

`api/` — operations, one file per domain:

5. [api/session.md](spec/api/session.md) — connect, disconnect, environment, account, game thread
6. [api/player.md](spec/api/player.md) — local player reads and writes
7. [api/world.md](spec/api/world.md) — world, entities, crosshair target, blocks, raycast, tab list
8. [api/inventory.md](spec/api/inventory.md) — inventory, open menu, slot clicks, screen kind, drop
9. [api/actions.md](spec/api/actions.md) — combat, item use and block breaking
10. [api/input.md](spec/api/input.md) — logical and physical key state
11. [api/client-state.md](spec/api/client-state.md) — camera, effects, attributes, cooldowns, tick scale, options, chat
12. [api/packets.md](spec/api/packets.md) — the three packet hooks and held packets

`integration/` — how mc-bridge uses its dependencies:

13. [integration/contracts.md](spec/integration/contracts.md) — jvm-link and mc-mappings contracts, bootstrap, external members
14. [integration/symbols.md](spec/integration/symbols.md) — appendix of every mc-mappings symbol the catalog uses
15. [integration/hook-proof.md](spec/integration/hook-proof.md) — Java 21 proof for game-thread dispatch, ticks and hook lifecycle
