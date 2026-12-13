# Architecture & Runtime Internals

This document describes how `mc-bridge` is structured internally, how it interacts with `jvm-link`
and `mc-mappings`, how it detects the Minecraft environment without circular symbol resolution, and
how its JVMTI bytecode hooks and Java helpers work.

---

## Crate layout

```text
src/
├── lib.rs                  # Windows x64 guard, public re-exports
├── error.rs                # BridgeError & Result<T>
├── api/                    # Public façade types & Session methods (mirrors docs/api/)
│   ├── mod.rs              # Prelude re-exports
│   ├── session.rs          # Bridge::connect, Session, SessionState, UserInfo, disconnect
│   ├── environment.rs      # Environment struct & Display
│   ├── hooks.rs            # GameTick, Frame, Subscription, subscribe_{pre_tick,ticks,frames}
│   ├── player.rs           # PlayerSnapshot, EntitySnapshot, Vec3, Rotation, Aabb, player ops
│   ├── world.rs            # WorldInfo, WorldGeneration, EntityHandle, blocks, raycast, tab
│   ├── inventory.rs        # InventorySnapshot, MenuSnapshot, ClickAction, ScreenKind, drop
│   ├── actions.rs          # Hand, combat, item use, block breaking, swing
│   ├── input.rs            # Key, logical & physical GLFW input
│   ├── client_state.rs     # Camera, Effect, Attribute, cooldowns, tick scale, options, chat
│   └── packets.rs          # PacketKind, PacketEvent, PacketDecision, packet subscriptions
└── runtime/                # Crate-private JVM / JNI / JVMTI plumbing
    ├── assets.rs           # include_bytes! for java/bytecode/*.class
    ├── backend.rs          # Real jvm-link Backend + unit-test FakeBackend, LIFO InitResources
    ├── lifecycle.rs        # Connected/Disconnecting/Disconnected state machine & drain condvar
    ├── probe.rs            # Bootstrap detection, classloader discovery, version.json parsing
    ├── dispatch.rs         # Game-thread dispatcher (BlockableEventLoop + GameTask)
    ├── world_cache.rs      # Weak-ref world generation & EntityHandle table, fast BlockReader
    ├── jni/
    │   ├── mapped.rs       # High-level Mapped JNI helper (local frames, calls, fields)
    │   └── members/        # Session-scoped MemberCache, version-specific adapters, symbol audit
    ├── hooks/
    │   ├── bytecode.rs     # Shared JVMTI ClassFileLoadHook/RetransformClasses registry & ownership
    │   ├── registry.rs     # Subscription registry, nativeObserve trampoline, panic/error capture
    │   └── timing.rs       # Lazy Java-only hooks for rendered FOV and tick-rate reapplication
    └── packets/
        ├── state.rs        # nativeIntercept trampoline, held-packet queues, one-use bypass
        └── codec.rs        # Packet decoding, bitwise float diffing, mutation validation & apply

java/
├── src/                    # Minimal Java 21 sources (no external dependencies beyond JDK ASM)
│   ├── GameTask.java       # Runnable bridge for off-thread -> game-thread dispatch
│   ├── McBridgeHooks.java  # Native trampoline, tick-guard thread-local, ownership lock
│   ├── McBridgeTiming.java # Pure-Java FOV recorder & level tick-rate reapplicator
│   └── BridgeTransform.java# JDK-internal ASM ClassVisitor / AdviceAdapter bytecode patcher
└── bytecode/               # Precompiled .class files embedded by src/runtime/assets.rs
```

---

## Dependency contracts

### `jvm-link` (`0.2.0`, feature `jvmti`)

- `Bridge::connect` borrows the existing JVM via `jvm_link::Connection::connect_existing()`. It
  never creates or destroys a JVM and never installs a parallel JNI attach mechanism.
- Every JNI interaction runs inside a `Connection::with_env` scope. Local references never escape
  a scope; tight loops wrap iterations in explicit JNI local frames (`Mapped::frame`).
