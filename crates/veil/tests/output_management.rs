//! `wlr-output-management` end to end: a real Wayland client binds the global,
//! builds configurations and applies them against the real compositor.
//!
//! There is no output thread here (no DRM), so the test plays that part:
//! it takes the plan the compositor queued, and answers with the head list a
//! real output thread would publish. What this checks is the part nothing
//! else does: the protocol conversation itself (serials, mode objects,
//! enable_head, apply / test, succeeded / failed / cancelled).

use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use veil_host::output_management::{HeadInfo, ModeInfo};
use veil_host::{Host, HostConfig, InputCmd, ShellOptions};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::{event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1,
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
};

static COUNTER: AtomicU32 = AtomicU32::new(0);
/// The compositor's plan slot is process-wide: one test at a time owns it.
static PLAN_SLOT: std::sync::Mutex<()> = std::sync::Mutex::new(());

// ─── the compositor ──────────────────────────────────────────────────────────

struct Env {
    host: Host,
    socket: PathBuf,
    dir: PathBuf,
}

fn start() -> Option<Env> {
    let rt = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())?;
    let tag = format!(
        "veil-om-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let dir = rt.join(&tag);
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = HostConfig {
        socket_name: format!("wayland-{tag}"),
        width: 1920,
        height: 1080,
        fps: 10,
        // Keep the supervised launcher and every optional shell process out.
        spawn: Some(vec!["true".to_string()]),
        bar: veil_config::BarConfig {
            shell: false,
            ..Default::default()
        },
        notify: veil_config::NotifyConfig {
            shell: false,
            ..Default::default()
        },
        polkit: veil_config::PolkitConfig { shell: false },
        idle: veil_config::IdleConfig {
            enabled: false,
            lid_action: veil_config::LidAction::Nothing,
            ..Default::default()
        },
        shell: ShellOptions {
            ipc_socket: Some(dir.join("ipc.sock")),
            shell_exe: Some(PathBuf::from(env!("CARGO_BIN_EXE_veil"))),
            trusted_namespaces: vec![],
        },
        ..HostConfig::default()
    };
    let socket = rt.join(&cfg.socket_name);
    let host = Host::spawn(cfg).expect("spawn compositor");
    Some(Env { host, socket, dir })
}

impl Drop for Env {
    fn drop(&mut self) {
        self.host.stop();
        std::thread::sleep(Duration::from_millis(300));
        let _ = std::fs::remove_dir_all(&self.dir);
        let _ = std::fs::remove_file(&self.socket);
        let mut lock = self.socket.clone().into_os_string();
        lock.push(".lock");
        let _ = std::fs::remove_file(lock);
    }
}

fn mode(w: i32, h: i32, mhz: i32, preferred: bool) -> ModeInfo {
    ModeInfo {
        width: w,
        height: h,
        refresh_mhz: mhz,
        preferred,
    }
}

/// What the output thread would report: eDP-1 left of DP-1, `dp_mode` current on DP-1.
fn heads(dp_mode: usize) -> Vec<HeadInfo> {
    let head = |name: &str, modes: Vec<ModeInfo>, current: usize| HeadInfo {
        name: name.into(),
        description: name.into(),
        make: String::new(),
        model: String::new(),
        phys_mm: (0, 0),
        modes,
        current,
        auto: 0,
        position: (0, 0), // the compositor fills this in from the layout
        gamma_size: 0,
    };
    vec![
        head("eDP-1", vec![mode(1920, 1080, 60_000, true)], 0),
        head(
            "DP-1",
            vec![
                mode(2560, 1440, 144_000, true),
                mode(2560, 1440, 59_951, false),
                mode(1920, 1080, 60_000, false),
            ],
            dp_mode,
        ),
    ]
}

fn publish(env: &Env, dp_mode: usize) {
    let sizes = vec![
        (1920, 1080),
        if dp_mode == 2 {
            (1920, 1080)
        } else {
            (2560, 1440)
        },
    ];
    env.host
        .send_input(InputCmd::SetMonitors {
            sizes,
            positions: vec![],
            refresh_mhz: 60_000,
            refresh_per_monitor: vec![60_000, 60_000],
        })
        .unwrap();
    env.host
        .send_input(InputCmd::SetHeads {
            heads: heads(dp_mode),
        })
        .unwrap();
}

// ─── the client ──────────────────────────────────────────────────────────────

struct ModeState {
    obj: ZwlrOutputModeV1,
    width: i32,
    height: i32,
    refresh: i32,
}

struct HeadState {
    obj: ZwlrOutputHeadV1,
    name: String,
    modes: Vec<ModeState>,
}

#[derive(Default)]
struct App {
    manager: Option<ZwlrOutputManagerV1>,
    serial: u32,
    heads: Vec<HeadState>,
    result: Option<&'static str>,
}

