# In-Game Validation Harness

`tests/ingame-harness` builds a standalone Windows x64 `cdylib` (`mc_bridge_ingame_harness.dll`,
`publish = false`) that exercises `mc-bridge` inside a live Minecraft Java 21 client across all ten
supported configurations.

> **Safety rule:** Test exclusively in a solo world or on a local dedicated server. Never connect
> to a public server with the validation harness loaded.

---

## Validation status (v0.1.0)

All ten configurations pass the full 6-stage in-game campaign (title screen → in-world → disconnect
→ reconnect → in-world → clean shutdown) with zero failures and zero skips, steady `20.00`
ticks/s at scale `1.0`, and all `Frame.partial_tick` values in `[0.0, 1.0)`:

| Minecraft | Standard Vanilla | Standard Fabric | Standard Forge | Lunar | Lunar + Fabric |
| --- | :---: | :---: | :---: | :---: | :---: |
| **1.21** | Pass | Pass | Pass | Pass | Pass |
| **1.21.11** | Pass | Pass | Pass | Pass | Pass |

### Legacy versions

Standard Vanilla 1.8.9 and Lunar 1.8.9 pass the same campaign (18 in-world checks, no skips). On
these versions the harness expects 19 input bindings and `BridgeError::Mapping` from `camera`,
`turn` and `subscribe_packets(EntityMotion | EntityPosition)`. Both run on Java 21 (`jvm-link`
rejects other JVMs with `UnsupportedJavaVersion`): the vanilla client was started with a JDK 21
`java`, and Lunar, which runs 1.8.9 on Java 17, was restarted with its own arguments under its
bundled Zulu 21. 1.7.10, 1.8 and Forge are not validated in-game.

The harness exercises 66 of the 69 public functions in-game; the remaining 3 trivial accessors
(`EntityHandle::entity_id`, `Subscription::is_active`, `Session::is_connected`) are covered by the
Rust unit tests and [java21-host.md](java21-host.md).

---

## 1. Build the harness DLL

```powershell
cargo build --manifest-path tests/ingame-harness/Cargo.toml --target-dir target --release --locked
```

Output: `target/release/mc_bridge_ingame_harness.dll` (or `target/debug/mc_bridge_ingame_harness.dll`).

---

## 2. Launch & attach

1. Launch the target Minecraft profile **normally** (no `-agentpath`, no extra JVM arguments).
2. Stay on the **title screen** (windowed mode recommended so OS focus does not interfere).
3. Load `mc_bridge_ingame_harness.dll` into the running `javaw.exe` / `java.exe` process using an
   external Windows DLL loader (not shipped in this repository).
4. `DllMain` (`DLL_PROCESS_ATTACH`) spawns a background watcher thread immediately without blocking
   under the OS loader lock.
5. Delete any previous `run.json` before loading a new copy: the watcher runs the command it finds
   first, and a leftover `shutdown` stops it at once. Windows returns the already loaded module for
   the same path, so load each rebuilt DLL from a new file name.

---

## 3. Drive stages via `run.json`

By default, the harness watches `%TEMP%\mc-bridge-ingame\run.json` (override by setting the
`MC_BRIDGE_INGAME_DIR` environment variable before launching Minecraft). Every command must use a
fresh `"id"` value.

### Stage 1 — Title screen (`title_screen`)

On the Minecraft title screen:

```powershell
$dir = Join-Path $env:TEMP 'mc-bridge-ingame'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
'{"id":"1","stage":"title_screen"}' | Set-Content -Encoding utf8 (Join-Path $dir 'run.json')
```

Verifies `Bridge::connect`, `environment`, `state`, `user`, `in_world == false`,
`run_on_game_thread`, `screen`, `options` / `set_gamma` (restored), `right_click_delay`,
`miss_time`, `tick_scale` / `set_tick_scale`, `subscribe_ticks` (20 ± 1 Hz at scale 1, faster at
scale 2, stops on unsubscribe), `subscribe_pre_tick` / `subscribe_frames` silent out of world,
`input` / `set_key` (including Forge title-screen check), and `Ok(None)` across all world-scoped
operations.

---

### Stage 2 — In world (`in_world`)

Join a solo world or local dedicated server, close all GUI screens, then trigger:

```powershell
'{"id":"2","stage":"in_world","chat":true}' | Set-Content -Encoding utf8 (Join-Path $dir 'run.json')
```

Set `"chat":false` to explicitly skip `send_chat` (recorded as `skip` with reason; no silent
skips).

Verifies every player, world, entity handle, block/raycast, tab list, inventory/menu, combat/use,
input, client-state, threading-hook (pre-tick before `MovePlayer`, tick after, `Frame.partial_tick`
in `[0, 1)`, 20 ± 1 Hz at scale 1 and faster at scale 2), and packet-hook (`Hold` + `release_held`
on `MovePlayer`, `EntityMotion` / `EntityPosition` subscription + unsubscribe) operation, with
effect verification and state restoration.

---

### Stage 3 — Disconnect & reconnect (`disconnect` → `reconnect`)

```powershell
'{"id":"3","stage":"disconnect"}' | Set-Content -Encoding utf8 (Join-Path $dir 'run.json')
# Wait for latest-report.txt, then:
'{"id":"4","stage":"reconnect"}' | Set-Content -Encoding utf8 (Join-Path $dir 'run.json')
```

Verifies `Session::disconnect` halts all callbacks and transitions to `SessionState::Disconnected`,
and that an explicit `Bridge::connect` reconnects cleanly and invalidates stale `EntityHandle`s
from the previous session.

---

### Stage 4 — Clean shutdown (`shutdown`)

```powershell
'{"id":"5","stage":"shutdown"}' | Set-Content -Encoding utf8 (Join-Path $dir 'run.json')
```

Disconnects any open session and exits the watcher thread so a fresh DLL load can attach cleanly.

> **Re-injection after Java helper changes:** If any file in `java/src/*.java` was modified and
> recompiled, restart Minecraft before loading the new DLL. HotSpot keeps bootstrap helper classes
> loaded for the lifetime of the JVM, and `mc-bridge` intentionally rejects mismatched builds via
> its build-hash check (`BridgeError::UnsupportedEnvironment`).

---

## 4. Reading reports

For each command `<id>`, the harness writes atomically to `%MC_BRIDGE_INGAME_DIR%` (or
`%TEMP%\mc-bridge-ingame`):

- `report-<id>.json` and `latest-report.json`
- `report-<id>.txt` and `latest-report.txt`

Any failed check sets `"overall": "fail"`. Every `skip` includes an explicit reason.