- Global references (`JClass`, game `ClassLoader`, held packet `JObject`s) and weak global
  references (`WorldCache`) are owned by the session and released inside a `with_env` scope before
  `Connection::close()`.
- Bytecode hooks open short-lived `JvmtiSession` handles requesting `can_retransform_classes`,
  enabling `ClassFileLoadHook` only for the duration of a targeted `RetransformClasses` call, and
  disabling the hook before closing the JVMTI session.

### `mc-mappings` (`0.3.0`, `data_version` 6)

- `mc-bridge` loads `Dataset::minecraft_v1()` once into a process-wide `OnceLock` and verifies
  `data_version >= 2` (unit tests audit `data_version >= 5`).
- `Dataset::select(version, launcher, loader)` selects the profile for the detected environment.
  `mc-bridge` stores no hardcoded obfuscated names.
- `Selection::class`, `field`, and `method` provide runtime names, JNI descriptors, and static
  flags. Any `ResolveError` aborts the operation with `BridgeError::Mapping` (no silent fallback).
- For **version-scoped symbols** (packet classes/methods present only in 1.21 or only in 1.21.11),
  `mc-bridge` checks `MemberCache::is_symbol_in_version` and resolves only the set belonging to the
  active version; `ResolveError::AbsentInVersion` on the other version's set is expected.
- For **version-specific-type symbols** (`entity.fall_distance`, `game_renderer.get_fov`,
  `item_cooldowns.get_cooldown_percent`, `move_entity_packet.get_y_rot` / `get_x_rot`),
  `MemberCache` inspects the resolved JNI descriptor and dispatches the matching JNI call and value
  conversion. The same applies to `blockable_event_loop.execute`, which returns the
  `ListenableFuture` of `addScheduledTask` in 1.8 to 1.8.9 (dropped at once).
