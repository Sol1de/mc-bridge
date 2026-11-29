# Game-thread and hook proof (MB-5)

Run the dedicated Windows x64 Java 21 host from the repository root.

```powershell
.\tests\java21-host\run.ps1 -JavaHome 'C:\path\to\jdk-21' -HookProof
```

Each of the ten configurations gets its own child classloader with classes generated from the
owner, method name and descriptor returned by `mc-mappings`. The agent retransforms already
loaded classes and HotSpot verifies the new method bodies. Run with `-HookArtifacts` to apply
the same transformation to real class bytes. With `-HookArtifactLibraries`, the technical
JVM loads the target classes, checks that their loader can resolve the trampoline, and verifies
installation and restoration. It also submits a task through the artifact's real
`BlockableEventLoop.execute` from a foreign thread and checks `isSameThread` before submission
and during delivery. A small subclass supplies the owner thread and task readiness.

```powershell
$mc = Join-Path $env:APPDATA '.minecraft'
.\tests\java21-host\run.ps1 -JavaHome 'C:\path\to\jdk-21' -HookProof `
    -HookArtifacts "1.21/standard/none=$mc/versions/1.21/1.21.jar" `
    -HookArtifactLibraries 'C:\path\to\1.21-classpath.txt'
```

Use a UTF-8 classpath file with one JAR path per line, in runtime order. Paths can be
relative to the file. The runner also accepts a directory containing a single compatible
set of JARs. Run separately for profiles with different dependency versions. For Vanilla,
the installed version JSON lists dependencies under `libraries[].downloads.artifact.path`.

For Fabric, Forge or Lunar, use the corresponding `version/launcher/loader=path`
and select an archive in that profile's runtime namespace. For the Fabric check, remap the
official client JAR from `official` to `intermediary` using Tiny Remapper 0.11.2 and Fabric's
version-specific `intermediary-<version>-v2.jar` mapping. For Forge, use the patched `-client.jar`
produced by the installer. Baked Lunar archives with dotted entries can be inspected directly
with `-HookArtifacts`.

## Mechanism

- Dispatch checks `BlockableEventLoop.isSameThread()` and runs inline on the game thread.
  A detached Rust caller submits a Java `Runnable` with `execute`, exits its JNI scope and
  waits for an owned result. The task re-enters through JNI on the existing Java thread and
  completes the Rust channel. The host checks a nested dispatch returns inline. The
  scheduler job ID rejects stale queued completions after a timeout.
- Insert the tick callback at each normal return of `Minecraft.tick()`, the pre-tick
  callback on entry to `LocalPlayer.sendPosition()`, and the frame callback at each normal
  return of `GameRenderer.pick(float)`. Preserve the original frame argument in a new local.
  In the Vanilla 1.21 bytecode, the verifier rejects a load from the original argument slot
  at a return.
- For incoming motion, teleport, relative movement and 1.21.11 position sync, the
  method-entry hook passes through other threads so the game's own dispatch can run. On the
  game thread it can replace the argument or return early to retain it. For outgoing
  movement, instrument the mapped declaring class `ClientCommonPacketListenerImpl` and
  filter to the active play listener and `ServerboundMovePlayerPacket`.
- Release held objects in arrival order on the game thread. Consume a one-use bypass
  matching the method, listener and object identity. A different send nested during release
  still invokes the callback. The host verifies replacement and retention using fixture
  packet values, including an outgoing mutation that survives release. It checks selective
  release in arrival order, drop, unchanged delivery and subscription errors for non-finite
  mutations, and release without further packet callbacks on unsubscribe. A simulated server
  disconnect discards held packets before a new listener takes over.
- Disable the active generation on the game thread, release held objects and restore
  method bodies before closing the callback connection. A returning obsolete frame can
  still call the Java trampoline after a retransformation. Its generation makes it inert
  even if a new installation has started. The host exercises this by disconnecting and
  reinstalling from inside the original tick body. A separate case requests disconnect from
  inside a JNI callback and verifies that the next game-loop turn releases the held packet
  and closes the callback connection before another tick runs.

## JVMTI dependency

Use retransformation to install after classes have loaded. In the technical host,
`java.lang.instrument` supplies this through a Java agent. In the native façade,
`jvm-link` must provide explicit live-phase ownership for `can_retransform_classes`,
`ClassFileLoadHook`, `RetransformClasses` and disabling the callback before disposing the
environment. Request the capability before first enabling the event. Key the hook to
the actual class and classloader. Check that the callback helper is visible from each
target class, including module readability if applicable. See the
[Java 21 JVMTI specification](https://docs.oracle.com/en/java/javase/21/docs/specs/jvmti.html#RetransformClasses).

The `jvmti` feature of `jvm-link` 0.2 exposes class-file hooks and retransformation. The
camera and tick-scale operations use it to install and restore their Java-only timing
hooks. The transform runs outside the JVMTI callback. The callback captures the baseline
and supplies a replacement only if that baseline still matches.

For the subscription hooks, keep a stable Java trampoline and its native code resident until
all admitted native entries have returned. On a restoration error, leave admission disabled
and retain the required resources for retry. Route a disconnect requested inside a callback
to the game loop after that callback has returned. Check the connection before replaying held
packets and discard its queue when it closes.

Regenerate the embedded hook and dispatch classes with the Java 21 compiler.

```powershell
javac --patch-module java.base=java/src --release 21 -g:none -d target/hook-java java/src/BridgeTransform.java java/src/McBridgeHooks.java java/src/McBridgeTiming.java
javac --release 21 -g:none -d target/hook-java java/src/GameTask.java
Copy-Item -LiteralPath 'target/hook-java/jdk/internal/org/objectweb/asm/commons/BridgeTransform.class', 'target/hook-java/jdk/internal/org/objectweb/asm/commons/BridgeTransform$HookAdvice.class', 'target/hook-java/jdk/internal/org/objectweb/asm/commons/BridgeTransform$Spec.class', 'target/hook-java/java/lang/McBridgeHooks.class', 'target/hook-java/java/lang/McBridgeTiming.class', 'target/hook-java/mcbridge/GameTask.class' -Destination java/bytecode
```

## Validation

| Coverage | Result |
| --- | --- |
| Ten mapping configurations, dedicated Java 21 JVM | Fixtures pass for JNI dispatch, reentrance, tick/pre-tick/frame order, packet replacement and retention, and removal/reinstallation. All ten artifact sets pass the bytecode audit. |
| Standard Vanilla 1.21 and 1.21.11 | Scheduler dispatch, trampoline visibility, installation and restoration pass in the technical JVM on both client JARs. |
| Standard Fabric 1.21 and 1.21.11 | The same checks pass on both client JARs remapped to Intermediary. |
| Standard Forge 1.21 and 1.21.11 | The same checks pass on the patched clients from Forge 51.0.0 and 61.2.5. |
| Lunar 1.21 and 1.21.11 without Fabric | The scheduler probe passes on both caches. HotSpot rejects retransformation of the raw cached hook classes with `invalid class`. |
| Lunar 1.21 and 1.21.11 with Fabric | HotSpot rejects direct definition of the cached scheduler class because a cached constructor declares zero local slots. |

The production timing hooks install and restore successfully on both Vanilla client JARs in
the technical JVM. The session fixtures for both versions exercise the captured world FOV and
the reapplied tick rate after a level change, a server-rate change and joining from the title
screen.

The title-screen fixture schedules ticks at a 50 ms period and checks one callback per
tick at 20 ± 1 Hz. The Lunar live checks require class bytes after processing by its loader.
Minecraft timing in a running client, game-world packet effects and end-to-end behavior
under the launchers and loaders remain open.
