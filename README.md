# mc-bridge

Minecraft façade for native Rust code running inside a Java 21 JVM on Windows x64, built on
[jvm-link](https://github.com/Sol1de/jvm-link) (`0.2.0`, with `jvmti`) and
[mc-mappings](https://github.com/Sol1de/mc-mappings) (`0.3.0`, `data_version` 6).

`mc-bridge` exposes owned Rust values only — no `JNIEnv`, raw JNI handles, `jobject`, class loaders,
or obfuscated names ever cross the public API. It covers session lifecycle, game-thread dispatch,
tick/frame subscriptions, local player, world/entities/blocks/raycast, inventory/menus, actions,
input, client state, and three targeted packet hooks across all ten supported Minecraft 1.21 and
1.21.11 configurations.

---

## Quick start

```rust
use mc_bridge::{Bridge, Result};

fn inspect_game() -> Result<()> {
    // SAFETY: The host process must keep the JVM and `jvm.dll` alive until
    // `disconnect()` returns `Ok(())` and `session` is dropped.
    let session = unsafe { Bridge::connect()? };

    let env = session.environment();
    let user = session.user()?;
    println!("Connected to {env} as {}", user.name);

    if let Some(player) = session.player()? {
        println!("Position: {:?}", player.entity.position);
    }

    session.disconnect()?;
    Ok(())
}
```

---

## Supported matrix

Every public operation is implemented and validated in-game across all ten configurations:

| Minecraft | Standard Vanilla | Standard Fabric | Standard Forge | Lunar | Lunar + Fabric |
| --- | :---: | :---: | :---: | :---: | :---: |
| **1.21** | Supported | Supported | Supported | Supported | Supported |
| **1.21.11** | Supported | Supported | Supported | Supported | Supported |
| **1.7.10, 1.8** | Partial | — | Partial | — | — |
| **1.8.9** | Partial | — | Partial | Partial | — |

**Partial (1.7.10 to 1.8.9):** `Bridge::connect` detects these versions, and world, entity,
player, inventory, hit, block, action, input and client-state operations read the MCP fields and
helpers of those versions (validated in-game on Standard Vanilla and Lunar 1.8.9 run on Java 21).
Not available there: `camera`, `turn`, the offhand (`Hand::Off`, `Key::SwapOffhand`), the
`EntityMotion` and `EntityPosition` packet kinds, and game-thread dispatch on 1.7.10.
Ids are the legacy ones (`tile.stone`, `item.swordDiamond`, `Zombie`, `potion.moveSpeed`). See
[overview.md](docs/overview.md#legacy-versions-17-10-18-189). `jvm-link` still only attaches to a
Java 21 JVM.

Platform target: **Windows x64** (`x86_64-pc-windows-msvc`), **Java 21**. Other targets fail at
compile time.

---

## Repository layout

- `src/lib.rs`, `src/error.rs` — crate entry point, public re-exports, and `BridgeError`
- `src/api/` — public façade types and `Session` operations, mirroring `docs/api/`
- `src/runtime/` — crate-private JVM/JNI/JVMTI plumbing (`assets`, `backend`, `dispatch`, `hooks/`, `jni/`, `lifecycle`, `packets/`, `probe`, `world_cache`)
- `java/src/` — Java 21 helper sources (`GameTask`, `McBridgeHooks`, `McBridgeTiming`, `BridgeTransform`)
- `java/bytecode/` — precompiled `.class` helpers embedded by Rust (verified against `java/src/` by `tests/java21-host/run.ps1`)
- `docs/` — complete documentation, architecture, API reference, testing guides, and symbol appendix
- `tests/` — Java 21 technical host (`java21-host`) and in-game validation harness (`ingame-harness`)

---

## Testing

Run the Rust unit tests and lint checks:

```powershell
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings
```

Run the Java 21 technical host (fixtures + synthetic 10-profile hook proof with `-Xcheck:jni`):

```powershell
.\tests\java21-host\run.ps1 -JavaHome 'C:\path\to\jdk-21'
.\tests\java21-host\run.ps1 -JavaHome 'C:\path\to\jdk-21' -HookProof
```

See [docs/testing/java21-host.md](docs/testing/java21-host.md) and
[docs/testing/ingame-harness.md](docs/testing/ingame-harness.md) for real JAR audits, bytecode
regeneration, and in-game validation.

---

## Documentation

Start at [docs/README.md](docs/README.md) or jump straight to a section:

- **Guides**
  - [Overview & support matrix](docs/overview.md)
  - [Architecture & runtime internals](docs/architecture.md)
- **Core concepts**
  - [Owned types & units](docs/core/types.md)
  - [Errors & out-of-world rule](docs/core/errors.md)
  - [Threading, dispatch & hooks](docs/core/threading.md)
- **API reference**
  - [Session & lifecycle](docs/api/session.md)
  - [Local player](docs/api/player.md)
  - [World & entities](docs/api/world.md)
  - [Inventory & menus](docs/api/inventory.md)
  - [Combat, item use & blocks](docs/api/actions.md)
  - [Input](docs/api/input.md)
  - [Client state, camera, timing & chat](docs/api/client-state.md)
  - [Packets](docs/api/packets.md)
- **Testing & reference**
  - [Java 21 technical host & CI](docs/testing/java21-host.md)
  - [In-game validation harness](docs/testing/ingame-harness.md)
  - [mc-mappings symbol appendix](docs/reference/symbols.md)
