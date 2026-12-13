use mc_bridge::{
    Bridge, BridgeError, ClickAction, Direction, EntityHandle, Frame, GameTick, Hand, Hit, Key,
    PacketDecision, PacketEvent, PacketKind, Session, SessionState, Vec3,
};
use std::{
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(all(windows, not(test)))]
static STARTED: AtomicBool = AtomicBool::new(false);
#[cfg_attr(test, allow(dead_code))]
static STOP: AtomicBool = AtomicBool::new(false);

#[cfg(all(windows, not(test)))]
mod win32 {
    use std::ffi::c_void;
    unsafe extern "system" {
        pub fn DisableThreadLibraryCalls(hinst: *mut c_void) -> i32;
        pub fn CreateThread(
            attrs: *mut c_void,
            stack: usize,
            start: unsafe extern "system" fn(*mut c_void) -> u32,
            param: *mut c_void,
            flags: u32,
            tid: *mut u32,
        ) -> *mut c_void;
        pub fn CloseHandle(handle: *mut c_void) -> i32;
    }
}

/// # Safety
/// Invoked by the Windows loader on `DLL_PROCESS_ATTACH` / `DLL_PROCESS_DETACH` with a valid module handle.
#[cfg(all(windows, not(test)))]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(
    hinst: *mut std::ffi::c_void,
    reason: u32,
    _reserved: *mut std::ffi::c_void,
) -> i32 {
    const DLL_PROCESS_ATTACH: u32 = 1;
    const DLL_PROCESS_DETACH: u32 = 0;
    match reason {
        DLL_PROCESS_ATTACH => {
            unsafe { win32::DisableThreadLibraryCalls(hinst) };
            if !STARTED.swap(true, Ordering::SeqCst) {
                let handle = unsafe {
                    win32::CreateThread(
                        std::ptr::null_mut(),
                        0,
                        worker_entry,
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null_mut(),
                    )
                };
                if !handle.is_null() {
                    unsafe { win32::CloseHandle(handle) };
                }
            }
            1
        }
        DLL_PROCESS_DETACH => {
            STOP.store(true, Ordering::SeqCst);
            1
        }
        _ => 1,
    }
}

#[cfg(all(windows, not(test)))]
unsafe extern "system" fn worker_entry(_: *mut std::ffi::c_void) -> u32 {
    let _ = std::panic::catch_unwind(watcher_loop);
    0
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Stage {
    Connect,
    TitleScreen,
    InWorld,
    Disconnect,
    Reconnect,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Command {
    id: String,
    stage: Stage,
    chat: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CapStatus {
    Pass,
    Fail,
    Skip,
}

impl CapStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Skip => "skip",
        }
    }
}

#[derive(Debug, Clone)]
struct CapResult {
    capability: &'static str,
    status: CapStatus,
    detail: String,
}

#[cfg_attr(test, allow(dead_code))]
#[derive(Default)]
struct AgentState {
    session: Option<Arc<Session>>,
    stale_handle: Option<EntityHandle>,
}

struct Report {
    id: String,
    stage: String,
    environment: String,
    results: Vec<CapResult>,
}

impl Report {
    fn new(id: &str, stage: &str, environment: String) -> Self {
        Self {
            id: id.to_owned(),
            stage: stage.to_owned(),
            environment,
            results: Vec::new(),
        }
    }

    fn pass(&mut self, capability: &'static str, detail: impl Into<String>) {
        self.results.push(CapResult {
            capability,
            status: CapStatus::Pass,
            detail: detail.into(),
        });
    }

    fn fail(&mut self, capability: &'static str, detail: impl Into<String>) {
        self.results.push(CapResult {
            capability,
            status: CapStatus::Fail,
            detail: detail.into(),
        });
    }

    fn skip(&mut self, capability: &'static str, reason: impl Into<String>) {
        let reason = reason.into();
        assert!(!reason.is_empty(), "silent skip forbidden for {capability}");
        self.results.push(CapResult {
            capability,
            status: CapStatus::Skip,
            detail: reason,
        });
    }

    fn check(&mut self, capability: &'static str, outcome: std::result::Result<String, String>) {
        match outcome {
            Ok(detail) => self.pass(capability, detail),
            Err(err) => self.fail(capability, err),
        }
    }

    fn counts(&self) -> (usize, usize, usize) {
        let mut pass = 0;
        let mut fail = 0;
        let mut skip = 0;
        for r in &self.results {
            match r.status {
                CapStatus::Pass => pass += 1,
                CapStatus::Fail => fail += 1,
                CapStatus::Skip => skip += 1,
            }
        }
        (pass, fail, skip)
    }

    fn to_json(&self) -> String {
        let (pass, fail, skip) = self.counts();
        let overall = if fail == 0 { "pass" } else { "fail" };
        let profile = if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        };
        let mut out = String::new();
        let _ = writeln!(out, "{{");
        let _ = writeln!(out, "  \"id\": \"{}\",", json_escape(&self.id));
        let _ = writeln!(out, "  \"stage\": \"{}\",", json_escape(&self.stage));
        let _ = writeln!(out, "  \"overall\": \"{overall}\",");
        let _ = writeln!(
            out,
            "  \"environment\": \"{}\",",
            json_escape(&self.environment)
        );
        let _ = writeln!(
            out,
            "  \"build\": {{\"crate_version\": \"{}\", \"target\": \"{}-{}\", \"profile\": \"{profile}\"}},",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::ARCH,
            std::env::consts::OS
        );
        let _ = writeln!(
            out,
            "  \"summary\": {{\"pass\": {pass}, \"fail\": {fail}, \"skip\": {skip}}},",
        );
        let _ = writeln!(out, "  \"results\": [");
        for (i, item) in self.results.iter().enumerate() {
            let comma = if i + 1 < self.results.len() { "," } else { "" };
            let _ = writeln!(
                out,
                "    {{\"capability\": \"{}\", \"status\": \"{}\", \"detail\": \"{}\"}}{comma}",
                json_escape(item.capability),
                item.status.as_str(),
                json_escape(&item.detail)
            );
        }
        let _ = writeln!(out, "  ]");
        let _ = writeln!(out, "}}");
        out
    }

    fn to_text(&self) -> String {
        let (pass, fail, skip) = self.counts();
        let overall = if fail == 0 { "PASS" } else { "FAIL" };
        let mut out = String::new();
        let _ = writeln!(
            out,
            "[{overall}] id={} stage={} env={} pass={pass} fail={fail} skip={skip}",
            self.id, self.stage, self.environment
        );
        for item in &self.results {
            let _ = writeln!(
                out,
                "  {:<4} {:<30} {}",
                item.status.as_str().to_uppercase(),
                item.capability,
                item.detail
            );
        }
        out
    }
}

