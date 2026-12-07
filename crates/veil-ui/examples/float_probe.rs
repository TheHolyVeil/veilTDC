//! Test client for floating windows: opens a parent toplevel, then a dialog
//! (xdg_toplevel with a parent) and a fixed-size window.
//! `WAYLAND_DISPLAY=wayland-veil-0 cargo run -p veil-ui --example float_probe`

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shell::{
        xdg::{
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_output, wl_shm, wl_surface},
    Connection, QueueHandle,
};

struct Probe {
    registry: RegistryState,
    output: OutputState,
    shm: Shm,
    pool: SlotPool,
    windows: Vec<(Window, u32, u32, u32, bool)>, // window, w, h, colour, drawn
}

impl Probe {
    fn draw(&mut self, i: usize) {
        let (w, h, colour) = (self.windows[i].1, self.windows[i].2, self.windows[i].3);
        let (buffer, canvas) = self
            .pool
            .create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888)
            .expect("buffer");
        for px in canvas.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&colour.to_le_bytes());
        }
        let win = &self.windows[i].0;
        buffer.attach_to(win.wl_surface()).expect("attach");
        win.wl_surface().damage_buffer(0, 0, w as i32, h as i32);
        win.commit();
        self.windows[i].4 = true;
    }
}

impl CompositorHandler for Probe {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}
impl OutputHandler for Probe {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}
impl ShmHandler for Probe {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}
impl WindowHandler for Probe {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        std::process::exit(0)
    }
    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        window: &Window,
        _: WindowConfigure,
        _: u32,
    ) {
        if let Some(i) = self
            .windows
            .iter()
            .position(|w| w.0.wl_surface() == window.wl_surface())
        {
            if !self.windows[i].4 {
                self.draw(i);
            }
        }
    }
}
impl ProvidesRegistryState for Probe {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState];
}
smithay_client_toolkit::delegate_dispatch2!(Probe);
smithay_client_toolkit::delegate_registry!(Probe);

fn main() {
    let conn = Connection::connect_to_env().expect("no compositor");
    let (globals, mut queue) = registry_queue_init(&conn).expect("registry");
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).expect("compositor");
    let xdg = XdgShell::bind(&globals, &qh).expect("xdg_shell");
    let shm = Shm::bind(&globals, &qh).expect("shm");
    let pool = SlotPool::new(2 * 1024 * 1024, &shm).expect("pool");
    let mut app = Probe {
        registry: RegistryState::new(&globals),
        output: OutputState::new(&globals, &qh),
        shm,
        pool,
        windows: Vec::new(),
    };

    let mk = |title: &str| {
        let surface = compositor.create_surface(&qh);
        let w = xdg.create_window(surface, WindowDecorations::RequestServer, &qh);
        w.set_title(title);
        w.set_app_id("veil.float_probe");
        w
    };

    let parent = mk("probe parent");
    parent.commit();
    app.windows.push((parent, 700, 500, 0xff30_4060, false));
    for _ in 0..30 {
        queue.blocking_dispatch(&mut app).unwrap();
        if app.windows[0].4 {
            break;
        }
    }

    // A dialog: names the parent, so it must float, centred over it.
    let dialog = mk("probe dialog");
    dialog.set_parent(Some(&app.windows[0].0));
    dialog.commit();
    app.windows.push((dialog, 360, 180, 0xff60_3040, false));

    // A fixed-size window: min == max, so it must float too.
    let fixed = mk("probe fixed");
    fixed.set_min_size(Some((300, 200)));
    fixed.set_max_size(Some((300, 200)));
    fixed.commit();
    app.windows.push((fixed, 300, 200, 0xff40_6030, false));

    // An ordinary-looking window whose app id is on the built-in float list.
    let mixer = mk("probe mixer");
    mixer.set_app_id("pavucontrol");
    mixer.commit();
    app.windows.push((mixer, 500, 300, 0xff30_5050, false));

    loop {
        queue.blocking_dispatch(&mut app).expect("dispatch");
    }
}