impl Dispatch<WlRegistry, ()> for App {
    fn event(
        app: &mut Self,
        reg: &WlRegistry,
        ev: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = ev
        {
            if interface == "zwlr_output_manager_v1" {
                app.manager =
                    Some(reg.bind::<ZwlrOutputManagerV1, _, _>(name, version.min(4), qh, ()));
            }
        }
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for App {
    fn event(
        app: &mut Self,
        _: &ZwlrOutputManagerV1,
        ev: zwlr_output_manager_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zwlr_output_manager_v1::Event::Head { head } => app.heads.push(HeadState {
                obj: head,
                name: String::new(),
                modes: Vec::new(),
            }),
            zwlr_output_manager_v1::Event::Done { serial } => app.serial = serial,
            _ => {}
        }
    }
    event_created_child!(App, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputHeadV1, ()> for App {
    fn event(
        app: &mut Self,
        head: &ZwlrOutputHeadV1,
        ev: zwlr_output_head_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            zwlr_output_head_v1::Event::Name { name } => {
                if let Some(h) = app.heads.iter_mut().find(|h| &h.obj == head) {
                    h.name = name;
                }
            }
            zwlr_output_head_v1::Event::Mode { mode } => {
                if let Some(h) = app.heads.iter_mut().find(|h| &h.obj == head) {
                    h.modes.push(ModeState {
                        obj: mode,
                        width: 0,
                        height: 0,
                        refresh: 0,
                    });
                }
            }
            zwlr_output_head_v1::Event::Finished => app.heads.retain(|h| &h.obj != head),
            _ => {}
        }
    }
    event_created_child!(App, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputModeV1, ()> for App {
    fn event(
        app: &mut Self,
        mode: &ZwlrOutputModeV1,
        ev: zwlr_output_mode_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(m) = app
            .heads
            .iter_mut()
            .flat_map(|h| h.modes.iter_mut())
            .find(|m| &m.obj == mode)
        else {
            return;
        };
        match ev {
            zwlr_output_mode_v1::Event::Size { width, height } => {
                (m.width, m.height) = (width, height);
            }
            zwlr_output_mode_v1::Event::Refresh { refresh } => m.refresh = refresh,
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, ()> for App {
    fn event(
        app: &mut Self,
        _: &ZwlrOutputConfigurationV1,
        ev: zwlr_output_configuration_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        app.result = Some(match ev {
            zwlr_output_configuration_v1::Event::Succeeded => "succeeded",
            zwlr_output_configuration_v1::Event::Failed => "failed",
            zwlr_output_configuration_v1::Event::Cancelled => "cancelled",
            _ => return,
        });
    }
}

impl Dispatch<ZwlrOutputConfigurationHeadV1, ()> for App {
    fn event(
        _: &mut Self,
        _: &ZwlrOutputConfigurationHeadV1,
        _: <ZwlrOutputConfigurationHeadV1 as Proxy>::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

struct Client {
    queue: EventQueue<App>,
    app: App,
}

impl Client {
    fn connect(env: &Env) -> Self {
        let deadline = Instant::now() + Duration::from_secs(5);
        let stream = loop {
            match UnixStream::connect(&env.socket) {
                Ok(s) => break s,
                Err(e) if Instant::now() > deadline => panic!("connect to the compositor: {e}"),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        let conn = Connection::from_socket(stream).expect("wayland connection");
        let mut queue = conn.new_event_queue::<App>();
        let qh = queue.handle();
        conn.display().get_registry(&qh, ());
        let mut app = App::default();
        queue.roundtrip(&mut app).expect("registry");
        Client { queue, app }
    }

    /// Dispatch until `done` holds or `within` passes.
    fn wait(&mut self, within: Duration, mut done: impl FnMut(&App) -> bool) -> bool {
        let end = Instant::now() + within;
        loop {
            self.queue.roundtrip(&mut self.app).expect("roundtrip");
            if done(&self.app) {
                return true;
            }
            if Instant::now() > end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn head(&self, name: &str) -> &HeadState {
        self.app
            .heads
            .iter()
            .find(|h| h.name == name)
            .unwrap_or_else(|| panic!("no head {name}"))
    }

    fn configuration(&self) -> ZwlrOutputConfigurationV1 {
        let qh = self.queue.handle();
        self.app
            .manager
            .as_ref()
            .expect("manager")
            .create_configuration(self.app.serial, &qh, ())
    }
}

/// Wait for the compositor to queue a plan, as the output thread would.
fn take_plan() -> Option<veil_host::output::DisplayPlan> {
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        if let Some(p) = veil_host::output::take_display_plan() {
            return Some(p);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

// ─── the test (one function: the plan slot is process-wide) ──────────────────

#[test]
fn a_client_can_list_test_apply_and_be_refused() {
    let _slot = PLAN_SLOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(env) = start() else {
        eprintln!("skipping: XDG_RUNTIME_DIR not set");
        return;
    };
    publish(&env, 0);
    let mut c = Client::connect(&env);
    assert!(
        c.wait(Duration::from_secs(5), |a| a.heads.len() == 2
            && a.serial > 0
            && a.heads.iter().all(|h| h.modes.iter().all(|m| m.width > 0))),
        "heads announced"
    );
    let dp = c.head("DP-1");
    assert_eq!(dp.modes.len(), 3);
    assert_eq!(
        (dp.modes[1].width, dp.modes[1].height, dp.modes[1].refresh),
        (2560, 1440, 59_951)
    );
    let (dp_obj, edp_obj) = (dp.obj.clone(), c.head("eDP-1").obj.clone());
    let slow_mode = dp.modes[1].obj.clone();
    let qh = c.queue.handle();

    // ── test: a valid configuration succeeds and changes nothing ────────────
    veil_host::output::take_display_plan();
    let cfg = c.configuration();
    let h = cfg.enable_head(&dp_obj, &qh, ());
    h.set_mode(&slow_mode);
    cfg.test();
    assert!(c.wait(Duration::from_secs(2), |a| a.result.is_some()));
    assert_eq!(c.app.result.take(), Some("succeeded"));
    assert!(
        veil_host::output::take_display_plan().is_none(),
        "`test` must not apply anything"
    );

    // ── refused: things this compositor cannot do ───────────────────────────
    for what in ["transform", "scale", "disable", "custom mode"] {
        let cfg = c.configuration();
        let h = cfg.enable_head(&dp_obj, &qh, ());
        match what {
            "transform" => h.set_transform(wayland_client::protocol::wl_output::Transform::_90),
            "scale" => h.set_scale(2.0),
            "disable" => cfg.disable_head(&edp_obj),
            _ => h.set_custom_mode(3840, 2160, 60_000),
        }
        cfg.apply();
        assert!(
            c.wait(Duration::from_secs(2), |a| a.result.is_some()),
            "{what}: no answer"
        );
        assert_eq!(
            c.app.result.take(),
            Some("failed"),
            "{what} must be refused"
        );
    }
    assert!(
        veil_host::output::take_display_plan().is_none(),
        "a refused configuration queues nothing"
    );

    // ── overlapping heads are refused ───────────────────────────────────────
    let cfg = c.configuration();
    cfg.enable_head(&edp_obj, &qh, ()).set_position(1000, 0);
    cfg.apply();
    assert!(c.wait(Duration::from_secs(2), |a| a.result.is_some()));
    assert_eq!(c.app.result.take(), Some("failed"));

    // ── apply: queued for the output thread, answered once it has switched ──
    let cfg = c.configuration();
    let h = cfg.enable_head(&dp_obj, &qh, ());
    h.set_mode(&slow_mode);
    cfg.apply();
    // Requests only leave the client when it flushes; a roundtrip also means
    // the compositor has handled the apply by the time it returns.
    c.queue.roundtrip(&mut c.app).expect("roundtrip");
    let plan = take_plan().expect("the compositor queued a plan");
    assert_eq!(
        plan.exact_modes.get("DP-1"),
        Some(&1),
        "the exact 59.951 Hz mode, not a whole-Hz guess"
    );
    assert_eq!(
        plan.exact_modes.get("eDP-1"),
        Some(&0),
        "the head it did not mention keeps its mode"
    );
    assert!(
        !c.wait(Duration::from_millis(300), |a| a.result.is_some()),
        "not answered before the display has switched"
    );
    publish(&env, 1); // the output thread switched and reports it
    assert!(
        c.wait(Duration::from_secs(3), |a| a.result.is_some()),
        "answered after the switch"
    );
    assert_eq!(c.app.result.take(), Some("succeeded"));

    // ── a configuration built before that change is out of date ─────────────
    assert!(
        c.wait(Duration::from_secs(3), |a| a
            .heads
            .iter()
            .any(|h| h.name == "DP-1" && h.modes.len() == 3)),
        "heads re-announced"
    );
    let stale_serial = c.app.serial;
    let cfg = c.configuration();
    publish(&env, 2); // the layout changes underneath it
    assert!(
        c.wait(Duration::from_secs(3), |a| a.serial != stale_serial),
        "a new serial"
    );
    cfg.enable_head(&c.head("DP-1").obj.clone(), &qh, ());
    cfg.apply();
    assert!(c.wait(Duration::from_secs(2), |a| a.result.is_some()));
    assert_eq!(c.app.result.take(), Some("cancelled"));
    veil_host::output::take_display_plan();
}

#[test]
fn an_apply_the_display_never_honours_fails_instead_of_hanging() {
    let _slot = PLAN_SLOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(env) = start() else {
        eprintln!("skipping: XDG_RUNTIME_DIR not set");
        return;
    };
    publish(&env, 0);
    let mut c = Client::connect(&env);
    assert!(c.wait(Duration::from_secs(5), |a| a.heads.len() == 2
        && a.serial > 0
        && a.heads.iter().all(|h| h.modes.iter().all(|m| m.width > 0))));
    let (dp_obj, slow) = (
        c.head("DP-1").obj.clone(),
        c.head("DP-1").modes[1].obj.clone(),
    );
    let qh = c.queue.handle();
    let cfg = c.configuration();
    cfg.enable_head(&dp_obj, &qh, ()).set_mode(&slow);
    cfg.apply();
    // Nobody switches the display. The compositor gives up on its own.
    assert!(
        c.wait(Duration::from_secs(8), |a| a.result.is_some()),
        "an unanswered apply must not hang forever"
    );
    assert_eq!(c.app.result.take(), Some("failed"));
    veil_host::output::take_display_plan();
}