#[cfg_attr(test, allow(dead_code))]
fn work_dir() -> PathBuf {
    if let Ok(dir) = env::var("MC_BRIDGE_INGAME_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    env::temp_dir().join("mc-bridge-ingame")
}

#[cfg_attr(test, allow(dead_code))]
fn watcher_loop() {
    let dir = work_dir();
    let _ = fs::create_dir_all(&dir);
    let cmd_path = dir.join("run.json");
    let mut state = AgentState::default();
    let mut last_id = String::new();

    while !STOP.load(Ordering::SeqCst) {
        if let Ok(raw) = fs::read_to_string(&cmd_path) {
            match parse_command(&raw) {
                Ok(cmd) if cmd.id != last_id => {
                    last_id = cmd.id.clone();
                    let stop_after = cmd.stage == Stage::Shutdown;
                    let report = execute_command(&mut state, &cmd);
                    write_reports(&dir, &report);
                    if stop_after {
                        STOP.store(true, Ordering::SeqCst);
                        break;
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    if last_id != raw {
                        last_id = raw;
                        let mut report = Report::new("parse-error", "invalid", "unknown".into());
                        report.fail("command_parse", err);
                        write_reports(&dir, &report);
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(100));
    }
    if let Some(session) = state.session.take() {
        let _ = session.disconnect();
    }
}

fn write_reports(dir: &Path, report: &Report) {
    let json = report.to_json();
    let txt = report.to_text();
    let safe_id: String = report
        .id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let _ = write_atomic(&dir.join(format!("report-{safe_id}.json")), &json);
    let _ = write_atomic(&dir.join(format!("report-{safe_id}.txt")), &txt);
    let _ = write_atomic(&dir.join("latest-report.json"), &json);
    let _ = write_atomic(&dir.join("latest-report.txt"), &txt);
}

fn write_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    fs::write(&tmp, contents)?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path)
}

#[cfg_attr(test, allow(dead_code))]
fn execute_command(state: &mut AgentState, cmd: &Command) -> Report {
    let stage_name = match cmd.stage {
        Stage::Connect => "connect",
        Stage::TitleScreen => "title_screen",
        Stage::InWorld => "in_world",
        Stage::Disconnect => "disconnect",
        Stage::Reconnect => "reconnect",
        Stage::Shutdown => "shutdown",
    };

    if matches!(
        cmd.stage,
        Stage::Connect | Stage::TitleScreen | Stage::InWorld
    ) && state.session.is_none()
    {
        match unsafe { Bridge::connect() } {
            Ok(session) => state.session = Some(Arc::new(session)),
            Err(err) => {
                let mut report = Report::new(&cmd.id, stage_name, "unconnected".into());
                report.fail("Bridge::connect", err.to_string());
                return report;
            }
        }
    }

    let env_label = state
        .session
        .as_ref()
        .map(|s| s.environment().to_string())
        .unwrap_or_else(|| "disconnected".to_owned());
    let mut report = Report::new(&cmd.id, stage_name, env_label);

    match cmd.stage {
        Stage::Connect => {
            if let Some(session) = state.session.as_ref() {
                run_session_basics(session, &mut report);
            }
        }
        Stage::TitleScreen => {
            if let Some(session) = state.session.as_ref() {
                run_title_screen(session, &mut report);
            }
        }
        Stage::InWorld => {
            if let Some(session) = state.session.as_ref() {
                run_in_world(session, state.stale_handle, cmd.chat, &mut report);
                if let Ok(Some(players)) = session.player() {
                    state.stale_handle = Some(players.entity.handle);
                }
            }
        }
        Stage::Disconnect => {
            run_disconnect(state, &mut report);
        }
        Stage::Reconnect => {
            if let Some(prev) = state.session.take() {
                let _ = prev.disconnect();
            }
            match unsafe { Bridge::connect() } {
                Ok(session) => {
                    let session = Arc::new(session);
                    report.pass(
                        "Bridge::connect(reconnect)",
                        session.environment().to_string(),
                    );
                    run_session_basics(&session, &mut report);
                    let ticks = Arc::new(AtomicUsize::new(0));
                    let ticks_cb = ticks.clone();
                    match session.subscribe_ticks(move |_| {
                        ticks_cb.fetch_add(1, Ordering::SeqCst);
                    }) {
                        Ok(sub) => {
                            thread::sleep(Duration::from_millis(250));
                            let n = ticks.load(Ordering::SeqCst);
                            let _ = sub.unsubscribe();
                            if n >= 1 {
                                report.pass("reconnect.subscribe_ticks", format!("{n} ticks"));
                            } else {
                                report.fail("reconnect.subscribe_ticks", "0 ticks observed");
                            }
                        }
                        Err(err) => report.fail("reconnect.subscribe_ticks", err.to_string()),
                    }
                    if let Some(old_handle) = state.stale_handle {
                        match session.entity(old_handle) {
                            Ok(None) => report
                                .pass("entity(stale_handle_after_reconnect)", "returned Ok(None)"),
                            Ok(Some(_)) => report.fail(
                                "entity(stale_handle_after_reconnect)",
                                "stale handle resolved after reconnect",
                            ),
                            Err(err) => {
                                report.fail("entity(stale_handle_after_reconnect)", err.to_string())
                            }
                        }
                    } else {
                        report.skip(
                            "entity(stale_handle_after_reconnect)",
                            "no previous in-world handle captured yet",
                        );
                    }
                    state.session = Some(session);
                }
                Err(err) => report.fail("Bridge::connect(reconnect)", err.to_string()),
            }
        }
        Stage::Shutdown => {
            if let Some(session) = state.session.take() {
                match session.disconnect() {
                    Ok(()) => report.pass("Session::disconnect(shutdown)", "clean"),
                    Err(err) => report.fail("Session::disconnect(shutdown)", err.to_string()),
                }
            } else {
                report.pass("Session::disconnect(shutdown)", "no open session");
            }
        }
    }
    report
}

#[cfg_attr(test, allow(dead_code))]
fn run_session_basics(session: &Session, report: &mut Report) {
    report.check(
        "Session::state",
        if session.state() == SessionState::Connected {
            Ok("Connected".into())
        } else {
            Err(format!("expected Connected, got {:?}", session.state()))
        },
    );
    report.pass("Session::environment", session.environment().to_string());
    report.check(
        "Session::user",
        session.user().map_err(|e| e.to_string()).and_then(|u| {
            if u.name.is_empty() || u.uuid == 0 {
                Err(format!("unexpected empty user info: {u:?}"))
            } else {
                Ok(format!("{} ({:#034x})", u.name, u.uuid))
            }
        }),
    );
    report.check(
        "Session::run_on_game_thread",
        session
            .run_on_game_thread(|| 1234_u32)
            .map_err(|e| e.to_string())
            .and_then(|v| {
                if v == 1234 {
                    Ok("cross-thread + inline ok".into())
                } else {
                    Err("wrong value".into())
                }
            }),
    );
}

#[cfg_attr(test, allow(dead_code))]
fn run_title_screen(session: &Arc<Session>, report: &mut Report) {
    run_session_basics(session, report);
    match session.in_world() {
        Ok(false) => report.pass("Session::in_world(out)", "false"),
        Ok(true) => {
            report.fail(
                "Session::in_world(out)",
                "expected false on title screen, got true",
            );
            return;
        }
        Err(err) => {
            report.fail("Session::in_world(out)", err.to_string());
            return;
        }
    }

    report.check(
        "screen(title)",
        session
            .screen()
            .map(|s| format!("{s:?}"))
            .map_err(|e| e.to_string()),
    );

    // Options / gamma + restore
    report.check(
        "options+set_gamma",
        (|| {
            let orig = session.options().map_err(|e| e.to_string())?;
            session.set_gamma(2.5).map_err(|e| e.to_string())?;
            let updated = session.options().map_err(|e| e.to_string())?;
            let _ = session.set_gamma(orig.gamma);
            if (updated.gamma - 2.5).abs() > 1e-6 {
                return Err(format!("expected gamma 2.5, got {}", updated.gamma));
            }
            expect_invalid("set_gamma(-1)", session.set_gamma(-1.0))?;
            Ok(format!("restored gamma={}", orig.gamma))
        })(),
    );

    // right_click_delay & miss_time (atomic within one game-thread task to avoid tick races)
    report.check(
        "right_click_delay",
        (|| {
            let s = session.clone();
            let orig = session
                .run_on_game_thread(move || {
                    let orig = s.right_click_delay().map_err(|e| e.to_string())?;
                    s.set_right_click_delay(4).map_err(|e| e.to_string())?;
                    let v = s.right_click_delay().map_err(|e| e.to_string())?;
                    let _ = s.set_right_click_delay(orig);
                    if v != 4 {
                        return Err(format!("expected 4, got {v}"));
                    }
                    Ok(orig)
                })
                .map_err(|e| e.to_string())??;
            expect_invalid(
                "set_right_click_delay(-1)",
                session.set_right_click_delay(-1),
            )?;
            Ok(format!("orig={orig}"))
        })(),
    );
    report.check(
        "miss_time(title)",
        (|| {
            let s = session.clone();
            let orig = session
                .run_on_game_thread(move || {
                    let orig = s.miss_time().map_err(|e| e.to_string())?;
                    s.set_miss_time(7).map_err(|e| e.to_string())?;
                    let v = s.miss_time().map_err(|e| e.to_string())?;
                    let _ = s.set_miss_time(orig);
                    if v != 7 {
                        return Err(format!("expected 7, got {v}"));
                    }
                    Ok(orig)
                })
                .map_err(|e| e.to_string())??;
            expect_invalid("set_miss_time(-1)", session.set_miss_time(-1))?;
            Ok(format!("orig={orig}"))
        })(),
    );

    // Ticks on title screen (warmup >= 500ms, measure >= 2s for 20 +- 1 Hz at scale 1, faster at scale 2, silent pre/frame).
    report.check(
        "ticks_title_screen",
        (|| {
            session.set_tick_scale(1.0).map_err(|e| e.to_string())?;
            let count = Arc::new(AtomicUsize::new(0));
            let count_cb = count.clone();
            let pre_count = Arc::new(AtomicUsize::new(0));
            let pre_cb = pre_count.clone();
            let frame_count = Arc::new(AtomicUsize::new(0));
            let frame_cb = frame_count.clone();
            let t_sub = session
                .subscribe_ticks(move |_| {
                    count_cb.fetch_add(1, Ordering::SeqCst);
                })
                .map_err(|e| e.to_string())?;
            let p_sub = session
                .subscribe_pre_tick(move || {
                    pre_cb.fetch_add(1, Ordering::SeqCst);
                })
                .map_err(|e| e.to_string())?;
            let f_sub = session
                .subscribe_frames(move |_| {
                    frame_cb.fetch_add(1, Ordering::SeqCst);
                })
                .map_err(|e| e.to_string())?;

            // Warmup after installing all hooks before opening the cadence measurement window.
            thread::sleep(Duration::from_millis(500));
            count.store(0, Ordering::SeqCst);

            let start = Instant::now();
            thread::sleep(Duration::from_millis(2000));
            let ticks1 = count.load(Ordering::SeqCst);
            let elapsed1 = start.elapsed().as_secs_f64();
            let hz1 = ticks1 as f64 / elapsed1;
            let pre = pre_count.load(Ordering::SeqCst);
            let frm = frame_count.load(Ordering::SeqCst);
            let _ = p_sub.unsubscribe();
            let _ = f_sub.unsubscribe();

            session.set_tick_scale(2.0).map_err(|e| e.to_string())?;
            let s2 = session.tick_scale().map_err(|e| e.to_string())?;
            thread::sleep(Duration::from_millis(300));
            count.store(0, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(500));
            let half_hz2 = count.load(Ordering::SeqCst);
            let _ = session.set_tick_scale(1.0);
            let s1 = session.tick_scale().map_err(|e| e.to_string())?;
            let _ = t_sub.unsubscribe();
            count.store(0, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(200));
            let after_unsub = count.load(Ordering::SeqCst);
            if (s2 - 2.0).abs() > 1e-6 || (s1 - 1.0).abs() > 1e-6 {
                return Err(format!("tick_scale readback mismatch: s2={s2}, s1={s1}"));
            }
            expect_invalid("set_tick_scale(0)", session.set_tick_scale(0.0))?;
            expect_invalid("set_tick_scale(NaN)", session.set_tick_scale(f32::NAN))?;
            if !(19.0..=21.0).contains(&hz1) {
                return Err(format!(
                    "expected 20+-1 ticks/s at scale 1, got {hz1:.2}/s ({ticks1} in {elapsed1:.3}s)"
                ));
            }
            if pre != 0 || frm != 0 {
                return Err(format!("pre={pre}, frame={frm} fired out of world"));
            }
            if half_hz2 < 15 {
                return Err(format!(
                    "expected ~20 ticks in 0.5s at scale 2, got {half_hz2}"
                ));
            }
            if after_unsub != 0 {
                return Err(format!("{after_unsub} ticks after unsubscribe"));
            }
            Ok(format!(
                "scale1={hz1:.2}/s ({ticks1} ticks), scale2_500ms={half_hz2}"
            ))
        })(),
    );

    // Input on title screen
    report.check(
        "input(title)",
        (|| {
            let keys = session.input().map_err(|e| e.to_string())?;
            // No swap offhand binding before 1.9.
            let expected = if is_legacy(session) { 19 } else { 20 };
            if keys.len() != expected {
                return Err(format!("expected {expected} bindings, got {}", keys.len()));
            }
            let _ = session
                .physical_key(Key::Attack)
                .map_err(|e| e.to_string())?;
            session
                .set_key(Key::Sneak, true)
                .map_err(|e| e.to_string())?;
            let down = session
                .input()
                .map_err(|e| e.to_string())?
                .into_iter()
                .find(|(k, _)| *k == Key::Sneak)
                .map(|(_, d)| d)
                .unwrap_or(false);
            let _ = session.set_key(Key::Sneak, false);
            if !down {
                return Err("set_key(Sneak, true) not reflected".into());
            }
            session.click_key(Key::Sneak).map_err(|e| e.to_string())?;
            expect_invalid("click_key(Hotbar(9))", session.click_key(Key::Hotbar(9)))?;
            Ok(format!("{expected} keys + set_key + click_key reflected"))
        })(),
    );

    // Out-of-world Ok(None) checks
    let pos = mc_bridge::BlockPos { x: 0, y: 64, z: 0 };
    let v0 = Vec3 {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };
    let oow_checks: [(&str, mc_bridge::Result<bool>); 35] = [
        ("player", session.player().map(|o| o.is_none())),
        (
            "set_rotation",
            session
                .set_rotation(mc_bridge::Rotation {
                    yaw: 0.0,
                    pitch: 0.0,
                })
                .map(|o| o.is_none()),
        ),
        ("turn", session.turn(1.0, 1.0).map(|o| o.is_none())),
        (
            "set_velocity",
            session.set_velocity(v0).map(|o| o.is_none()),
        ),
        (
            "set_position",
            session.set_position(v0).map(|o| o.is_none()),
        ),
        (
            "set_on_ground",
            session.set_on_ground(true).map(|o| o.is_none()),
        ),
        (
            "set_sprinting",
            session.set_sprinting(false).map(|o| o.is_none()),
        ),
        (
            "set_sneaking",
            session.set_sneaking(false).map(|o| o.is_none()),
        ),
        ("respawn", session.respawn().map(|o| o.is_none())),
        ("world", session.world().map(|o| o.is_none())),
        ("entities", session.entities().map(|o| o.is_none())),
        ("hit", session.hit().map(|o| o.is_none())),
        ("block", session.block(pos).map(|o| o.is_none())),
        ("blocks", session.blocks(pos, 1).map(|o| o.is_none())),
        (
            "raycast",
            session.raycast(v0, v0, true, false).map(|o| o.is_none()),
        ),
        ("tab", session.tab().map(|o| o.is_none())),
        ("inventory", session.inventory().map(|o| o.is_none())),
        (
            "select_hotbar_slot",
            session.select_hotbar_slot(0).map(|o| o.is_none()),
        ),
        ("menu", session.menu().map(|o| o.is_none())),
        (
            "click_slot",
            session
                .click_slot(0, 0, ClickAction::Pickup)
                .map(|o| o.is_none()),
        ),
        ("drop", Session::drop(session, false).map(|o| o.is_none())),
        ("attack", session.attack(1).map(|o| o.is_none())),
        (
            "use_item",
            session.use_item(Hand::Main).map(|o| o.is_none()),
        ),
        (
            "use_on",
            session
                .use_on(
                    Hand::Main,
                    Hit::Block {
                        pos,
                        face: Direction::Up,
                        location: v0,
                        inside: false,
                    },
                )
                .map(|o| o.is_none()),
        ),
        ("release_use", session.release_use().map(|o| o.is_none())),
        (
            "interact",
            session.interact(1, Hand::Main).map(|o| o.is_none()),
        ),
        (
            "start_destroy",
            session
                .start_destroy(pos, Direction::Up)
                .map(|o| o.is_none()),
        ),
        (
            "continue_destroy",
            session
                .continue_destroy(pos, Direction::Up)
                .map(|o| o.is_none()),
        ),
        ("stop_destroy", session.stop_destroy().map(|o| o.is_none())),
        (
            "destroy_progress",
            session.destroy_progress().map(|o| o.is_none()),
        ),
        ("swing", session.swing(Hand::Main).map(|o| o.is_none())),
        ("camera", session.camera().map(|o| o.is_none())),
        ("effects", session.effects().map(|o| o.is_none())),
        ("attributes", session.attributes().map(|o| o.is_none())),
        (
            "item_cooldown",
            session.item_cooldown().map(|o| o.is_none()),
        ),
    ];
    let mut oow_failed = Vec::new();
    for (name, res) in oow_checks {
        match res {
            Ok(true) => {}
            Ok(false) => oow_failed.push(format!("{name}: expected None, got Some")),
            Err(err) => oow_failed.push(format!("{name}: {err}")),
        }
    }
    match session.set_attribute("minecraft:movement_speed", 0.1) {
        Ok(None) => {}
        other => oow_failed.push(format!("set_attribute: {other:?}")),
    }
    match session.send_chat("hi".to_owned()) {
        Ok(None) => {}
        other => oow_failed.push(format!("send_chat: {other:?}")),
    }
    if oow_failed.is_empty() {
        report.pass(
            "out_of_world(Ok(None))",
            "all 37 world-scoped ops returned Ok(None)",
        );
    } else {
        report.fail("out_of_world(Ok(None))", oow_failed.join("; "));
    }
}

#[cfg_attr(test, allow(dead_code))]
fn run_in_world(
    session: &Arc<Session>,
    stale_handle: Option<EntityHandle>,
    enable_chat: bool,
    report: &mut Report,
) {
    run_session_basics(session, report);
    match session.in_world() {
        Ok(true) => report.pass("Session::in_world(in)", "true"),
        Ok(false) => {
            report.fail("Session::in_world(in)", "expected true in world, got false");
            return;
        }
        Err(err) => {
            report.fail("Session::in_world(in)", err.to_string());
            return;
        }
    }

    let snap = match session.player() {
        Ok(Some(p)) => {
            if (0..=20).contains(&p.food) && (0.0..=1.0).contains(&p.attack_strength) {
                report.pass(
                    "player()",
                    format!(
                        "id={} hp={} food={}",
                        p.entity.entity_id,
                        p.entity.health.unwrap_or(-1.0),
                        p.food
                    ),
                );
            } else {
                report.fail(
                    "player()",
                    format!("out-of-range food={} atk={}", p.food, p.attack_strength),
                );
            }
            p
        }
        Ok(None) => {
            report.fail("player()", "returned Ok(None) while in world");
            return;
        }
        Err(err) => {
            report.fail("player()", err.to_string());
            return;
        }
    };

    // Player mutations + restore (atomic within one game-thread task to avoid tick physics/decay)
    report.check(
        "set_rotation+turn",
        (|| {
            let s = session.clone();
            session
                .run_on_game_thread(move || {
                    let orig = s
                        .player()
                        .map_err(|e| e.to_string())?
                        .ok_or("missing player")?
                        .entity
                        .rotation;
                    let target = mc_bridge::Rotation {
                        yaw: orig.yaw + 15.0,
                        pitch: 12.5,
                    };
                    s.set_rotation(target)
                        .map_err(|e| e.to_string())?
                        .ok_or("set_rotation returned None")?;
                    let after = s
                        .player()
                        .map_err(|e| e.to_string())?
                        .ok_or("missing player")?;
                    if (after.entity.rotation.yaw - target.yaw).abs() > 0.01
                        || (after.entity.rotation.pitch - target.pitch).abs() > 0.01
                    {
                        let _ = s.set_rotation(orig);
                        return Err(format!("rotation mismatch: {:?}", after.entity.rotation));
                    }
                    if is_legacy(&s) {
                        let _ = s.set_rotation(orig);
                        return expect_absent("turn", s.turn(10.0, 0.0));
                    }
                    s.turn(10.0, 0.0)
                        .map_err(|e| e.to_string())?
                        .ok_or("turn returned None")?;
                    let after_turn = s
                        .player()
                        .map_err(|e| e.to_string())?
                        .ok_or("missing player after turn")?;
                    let _ = s.set_rotation(orig);
                    if (after_turn.entity.rotation.yaw - target.yaw).abs() <= 0.5 {
                        return Err(format!(
                            "turn did not change yaw: {:?}",
                            after_turn.entity.rotation
                        ));
                    }
                    Ok::<_, String>(())
                })
                .map_err(|e| e.to_string())??;
            expect_invalid(
                "set_rotation(pitch=95)",
                session.set_rotation(mc_bridge::Rotation {
                    yaw: 0.0,
                    pitch: 95.0,
                }),
            )?;
            expect_invalid("turn(NaN)", session.turn(f64::NAN, 0.0))?;
            Ok("verified & restored".into())
        })(),
    );

    report.check(
        "set_position+velocity+ground+sprint+sneak",
        (|| {
            let s = session.clone();
            session
                .run_on_game_thread(move || {
                    let cur = s
                        .player()
                        .map_err(|e| e.to_string())?
                        .ok_or("missing player")?;
                    let orig_pos = cur.entity.position;
                    let orig_vel = cur.entity.velocity;
                    let orig_ground = cur.entity.on_ground;
                    let orig_sprint = cur.entity.sprinting;
                    let shifted = Vec3 {
                        x: orig_pos.x,
                        y: orig_pos.y + 0.05,
                        z: orig_pos.z,
                    };
                    s.set_position(shifted)
                        .map_err(|e| e.to_string())?
                        .ok_or("set_position returned None")?;
                    let p2 = s.player().map_err(|e| e.to_string())?.ok_or("none")?;
                    let _ = s.set_position(orig_pos);
                    if (p2.entity.position.y - shifted.y).abs() > 0.01 {
                        return Err(format!("set_position mismatch: {:?}", p2.entity.position));
                    }
                    s.set_velocity(Vec3 {
                        x: 0.0,
                        y: 0.25,
                        z: 0.0,
                    })
                    .map_err(|e| e.to_string())?
                    .ok_or("set_velocity returned None")?;
                    let p_vel = s.player().map_err(|e| e.to_string())?.ok_or("none")?;
                    let _ = s.set_velocity(orig_vel);
                    if p_vel.entity.velocity.y <= 0.1 {
                        return Err(format!(
                            "set_velocity mismatch: {:?}",
                            p_vel.entity.velocity
                        ));
                    }
                    s.set_on_ground(!orig_ground)
                        .map_err(|e| e.to_string())?
                        .ok_or("set_on_ground returned None")?;
                    let _ = s.set_on_ground(orig_ground);
                    s.set_sprinting(!orig_sprint)
                        .map_err(|e| e.to_string())?
                        .ok_or("set_sprinting returned None")?;
                    let _ = s.set_sprinting(orig_sprint);
                    Ok::<_, String>(())
                })
                .map_err(|e| e.to_string())??;
            session
                .set_sneaking(true)
                .map_err(|e| e.to_string())?
                .ok_or("set_sneaking returned None")?;
            thread::sleep(Duration::from_millis(120));
            let p_sneak = session.player().map_err(|e| e.to_string())?.ok_or("none")?;
            let _ = session.set_sneaking(false);
            if !p_sneak.entity.sneaking {
                return Err("set_sneaking(true) did not produce sneaking within 120ms".into());
            }
            expect_invalid(
                "set_position(NaN)",
                session.set_position(Vec3 {
                    x: f64::NAN,
                    y: 0.0,
                    z: 0.0,
                }),
            )?;
            expect_invalid(
                "set_velocity(Inf)",
                session.set_velocity(Vec3 {
                    x: 0.0,
                    y: f64::INFINITY,
                    z: 0.0,
                }),
            )?;
            Ok("position, velocity, ground, sprint, sneak verified".into())
        })(),
    );

    report.check(
        "miss_time(in_world)",
        (|| {
            let s = session.clone();
            let orig = session
                .run_on_game_thread(move || {
                    let orig = s.miss_time().map_err(|e| e.to_string())?;
                    s.set_miss_time(7).map_err(|e| e.to_string())?;
                    let v = s.miss_time().map_err(|e| e.to_string())?;
                    let _ = s.set_miss_time(orig);
                    if v != 7 {
                        return Err(format!("expected 7, got {v}"));
                    }
                    Ok(orig)
                })
                .map_err(|e| e.to_string())??;
            Ok(format!("orig={orig}"))
        })(),
    );

    if snap.entity.alive {
        report.check(
            "respawn(alive_guard)",
            expect_invalid("respawn(alive)", session.respawn()).map(|()| "InvalidArgument".into()),
        );
    } else {
        report.check(
            "respawn(dead)",
            session
                .respawn()
                .map(|r| format!("{r:?}"))
                .map_err(|e| e.to_string()),
        );
    }

    // World & entities
    report.check(
        "world+entities+entity+hit+block+blocks+raycast+tab",
        (|| {
            let w = session
                .world()
                .map_err(|e| e.to_string())?
                .ok_or("no world")?;
            let ents = session
                .entities()
                .map_err(|e| e.to_string())?
                .ok_or("no ents")?;
            if !ents.iter().any(|e| e.entity_id == snap.entity.entity_id) {
                return Err("local player missing from entities()".into());
            }
            let resolved = session
                .entity(snap.entity.handle)
                .map_err(|e| e.to_string())?
                .ok_or("entity(player_handle) returned None")?;
            if resolved.uuid != snap.entity.uuid {
                return Err("entity() uuid mismatch".into());
            }
            if let Some(old) = stale_handle
                && old.generation() != w.generation
                && session.entity(old).map_err(|e| e.to_string())?.is_some()
            {
                return Err("stale generation handle resolved".into());
            }
            let _ = session
                .hit()
                .map_err(|e| e.to_string())?
                .ok_or("hit none")?;
            let feet = mc_bridge::BlockPos {
                x: snap.entity.position.x.floor() as i32,
                y: snap.entity.position.y.floor() as i32 - 1,
                z: snap.entity.position.z.floor() as i32,
            };
            let _ = session
                .block(feet)
                .map_err(|e| e.to_string())?
                .ok_or("block none")?;
            let cube = session
                .blocks(feet, 1)
                .map_err(|e| e.to_string())?
                .ok_or("blocks none")?;
            if cube.len() != 27 {
                return Err(format!("expected 27 blocks, got {}", cube.len()));
            }
            expect_invalid("blocks(r=33)", session.blocks(feet, 33))?;
            let eye = Vec3 {
                x: snap.entity.position.x,
                y: snap.entity.position.y + f64::from(snap.entity.eye_height),
                z: snap.entity.position.z,
            };
            let down = Vec3 {
                x: eye.x,
                y: eye.y - 5.0,
                z: eye.z,
            };
            let _ = session
                .raycast(eye, down, true, true)
                .map_err(|e| e.to_string())?
                .ok_or("raycast none")?;
            expect_invalid(
                "raycast(NaN)",
                session.raycast(
                    Vec3 {
                        x: f64::NAN,
                        y: 0.0,
                        z: 0.0,
                    },
                    down,
                    true,
                    false,
                ),
            )?;
            let tab = session
                .tab()
                .map_err(|e| e.to_string())?
                .ok_or("tab none")?;
            Ok(format!(
                "dim={} ents={} tab={}",
                w.dimension,
                ents.len(),
                tab.len()
            ))
        })(),
    );

    // Inventory & menu & screen
    report.check(
        "inventory+hotbar+menu+click_slot+screen+drop",
        (|| {
            let inv = session
                .inventory()
                .map_err(|e| e.to_string())?
                .ok_or("inv none")?;
            let orig_slot = inv.selected_hotbar_slot;
            let next_slot = (orig_slot + 1) % 9;
            session
                .select_hotbar_slot(next_slot)
                .map_err(|e| e.to_string())?;
            let inv2 = session
                .inventory()
                .map_err(|e| e.to_string())?
                .ok_or("inv2 none")?;
            let _ = session.select_hotbar_slot(orig_slot);
            if inv2.selected_hotbar_slot != next_slot {
                return Err(format!("slot did not change to {next_slot}"));
            }
            expect_invalid("select_hotbar_slot(9)", session.select_hotbar_slot(9))?;
            let menu = session
                .menu()
                .map_err(|e| e.to_string())?
                .ok_or("menu none")?;
            expect_invalid(
                "click_slot(-1)",
                session.click_slot(-1, 0, ClickAction::Pickup),
            )?;
            // Click first slot twice (pickup + put back) to stay non-destructive.
            if !menu.slots.is_empty() {
                session
                    .click_slot(0, 0, ClickAction::Pickup)
                    .map_err(|e| e.to_string())?;
                session
                    .click_slot(0, 0, ClickAction::Pickup)
                    .map_err(|e| e.to_string())?;
            }
            let scr = session.screen().map_err(|e| e.to_string())?;
            // Select an empty hotbar slot if present before testing drop(false).
            if let Some(empty_idx) = (0..9).find(|&i| inv.main[i].is_none()) {
                session
                    .select_hotbar_slot(empty_idx as u8)
                    .map_err(|e| e.to_string())?;
                Session::drop(session, false).map_err(|e| e.to_string())?;
                let _ = session.select_hotbar_slot(orig_slot);
            } else {
                Session::drop(session, false).map_err(|e| e.to_string())?;
            }
            Ok(format!("slots={} screen={scr:?}", menu.slots.len()))
        })(),
    );

    // Actions (combat, use, destroy, swing)
    report.check(
        "actions(swing+destroy+use+attack+interact)",
        (|| {
            session.swing(Hand::Main).map_err(|e| e.to_string())?;
            let feet = mc_bridge::BlockPos {
                x: snap.entity.position.x.floor() as i32,
                y: snap.entity.position.y.floor() as i32 - 1,
                z: snap.entity.position.z.floor() as i32,
            };
            session
                .start_destroy(feet, Direction::Up)
                .map_err(|e| e.to_string())?;
            session
                .continue_destroy(feet, Direction::Up)
                .map_err(|e| e.to_string())?;
            let prog = session
                .destroy_progress()
                .map_err(|e| e.to_string())?
                .ok_or("progress none")?;
            session.stop_destroy().map_err(|e| e.to_string())?;
            session.use_item(Hand::Main).map_err(|e| e.to_string())?;
            session.release_use().map_err(|e| e.to_string())?;
            expect_invalid("use_on(Miss)", session.use_on(Hand::Main, Hit::Miss))?;
            session
                .use_on(
                    Hand::Main,
                    Hit::Block {
                        pos: feet,
                        face: Direction::Up,
                        location: Vec3 {
                            x: f64::from(feet.x) + 0.5,
                            y: f64::from(feet.y) + 1.0,
                            z: f64::from(feet.z) + 0.5,
                        },
                        inside: false,
                    },
                )
                .map_err(|e| e.to_string())?;
            expect_invalid("attack(invalid)", session.attack(i32::MIN))?;
            expect_invalid("interact(invalid)", session.interact(i32::MIN, Hand::Main))?;
            Ok(format!("destroy_progress={prog}"))
        })(),
    );

    match session.entities() {
        Ok(Some(ents)) => {
            if let Some(other) = ents
                .into_iter()
                .find(|e| e.entity_id != snap.entity.entity_id && e.alive)
            {
                report.check(
                    "attack+interact(live_entity)",
                    (|| {
                        session
                            .interact(other.entity_id, Hand::Main)
                            .map_err(|e| e.to_string())?;
                        session.attack(other.entity_id).map_err(|e| e.to_string())?;
                        Ok(format!("target entity_id={}", other.entity_id))
                    })(),
                );
            } else {
                report.skip(
                    "attack+interact(live_entity)",
                    "no other live entity tracked in current world",
                );
            }
        }
        Ok(None) => report.fail(
            "attack+interact(live_entity)",
            "entities() returned Ok(None) while in world",
        ),
        Err(err) => report.fail("attack+interact(live_entity)", err.to_string()),
    }

    // Client state (camera, effects, attributes, cooldown, options, tick_scale, chat)
    report.check(
        "client_state(camera+effects+attributes+cooldown+tick_scale)",
        (|| {
            let fov = if is_legacy(session) {
                expect_absent("camera", session.camera())?;
                f32::NAN
            } else {
                let cam = session
                    .camera()
                    .map_err(|e| e.to_string())?
                    .ok_or("camera none")?;
                if !cam.fov_degrees.is_finite() {
                    return Err("non-finite camera fov".into());
                }
                cam.fov_degrees
            };
            let effs = session
                .effects()
                .map_err(|e| e.to_string())?
                .ok_or("effects none")?;
            let attrs = session
                .attributes()
                .map_err(|e| e.to_string())?
                .ok_or("attrs none")?;
            if let Some(speed) = attrs.iter().find(|a| a.id == "minecraft:movement_speed") {
                session
                    .set_attribute("minecraft:movement_speed", speed.base + 0.01)
                    .map_err(|e| e.to_string())?;
                let after = session
                    .attributes()
                    .map_err(|e| e.to_string())?
                    .ok_or("attrs2 none")?;
                let _ = session.set_attribute("minecraft:movement_speed", speed.base);
                let updated = after
                    .iter()
                    .find(|a| a.id == "minecraft:movement_speed")
                    .ok_or("missing movement_speed")?;
                if (updated.base - (speed.base + 0.01)).abs() > 1e-6 {
                    return Err("set_attribute did not update base".into());
                }
            }
            expect_invalid(
                "set_attribute(NaN)",
                session.set_attribute("minecraft:movement_speed", f64::NAN),
            )?;
            let cd = session
                .item_cooldown()
                .map_err(|e| e.to_string())?
                .ok_or("cd none")?;
            if !(0.0..=1.0).contains(&cd) {
                return Err(format!("cooldown out of [0,1]: {cd}"));
            }
            Ok(format!(
                "fov={} effects={} attrs={}",
                fov,
                effs.len(),
                attrs.len()
            ))
        })(),
    );

    if enable_chat {
        report.check(
            "send_chat",
            (|| {
                expect_invalid("send_chat(empty)", session.send_chat(String::new()))?;
                expect_invalid("send_chat(nl)", session.send_chat("a\nb".into()))?;
                session
                    .send_chat("[mc-bridge] ingame check".to_owned())
                    .map_err(|e| e.to_string())?;
                Ok("sent local marker".into())
            })(),
        );
    } else {
        report.skip("send_chat", "chat=false in run.json");
    }

    // Threading hooks + packet hooks (PreTick before MovePlayer, Tick after; Frame in [0,1); Hold/release_held)
    report.check(
        "threading_hooks(pre_tick+ticks+frames+cadence)",
        (|| {
            session.set_tick_scale(1.0).map_err(|e| e.to_string())?;
            let trace = Arc::new(Mutex::new(Vec::<&'static str>::new()));
            let t_pre = trace.clone();
            let t_tick = trace.clone();
            let t_pkt = trace.clone();
            let frames = Arc::new(Mutex::new(Vec::<f32>::new()));
            let f_cb = frames.clone();
            let tick_count = Arc::new(AtomicUsize::new(0));
            let tc_cb = tick_count.clone();

            let p_sub = session
                .subscribe_pre_tick(move || t_pre.lock().unwrap().push("pre"))
                .map_err(|e| e.to_string())?;
            let pkt_sub = session
                .subscribe_packets(&[PacketKind::MovePlayer], move |_| {
                    t_pkt.lock().unwrap().push("move_player");
                    PacketDecision::Pass
                })
                .map_err(|e| e.to_string())?;
            let t_sub = session
                .subscribe_ticks(move |_: GameTick| {
                    tc_cb.fetch_add(1, Ordering::SeqCst);
                    t_tick.lock().unwrap().push("tick");
                })
                .map_err(|e| e.to_string())?;
            let f_sub = session
                .subscribe_frames(move |f: Frame| {
                    f_cb.lock().unwrap().push(f.partial_tick);
                })
                .map_err(|e| e.to_string())?;

            // Warmup after installing all hooks before measuring cadence and frame/packet order.
            thread::sleep(Duration::from_millis(500));
            trace.lock().unwrap().clear();
            frames.lock().unwrap().clear();

            // Nudge rotation slightly so LocalPlayer.sendPosition sends a MovePlayer packet.
            let orig_rot = snap.entity.rotation;
            let _ = session.set_rotation(mc_bridge::Rotation {
                yaw: orig_rot.yaw + 0.5,
                pitch: orig_rot.pitch,
            });
            tick_count.store(0, Ordering::SeqCst);
            let start = Instant::now();
            thread::sleep(Duration::from_millis(2000));
            let ticks1 = tick_count.load(Ordering::SeqCst);
            let elapsed1 = start.elapsed().as_secs_f64();
            let hz1 = ticks1 as f64 / elapsed1;
            let _ = session.set_rotation(orig_rot);

            let snapshot_trace = trace.lock().unwrap().clone();
            let snapshot_frames = frames.lock().unwrap().clone();

            // Verify set_tick_scale(2.0) roughly doubles tick rate, then restore.
            session.set_tick_scale(2.0).map_err(|e| e.to_string())?;
            thread::sleep(Duration::from_millis(300));
            tick_count.store(0, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(500));
            let half_hz2 = tick_count.load(Ordering::SeqCst);
            let _ = session.set_tick_scale(1.0);

            if let Some(err) = p_sub.take_error() {
                return Err(format!("pre_tick sub error: {err}"));
            }
            if let Some(err) = pkt_sub.take_error() {
                return Err(format!("packet sub error: {err}"));
            }
            if let Some(err) = t_sub.take_error() {
                return Err(format!("tick sub error: {err}"));
            }
            if let Some(err) = f_sub.take_error() {
                return Err(format!("frame sub error: {err}"));
            }

            let _ = p_sub.unsubscribe();
            let _ = pkt_sub.unsubscribe();
            let _ = t_sub.unsubscribe();
            let _ = f_sub.unsubscribe();

            if !(19.0..=21.0).contains(&hz1) {
                return Err(format!(
                    "expected 20+-1 ticks/s at scale 1, got {hz1:.2}/s ({ticks1} in {elapsed1:.3}s)"
                ));
            }
            if half_hz2 < 15 {
                return Err(format!(
                    "expected ~20 ticks in 0.5s at scale 2, got {half_hz2}"
                ));
            }
            if snapshot_frames.is_empty() {
                return Err("empty frames".into());
            }
            if let Some(bad) = snapshot_frames.iter().find(|&&p| !(0.0..1.0).contains(&p)) {
                return Err(format!(
                    "invalid frame partial_tick={bad} (len={})",
                    snapshot_frames.len()
                ));
            }
            let ordered = snapshot_trace.iter().enumerate().any(|(p, &ev)| {
                if ev != "pre" {
                    return false;
                }
                let Some(tick_rel) = snapshot_trace[p + 1..].iter().position(|&e| e == "tick")
                else {
                    return false;
                };
                snapshot_trace[p + 1..p + 1 + tick_rel].contains(&"move_player")
            });
            if !ordered {
                return Err(format!(
                    "missing/out-of-order pre -> move_player -> tick: {snapshot_trace:?}"
                ));
            }
            Ok(format!(
                "scale1={hz1:.2}/s ({ticks1} ticks) scale2_500ms={half_hz2} frames={}",
                snapshot_frames.len()
            ))
        })(),
    );

    report.check(
        "packets(Hold+release_held+EntityMotion+EntityPosition)",
        (|| {
            expect_invalid(
                "subscribe_packets(&[])",
                session.subscribe_packets(&[], |_| PacketDecision::Pass),
            )?;
            let mut kinds = vec![PacketKind::MovePlayer];
            if is_legacy(session) {
                for kind in [PacketKind::EntityMotion, PacketKind::EntityPosition] {
                    expect_absent(
                        &format!("subscribe_packets({kind:?})"),
                        session.subscribe_packets(&[kind], |_| PacketDecision::Pass),
                    )?;
                }
            } else {
                kinds.extend([PacketKind::EntityMotion, PacketKind::EntityPosition]);
            }
            let held_count = Arc::new(AtomicUsize::new(0));
            let held_cb = held_count.clone();
            let p_sub = session
                .subscribe_packets(&kinds, move |ev| match ev {
                    PacketEvent::MovePlayer { .. } => {
                        held_cb.fetch_add(1, Ordering::SeqCst);
                        PacketDecision::Hold
                    }
                    _ => PacketDecision::Pass,
                })
                .map_err(|e| e.to_string())?;
            let orig_rot = snap.entity.rotation;
            let _ = session.set_rotation(mc_bridge::Rotation {
                yaw: orig_rot.yaw + 1.0,
                pitch: orig_rot.pitch,
            });
            let deadline = Instant::now() + Duration::from_millis(500);
            while held_count.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(25));
            }
            let held = held_count.load(Ordering::SeqCst);
            let _ = session.set_rotation(orig_rot);
            session
                .release_held(PacketKind::MovePlayer)
                .map_err(|e| e.to_string())?;
            if let Some(err) = p_sub.take_error() {
                return Err(format!("packet sub error: {err}"));
            }
            p_sub.unsubscribe().map_err(|e| e.to_string())?;
            if held == 0 {
                return Err("no MovePlayer packet observed while held".into());
            }
            Ok(format!("held_and_released={held}"))
        })(),
    );
}

#[cfg_attr(test, allow(dead_code))]
fn run_disconnect(state: &mut AgentState, report: &mut Report) {
    let Some(session) = state.session.take() else {
        report.fail("Session::disconnect", "no active session");
        return;
    };
    let ticks = Arc::new(AtomicUsize::new(0));
    let ticks_cb = ticks.clone();
    let sub = session.subscribe_ticks(move |_| {
        ticks_cb.fetch_add(1, Ordering::SeqCst);
    });
    match sub {
        Ok(sub) => {
            thread::sleep(Duration::from_millis(150));
            let before = ticks.load(Ordering::SeqCst);
            match session.disconnect() {
                Ok(()) => {
                    ticks.store(0, Ordering::SeqCst);
                    thread::sleep(Duration::from_millis(250));
                    let after = ticks.load(Ordering::SeqCst);
                    let post_user = session.user();
                    drop(sub);
                    if after != 0 {
                        report.fail(
                            "Session::disconnect",
                            format!("{after} callbacks arrived after disconnect"),
                        );
                    } else if !matches!(post_user, Err(BridgeError::Disconnected))
                        || session.state() != SessionState::Disconnected
                    {
                        report.fail(
                            "Session::disconnect",
                            "session remained usable after disconnect",
                        );
                    } else {
                        report.pass(
                            "Session::disconnect",
                            format!("ticks_before={before}, ticks_after=0, Disconnected"),
                        );
                    }
                }
                Err(err) => report.fail("Session::disconnect", err.to_string()),
            }
        }
        Err(err) => report.fail("Session::disconnect", format!("subscribe_ticks: {err}")),
    }
}

/// Minecraft 1.7.10 to 1.8.9 (no offhand, camera or packet hook validation).
#[cfg_attr(test, allow(dead_code))]
fn is_legacy(session: &Session) -> bool {
    matches!(
        session.environment().minecraft_version.as_str(),
        "1.7.10" | "1.8" | "1.8.9"
    )
}

#[cfg_attr(test, allow(dead_code))]
fn expect_invalid<T: std::fmt::Debug>(
    label: &str,
    res: mc_bridge::Result<T>,
) -> std::result::Result<(), String> {
    match res {
        Err(BridgeError::InvalidArgument { .. }) => Ok(()),
        other => Err(format!("{label}: expected InvalidArgument, got {other:?}")),
    }
}

/// Expects `BridgeError::Mapping` for a symbol the running version lacks.
#[cfg_attr(test, allow(dead_code))]
fn expect_absent<T: std::fmt::Debug>(
    label: &str,
    res: mc_bridge::Result<T>,
) -> std::result::Result<(), String> {
    match res {
        Err(error @ BridgeError::Mapping { .. })
            if error.to_string().contains("does not exist in") =>
        {
            Ok(())
        }
        other => Err(format!(
            "{label}: expected an absent mapping, got {other:?}"
        )),
    }
}

fn parse_command(raw: &str) -> std::result::Result<Command, String> {
    let raw = raw.trim_start_matches('\u{feff}');
    let id = json_field(raw, "id").ok_or_else(|| "missing required field \"id\"".to_owned())?;
    let stage_str =
        json_field(raw, "stage").ok_or_else(|| "missing required field \"stage\"".to_owned())?;
    let stage = match stage_str.as_str() {
        "connect" => Stage::Connect,
        "title_screen" => Stage::TitleScreen,
        "in_world" => Stage::InWorld,
        "disconnect" => Stage::Disconnect,
        "reconnect" => Stage::Reconnect,
        "shutdown" => Stage::Shutdown,
        other => return Err(format!("unknown stage {other:?}")),
    };
    let chat = matches!(json_field(raw, "chat").as_deref(), Some("true"));
    Ok(Command { id, stage, chat })
}

fn json_field(raw: &str, key: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let needle = format!("\"{key}\"");
    let needle_bytes = needle.as_bytes();
    let mut i = 0;
    while i + needle_bytes.len() <= bytes.len() {
        if bytes[i..].starts_with(needle_bytes) {
            let mut j = i + needle_bytes.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes.get(j) == Some(&b':') {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if bytes.get(j) == Some(&b'"') {
                    j += 1;
                    let mut out = Vec::new();
                    while j < bytes.len() {
                        match bytes[j] {
                            b'\\' => {
                                j += 1;
                                if let Some(&esc) = bytes.get(j) {
                                    out.push(esc);
                                    j += 1;
                                }
                            }
                            b'"' => return String::from_utf8(out).ok(),
                            b => {
                                out.push(b);
                                j += 1;
                            }
                        }
                    }
                    return None;
                }
                let start = j;
                while j < bytes.len()
                    && !matches!(bytes[j], b',' | b'}' | b' ' | b'\n' | b'\r' | b'\t')
                {
                    j += 1;
                }
                if j > start {
                    return std::str::from_utf8(&bytes[start..j])
                        .ok()
                        .map(str::to_owned);
                }
            }
        }
        i += 1;
    }
    None
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_commands_and_rejects_invalid() {
        assert_eq!(
            parse_command(r#"{"id":"1","stage":"title_screen"}"#).unwrap(),
            Command {
                id: "1".into(),
                stage: Stage::TitleScreen,
                chat: false
            }
        );
        assert_eq!(
            parse_command(r#"{"id": 42, "stage": "in_world", "chat": true}"#).unwrap(),
            Command {
                id: "42".into(),
                stage: Stage::InWorld,
                chat: true
            }
        );
        assert_eq!(
            parse_command("\u{feff}{\"id\":\"é-1\",\"stage\":\"title_screen\"}").unwrap(),
            Command {
                id: "é-1".into(),
                stage: Stage::TitleScreen,
                chat: false
            }
        );
        assert!(parse_command(r#"{"stage":"in_world"}"#).is_err());
        assert!(parse_command(r#"{"id":"1","stage":"unknown"}"#).is_err());
    }

    #[test]
    fn report_status_fails_on_any_failed_capability_and_forbids_silent_skips() {
        let mut r = Report::new("1", "in_world", "1.21".into());
        r.pass("user", "ok");
        r.skip("attack", "no live target");
        assert_eq!(r.counts().1, 0);
        r.fail("player", "boom");
        assert_eq!(r.counts().1, 1);
        let json = r.to_json();
        assert!(json.contains("\"overall\": \"fail\""));
        assert!(json.contains("\"skip\": 1"));

        let dir = env::temp_dir().join(format!("mc-bridge-ingame-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        write_reports(&dir, &r);
        let text = fs::read_to_string(dir.join("report-1.txt")).unwrap();
        assert!(text.contains("[FAIL] id=1 stage=in_world"));
        assert!(dir.join("report-1.json").exists());
        assert!(dir.join("latest-report.json").exists());
        assert!(dir.join("latest-report.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