- **1.7.10 to 1.8.9** map the symbols with an MCP equivalent plus legacy-only MCP fields and helpers
  (`entity.pos_x`, `hit_result.type_of_hit`, `enchantment_helper`, …). `Mapped::legacy` (true when
  `minecraft.entity.pos_x` exists in the session's version) selects the legacy code path of each
  operation; `Mapped::has` picks between 1.7.10 and 1.8+ symbols. Any other symbol resolves to
  `ResolveError::AbsentInVersion`, and the operation needing it fails with `BridgeError::Mapping`.

---

## Bootstrap without circular resolution

`Bridge::connect` must identify the running environment *before* it can look up any Minecraft
symbol. `src/runtime/probe.rs` avoids circularity in four steps:

1. **Collect candidate classloaders** — Enumerates the system classloader, the current thread's
   context classloader, and every thread's context classloader from the root `ThreadGroup`, walking
   each loader's `getParent()` chain (deduplicated via `IsSameObject`).
2. **Probe non-Minecraft markers and `version.json`** — Checks unmapped loader/launcher classes
   using `Class.forName(name, false, loader)` (without running static initializers):
   - Lunar: `com.moonsworth.lunar.genesis.Genesis`, `com.moonsworth.lunar.ichor.api.IchorAPI`
   - Fabric: `net.fabricmc.loader.api.FabricLoader`
   - Forge: `net.minecraftforge.fml.loading.FMLLoader`
   - Unsupported loaders rejected explicitly: Quilt (`org.quiltmc.loader.api.QuiltLoader`),
     NeoForge (`net.neoforged.fml.loading.FMLLoader`)
   - Reads `version.json` (bounded to 64 KiB) via `getResourceAsStream` and parses the top-level
     `"id"` field with `serde_json`.
   - **Legacy fallback (1.7.10 to 1.8.9, whose client jars ship no `version.json`):** when no
     loader serves `version.json`, reads `Loader.MC_VERSION` from a legacy FML `Loader`
     (`cpw.mods.fml.common.Loader` or `net.minecraftforge.fml.common.Loader`, found with
     `findLoadedClass`), which also marks the loader as Forge: Forge's SRG names are the same in all
     three versions. Otherwise, for every `mc-mappings` configuration, it looks for that
     configuration's `minecraft.client` class among loaded classes and checks by reflection
     (`getDeclaredMethod`, no class initialization) that it declares the mapped static
     `get_instance` returning itself. Obfuscated names overlap between versions, so a bare class
     name match is not enough.
   - Rejects conflicting loaders (Fabric + Forge), missing or conflicting `version.json` IDs, and
     unsupported profiles (e.g., Lunar + Forge, Fabric before 1.21).
3. **Select profile and locate the loaded `minecraft.client` class** — Resolves the runtime name of
   `minecraft.client` from `mc-mappings`, then inspects candidate classloaders using
   `ClassLoader.findLoadedClass(binaryName)`.
   > **Why `findLoadedClass` instead of `Class.forName`:** Under Forge, the client JAR remains on
   > `java.class.path`, so calling `Class.forName` on the system classloader would define a second,
   > unused copy of `Minecraft` alongside ModLauncher's `TransformingClassLoader`. Using
   > `findLoadedClass` inspects only already-loaded classes while still rejecting genuine ambiguity
   > if two distinct `minecraft.client` classes are loaded.
4. **Prove the defining classloader** — Calls `clientClass.getClassLoader()` and confirms that the
   game classloader itself serves the same `version.json` ID (or, for a legacy version, no
   `version.json` at all), then pins it in `MemberCache`.

---

## Member caching & world identity cache

### `MemberCache` (`src/runtime/jni/members/`)

- Scoped to a single `Session` and its pinned game `ClassLoader`.
- Loads game classes through `Class.forName(dotted, false, gameClassLoader)` (never initializing
  classes early) and pins declaring classes as `Global<JClass>` so cached `jfieldID` and
  `jmethodID` values remain valid for the session per the JNI specification.
- Validates static vs. instance flags and JNI parameter/return types against expected schemas before
  invoking any member.
- Also caches platform scancode-to-GLFW key translations used by `Session::physical_key`.
- Destroyed inside a `with_env` scope during `Session::disconnect` / `Drop`.

### `WorldCache` (`src/runtime/world_cache.rs`)

- Holds JNI **weak global references** to the current `ClientLevel` and every tracked `Entity`
  mapped by numeric entity ID, paired with a monotonic `WorldGeneration` and per-entity serial
  inside `EntityHandle`.
- Synchronized automatically on every world/player operation: if `level` or `player` becomes null,
  the `ClientLevel` object identity changes, or the dimension string changes, `WorldCache` clears
  all weak references and bumps `WorldGeneration` on the next valid world.
- Periodically prunes garbage-collected weak references when the table grows (at power-of-two sizes
  ≥ 256) and on every `Session::entities()` call.

---

## Bytecode hooks & Java helpers

All runtime instrumentation (tick/pre-tick/frame subscriptions, packet hooks, rendered FOV capture,
and tick-rate maintenance) shares a single bytecode registry (`src/runtime/hooks/bytecode.rs`).

### Pipeline

```text
Rust Session / TimingHooks / SessionHooks
        │
        ▼
ClassRegistry (bytecode.rs)
  1. Claim library-copy ownership via java.lang.McBridgeHooks.claim(token, true)
  2. Capture clean baseline bytes on first hook via JVMTI RetransformClasses
  3. Build spec strings for all active HookBindings on the target class
  4. Rewrite baseline bytes in Java via BridgeTransform.rewrite(original, specs)
  5. Install patched bytes via JVMTI ClassFileLoadHook (only if baseline still matches)
  6. On last unsubscribe/release, retransform through the identity hook to restore the baseline
     (a bare retransform would drop HotSpot's cached baseline; see `apply_class`)
```

- **Outside-callback rewriting** — Bytecode transformation happens *outside* the JVMTI
  `ClassFileLoadHook` callback. The callback only swaps bytes when `event.redefining` is true, the
  thread matches the initiating thread, the class name matches, and `event.bytes == original`.
- **Single-class composition** — Multiple hooks targeting the same class (for example,
  `TimingHook::Tick`, `ObserveKind::Tick`, and `FrameTickGuard` all targeting `Minecraft.tick()`)
  are composed cleanly from the saved `original` bytes in one pass.

### Java helpers (`java/src/` → `java/bytecode/`)

| Class | Classloader | Role |
| --- | --- | --- |
| `mcbridge.GameTask` | Per-session `URLClassLoader` | `Runnable` passed to `BlockableEventLoop.execute`; calls native `complete(long id)`. Isolated per session so concurrent sessions never collide. |
| `java.lang.McBridgeHooks` | Bootstrap loader | Native trampoline (`observe` / `intercept`), `ThreadLocal` packet replacement slot, `ThreadLocal` `IN_TICK` depth counter for filtering `pick(1.0F)` calls from `Minecraft.tick()`, `GATE` monitor for safe `disableAndWait`, and `owner` lock. |
| `java.lang.McBridgeTiming` | Bootstrap loader | Pure-Java state keyed by target `Class<?>` (`WeakHashMap`): captures `GameRenderer.getFov` when `worldFov == true` and reapplies `TickRateManager.setTickRate` on `Minecraft.tick()` whenever the level or server rate changes. |
| `jdk.internal.org.objectweb.asm.commons.BridgeTransform` (+ `$HookAdvice`, `$Spec`) | Bootstrap loader | Uses the JDK's bundled ASM (`AdviceAdapter`) to instrument instance methods with `COMPUTE_MAXS` and `EXPAND_FRAMES`. Placed in `jdk.internal.org.objectweb.asm.commons` so it can access JDK-internal ASM without shading an external JAR. |

### Safety guards for reinjection & multiple copies

- **Build-hash verification (`HELPERS_BUILD`)** — Bootstrap classes cannot be unloaded by HotSpot.
  When `mc-bridge` defines `McBridgeHooks`, `McBridgeTiming`, or `BridgeTransform`, it stamps a
  64-bit FNV-1a hash of all five bootstrap `.class` byte arrays into their static `build` field. If
  a different `mc-bridge` build is later injected into the same JVM without restarting the game,
  the hash mismatch is caught and rejected with `BridgeError::UnsupportedEnvironment`.
- **Single-copy hook ownership** — Each loaded copy of `mc-bridge` derives a unique token from the
  address of its `REGISTRY` static and atomically claims `McBridgeHooks.owner` via
  `McBridgeHooks.claim(token, true)` before retransforming any class. A second copy in the same JVM
  receives `BridgeError::UnsupportedEnvironment` until the first copy releases all hooks and
  becomes idle.
- **Generation tagging** — Each hook binding gets a monotonic `generation` ID baked into the
  instrumented bytecode. If an older stack frame returns after a class was retransformed or
  restored, its obsolete generation finds no active subscribers and becomes a no-op.

---

## External (non-mapped) Java members

JDK, LWJGL, authlib, and fastutil members are invoked by their stable, unmapped names rather than
through `mc-mappings`:

| Library | Members used |
| --- | --- |
| **JDK** | `Object.toString`, `Class.forName`, `Class.getClassLoader`, `ClassLoader.getSystemClassLoader`, `getParent`, `findLoadedClass`, `getResourceAsStream`, `InputStream.readNBytes`, `close`, `Thread.currentThread`, `getContextClassLoader`, `getThreadGroup`, `ThreadGroup.getParent`, `activeCount`, `enumerate`, `Iterable.iterator`, `Iterator.hasNext`, `next`, `List.size`, `get`, `Map.values`, `UUID.getMostSignificantBits`, `getLeastSignificantBits`, `Enum.name`, `Number.intValue`, `doubleValue`, `Double.valueOf`, `Throwable.getMessage`, `URLClassLoader.<init>` |
| **LWJGL / GLFW** | `org.lwjgl.glfw.GLFW.glfwGetKey`, `glfwGetMouseButton`, `glfwGetKeyScancode` |
| **fastutil** | `Object2IntMap$Entry.getKey`, `getIntValue` |
| **authlib** | `GameProfile`: `getName()` / `getId()` on Minecraft 1.21 (authlib 6.0.54); record accessors `name()` / `id()` on Minecraft 1.21.11 (authlib 7.0.61) |
