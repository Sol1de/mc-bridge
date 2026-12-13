# Java 21 Technical Host & CI Validation

`tests/java21-host` is a dedicated Windows x64 Java 21 test suite that loads `mc-bridge` inside a
real HotSpot JVM with `-Xcheck:jni` (and `-Xverify:all` for bytecode hooks) without requiring a
Minecraft installation.

Every run of `tests/java21-host/run.ps1` also compiles `java/src/*.java` with `javac -g:none` and
verifies byte-for-byte that the checked-in `java/bytecode/*.class` files are up to date.

---

## 1. Running the fixture suite

Exercises environment detection (all 10 modern profiles, legacy 1.7.10 to 1.8.9 detection without
`version.json`, ambiguity/shadow-classloader rejection,
unsupported loaders), session lifecycle, member resolution, version-specific type adapters, and
isolated fixtures for player, world, inventory, actions, input, client state, timing hooks, and
clean disconnect/reconnection. `LegacyFixture.java` adds a 1.8.9 Lunar client with MCP names
(no `version.json`) and checks the legacy paths of world, player, entities, hit, raycast, blocks,
inventory, effects, options, timer, chat, input and `addScheduledTask` dispatch
(`src/legacy_fixture.rs`):

```powershell
.\tests\java21-host\run.ps1 -JavaHome 'C:\path\to\jdk-21'
.\tests\java21-host\run.ps1 -JavaHome 'C:\path\to\jdk-21' -Release
```

---

## 2. Running the hook proof (`-HookProof`)

Runs the synthetic 10-profile hook proof with `-Xcheck:jni -Xverify:all`:

```powershell
.\tests\java21-host\run.ps1 -JavaHome 'C:\path\to\jdk-21' -HookProof
.\tests\java21-host\run.ps1 -JavaHome 'C:\path\to\jdk-21' -HookProof -Release
```

Each of the ten `mc-mappings` configurations gets its own child classloader with generated classes
matching the exact runtime owners, method names, and JNI descriptors returned by `mc-mappings`.

### What `-HookProof` verifies

- **Game-thread dispatch:** `BlockableEventLoop.isSameThread()` inline execution, nested
  re-entrant dispatch, foreign-thread submission through `execute(Runnable)`, and timeout/stale-job
  rejection.
- **Lifecycle hook order:** `subscribe_pre_tick` (entry of `LocalPlayer.sendPosition()`) fires
  before the outgoing movement packet; `subscribe_ticks` (normal return of `Minecraft.tick()`)
  fires after at `20 ± 1` Hz; `subscribe_frames` (normal return of `GameRenderer.pick(float)`)
  preserves `partial_tick` in a fresh local variable (required by the Vanilla 1.21 bytecode
  verifier) and ignores `pick(1.0F)` calls made from `Minecraft.tick()`.
- **Packet hooks:** Non-game threads pass through untouched; game-thread interception supports
  `EntityMotion` replacement, `MovePlayer` in-place mutation (surviving `Hold` + `release_held`),
  `Drop`, selective `release_held` in arrival order, one-use bypass without suppressing nested
  sends, unchanged pass-through + subscription error on non-finite mutations, release on
  unsubscribe, and discarding held packets on server disconnect.
- **Teardown & generation safety:** Disabling an active generation makes returning obsolete stack
  frames inert even after retransformation and reinstallation; disconnecting from inside a callback
  is handled cleanly on the next game-loop turn.

---

## 3. Auditing real client JARs & Lunar bakes

Pass `-HookArtifacts` to run the same ASM bytecode transformation and HotSpot verification against
real Minecraft client JARs or baked Lunar archives. Add `-HookArtifactLibraries` to also load the
target classes in the technical JVM, verify trampoline visibility, test installation/restoration,
and dispatch a task through the artifact's real `BlockableEventLoop.execute`:

```powershell
$mc = Join-Path $env:APPDATA '.minecraft'

.\tests\java21-host\run.ps1 -JavaHome 'C:\path\to\jdk-21' -HookProof `
    -HookArtifacts "1.21/standard/none=$mc/versions/1.21/1.21.jar" `
    -HookArtifactLibraries 'C:\path\to\1.21-classpath.txt'
```

You can also audit multiple profiles in one command (version discrimination check):

