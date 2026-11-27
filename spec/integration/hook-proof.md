# Game-thread and hook proof (MB-5)

Run the dedicated Windows x64 Java 21 host from the repository root.

```powershell
.\tests\java21-host\run.ps1 -JavaHome 'C:\path\to\jdk-21' -HookProof
```

Each of the ten configurations gets its own child classloader with classes generated from the
owner, method name and descriptor returned by `mc-mappings`. The agent retransforms already
loaded classes and HotSpot verifies the new method bodies. Run with `-HookArtifacts` to apply
the same transformation to real class bytes. For ordinary client JARs, supplying
`-HookArtifactLibraries` also loads the classes in the technical JVM and verifies live
installation and restoration with their dependencies available.

```powershell
$mc = Join-Path $env:APPDATA '.minecraft'
$artifacts = @(
    "1.21/standard/none=$mc/versions/1.21/1.21.jar",
    "1.21.11/standard/none=$mc/versions/1.21.11/1.21.11.jar"
)
.\tests\java21-host\run.ps1 -JavaHome 'C:\path\to\jdk-21' -HookProof `
    -HookArtifacts $artifacts -HookArtifactLibraries "$mc/libraries"
```

For Fabric, Forge or Lunar, use the corresponding `version/launcher/loader=path`
and supply the runtime class names for that profile. Baked Lunar archives with dotted
entries can be inspected directly with `-HookArtifacts`. Their cached bytes may still need
loader processing before HotSpot can define them.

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
  packet values, including an outgoing mutation that survives release.
- Disable the active generation on the game thread, release held objects and restore
  method bodies before closing the callback connection. A returning obsolete frame can
  still call the Java trampoline after a retransformation. Its generation makes it inert
  even if a new installation has started. The host exercises this by disconnecting and
  reinstalling from inside the original tick body.

## JVMTI dependency

Use retransformation to install after classes have loaded. In the technical host,
`java.lang.instrument` supplies this through a Java agent. In the native façade,
`jvm-link` must provide explicit live-phase ownership for `can_retransform_classes`,
`ClassFileLoadHook`, `RetransformClasses` and disabling the callback before disposing the
environment. Request the capability before first enabling the event. Key the hook to
the actual class and classloader. Check that the callback helper is visible from each
target class, including module readability if applicable. See the
[Java 21 JVMTI specification](https://docs.oracle.com/en/java/javase/21/docs/specs/jvmti.html#RetransformClasses).

JL-6 (J6) is a blocking dependency in Kaneo. Its callback-free session ownership is the
foundation. The native callback registration and retransformation plumbing still need to
be exposed by `jvm-link`. Keep a stable Java trampoline and its native code resident until
all admitted native entries have returned. On a restoration error, leave admission disabled
and retain the required resources for retry. Route a disconnect requested inside a callback
to the game loop after that callback has returned. Check the connection before replaying held
packets and discard its queue when it closes.

## Validation

| Coverage | Result |
| --- | --- |
| Ten mapping configurations, dedicated Java 21 JVM | Fixture tests pass for dispatch, reentrance, tick/pre-tick/frame order, each packet hook, and removal/reinstallation. |
| Standard Vanilla 1.21 and 1.21.11 | Live installation and restoration verified by HotSpot on classes loaded from both real client JARs. |
| Lunar, both versions with and without Fabric | Four local baked archives audited for exact targets and transformation. The raw 1.21 Fabric cache failed direct class definition, so the live proof requires Lunar's loader processing or post-loader class bytes. |
| Standard Fabric and Forge, both versions | Synthetic profiles exercised. Runtime artifacts and loader interaction remain to be verified. |

The title-screen fixture schedules ticks at a 50 ms period and checks one callback per
tick at 20 ± 1 Hz. Minecraft timing in a running client, game-world packet effects and
end-to-end behavior across the actual launcher/loader matrix remain open.
