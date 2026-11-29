# In-game test harness (`tests/ingame-harness`)

`tests/ingame-harness` builds a standalone Windows x64 `cdylib` (`mc_bridge_ingame_harness.dll`,
`publish = false`) that exercises every operation in `spec/api/*.md` and `spec/core/threading.md`
inside a running Minecraft Java 21 client across all ten configurations:

- Minecraft `1.21` × Standard (`none`, `fabric`, `forge`) × Lunar (`none`, `fabric`)
- Minecraft `1.21.11` × Standard (`none`, `fabric`, `forge`) × Lunar (`none`, `fabric`)

> **Safety rule:** Test exclusively in a solo world or on a local dedicated server. Never connect to
> a public server with the test agent loaded.

## 1. Build the agent DLL

```powershell
cargo build --manifest-path tests/ingame-harness/Cargo.toml --target-dir target --release --locked
```

Output: `target/release/mc_bridge_ingame_harness.dll` (or `target/debug/mc_bridge_ingame_harness.dll`).

## 2. Launch and inject

1. Launch the target Minecraft profile **normally** (no `-agentpath`, no extra JVM arguments).
2. Stay on the **title screen**.
3. Inject `mc_bridge_ingame_harness.dll` into the `javaw.exe` / `java.exe` process using an external
   Windows DLL injector (not shipped in this repository).
4. `DllMain` (`DLL_PROCESS_ATTACH`) starts a background watcher thread without blocking under the
   OS loader lock.

## 3. Drive the test stages via `run.json`

By default, the agent watches `%TEMP%\mc-bridge-ingame\run.json` (override with environment
variable `MC_BRIDGE_INGAME_DIR` set before client launch). Each command must use a new `"id"` value.

### Stage 1 — Title screen (`title_screen`)

On the Minecraft title screen:

```powershell
$dir = Join-Path $env:TEMP 'mc-bridge-ingame'
New-Item -ItemType Directory -Force -Path $dir | Out-Null
'{"id":"1","stage":"title_screen"}' | Set-Content -Encoding utf8 (Join-Path $dir 'run.json')
```

Verifies: `Bridge::connect`, `environment`, `state`, `user`, `in_world == false`,
`run_on_game_thread`, `screen`, `options`/`set_gamma` (restored), `right_click_delay`, `miss_time`,
`tick_scale`/`set_tick_scale`, `subscribe_ticks` (20 ± 1 Hz at scale 1, faster at scale 2, stops on
unsubscribe), `subscribe_pre_tick`/`subscribe_frames` silent out of world, `input`/`set_key`, and
`Ok(None)` for all 37 world-scoped operations.

### Stage 2 — In world (`in_world`)

Join a solo world or local dedicated server, close any GUI screen, then run:

```powershell
'{"id":"2","stage":"in_world","chat":true}' | Set-Content -Encoding utf8 (Join-Path $dir 'run.json')
```

Set `"chat":false` to explicitly skip `send_chat` (recorded as `skip` with reason; no silent skips).
Verifies every player, world, inventory, actions, input, client-state, threading-hook (pre-tick
before `MovePlayer`, tick after, `Frame.partial_tick` in `[0, 1)`, 20 ± 1 Hz at scale 1, scale 2),
and packet-hook (`Hold` + `release_held` on `MovePlayer`, `EntityMotion`/`EntityPosition`
subscription + unsubscribe) capability with effect checks and state restoration.

### Stage 3 — Disconnect & reconnect (`disconnect` → `reconnect`)

```powershell
'{"id":"3","stage":"disconnect"}' | Set-Content -Encoding utf8 (Join-Path $dir 'run.json')
# Wait for latest-report.txt, then:
'{"id":"4","stage":"reconnect"}' | Set-Content -Encoding utf8 (Join-Path $dir 'run.json')
```

Verifies `Session::disconnect` stops all callbacks, transitions to `Disconnected`, and that an
explicit `Bridge::connect` reconnects cleanly and invalidates stale `EntityHandle`s from the prior
session.

### Stage 4 — Clean shutdown & re-injection (`shutdown`)

```powershell
'{"id":"5","stage":"shutdown"}' | Set-Content -Encoding utf8 (Join-Path $dir 'run.json')
```

Disconnects any open session and exits the watcher thread so a fresh DLL injection (e.g. after
rebuilding) can attach cleanly. If a Java helper in `java/src/*.java` changed, restart the game before
re-injecting: the JVM keeps the old helper classes, and mc-bridge refuses them.

## 4. Read the reports

For every command `<id>`, the agent writes atomically to `%MC_BRIDGE_INGAME_DIR%` (or
`%TEMP%\mc-bridge-ingame`):

- `report-<id>.json` and `latest-report.json`
- `report-<id>.txt` and `latest-report.txt`

Any failed capability sets `"overall": "fail"` and fails the run. Every `skip` carries an explicit
reason.

## 5. Offline bytecode & version-discrimination check

Before running in-game checks, verify the 10-configuration host and version-discriminating JAR
audit:

```powershell
.\tests\java21-host\run.ps1 -JavaHome 'C:\path\to\jdk-21' -HookProof `
    -HookArtifacts "1.21/standard/none=$env:APPDATA\.minecraft\versions\1.21\1.21.jar", `
                   "1.21.11/standard/none=$env:APPDATA\.minecraft\versions\1.21.11\1.21.11.jar"
```