```powershell
.\tests\java21-host\run.ps1 -JavaHome 'C:\path\to\jdk-21' -HookProof `
    -HookArtifacts "1.21/standard/none=$env:APPDATA\.minecraft\versions\1.21\1.21.jar", `
                   "1.21.11/standard/none=$env:APPDATA\.minecraft\versions\1.21.11\1.21.11.jar"
```

**Notes on artifact preparation:**

- **Classpath file:** UTF-8 text file with one JAR path per line in runtime order (paths may be
  relative to the file), or a directory containing a single compatible set of JARs. Run separately
  for profiles with different dependency versions. For Vanilla, dependencies are listed under
  `libraries[].downloads.artifact.path` in the installed version JSON.
- **Fabric:** Remap the official client JAR from `official` to `intermediary` using Tiny Remapper
  (`0.11.2`) and Fabric's version-specific `intermediary-<version>-v2.jar`.
- **Forge:** Use the patched `-client.jar` produced by the Forge installer.
- **Lunar:** Baked Lunar archives (`bake.zip`) with dotted entries can be audited directly with
  `-HookArtifacts` (live classloading in HotSpot requires Lunar's own runtime loader pipeline).

### Artifact coverage summary

| Coverage | Result |
| --- | --- |
| 10 synthetic configurations (Java 21 host) | Pass for JNI dispatch, re-entrancy, tick/pre-tick/frame order, packet replacement/retention, timing hooks, and removal/reinstallation. |
| Standard Vanilla 1.21 & 1.21.11 | Bytecode audit, scheduler dispatch, trampoline visibility, install/restore, and production timing hooks pass on real client JARs. |
| Standard Fabric 1.21 & 1.21.11 | Same checks pass on Intermediary-remapped client JARs. |
| Standard Forge 1.21 & 1.21.11 | Same checks pass on patched Forge client JARs. |
| Lunar 1.21 & 1.21.11 (standalone & Fabric) | Bytecode audits pass on Lunar bakes; full live runtime validation is covered by [ingame-harness.md](ingame-harness.md). |

---

## 4. Regenerating embedded Java helpers

Whenever a source file in `java/src/` changes, recompile all helper classes with JDK 21 and copy
them into `java/bytecode/`:

```powershell
javac --patch-module java.base=java/src --release 21 -g:none -d target/hook-java `
    java/src/GameTask.java `
    java/src/McBridgeHooks.java `
    java/src/McBridgeTiming.java `
    java/src/BridgeTransform.java

Copy-Item -LiteralPath `
    'target/hook-java/jdk/internal/org/objectweb/asm/commons/BridgeTransform.class', `
    'target/hook-java/jdk/internal/org/objectweb/asm/commons/BridgeTransform$HookAdvice.class', `
    'target/hook-java/jdk/internal/org/objectweb/asm/commons/BridgeTransform$Spec.class', `
    'target/hook-java/java/lang/McBridgeHooks.class', `
    'target/hook-java/java/lang/McBridgeTiming.class', `
    'target/hook-java/mcbridge/GameTask.class' `
    -Destination java/bytecode
```

Then run `.\tests\java21-host\run.ps1 -JavaHome <JDK 21 path>` to verify the committed `.class`
files match `java/src/` byte-for-byte.

---

## 5. Automated CI validation

GitHub Actions (`.github/workflows/ci.yml`) runs on `windows-latest` with Temurin Java 21 x64 in
both `debug` and `release` profiles on every push and pull request:

1. Release-workflow script tests (`.github/tests/release-workflow.ps1`)
2. `cargo fmt --check` on the root crate, `tests/java21-host`, and `tests/ingame-harness`
3. `.github/scripts/validate.ps1`:
   - `cargo clippy --all-targets --locked -- -D warnings` (root crate & in-game harness)
   - `cargo test --locked` (including the `docs/reference/symbols.md` audit against `mc-mappings`)
   - `cargo doc --no-deps --locked` with `RUSTDOCFLAGS="-D warnings"`
   - `cargo package --locked`
4. `.github/scripts/java21-host.ps1`: runs both `SessionHost` and `HookHost` (`-HookProof`) with
   `-Xcheck:jni`

No proprietary Minecraft JARs are downloaded or stored in CI.
