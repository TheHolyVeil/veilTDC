//! `wlr-gamma-control-unstable-v1`: night light (DankMaterialShell's night
//! mode, gammastep, wlsunset).
//!
//! The ramp is applied by the display hardware, not by our compositing: the
//! DRM backend writes it to the CRTC's gamma LUT, so it costs nothing per
//! frame and also tints the cursor. Data flow, like DPMS and the head list but
//! in the other direction: this module (compositor thread) ->
//! `output::queue_gamma` -> main loop -> `OutputBackend::set_gamma`.
//!
//! Rules from the protocol that are enforced here:
//! - one controller per output; a second `get_gamma_control` gets `failed`;
//! - the ramp is exactly `3 * gamma_size` native-endian u16 (red, green, blue);
//! - destroying the controller (or its client exiting) restores the identity
//!   ramp.
//!
//! Outputs the backend cannot set a ramp on (terminal mode, a CRTC reporting a
//! zero-length LUT) are never advertised: the global only exists while at
//! least one output has a LUT, and the others get `failed`.
//!
//! Not gated: any client that can reach the socket may bind this global, same
//! as screencopy and data-control. Privileged globals need a trust policy.

use super::*;
use std::io::{Read, Seek, SeekFrom};
use wayland_protocols_wlr::gamma_control::v1::server::{
    zwlr_gamma_control_manager_v1::{self, ZwlrGammaControlManagerV1},
    zwlr_gamma_control_v1::{self, ZwlrGammaControlV1},
};
use wayland_server::backend::GlobalId;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New};

const VERSION: u32 = 1;
/// Upper bound on a LUT length we will believe (real hardware: 256 to 4096).
const MAX_SIZE: u32 = 65_536;

#[derive(Default)]
pub struct GammaControlState {
    global: Option<GlobalId>,
    /// LUT length per monitor; 0 = cannot do gamma there.
    sizes: Vec<u32>,
    /// The live controller per monitor, if any.
    controllers: Vec<Option<ZwlrGammaControlV1>>,
}

impl GammaControlState {
    /// New per-monitor LUT lengths from the backend (every `SetHeads`).
    /// Creates the global on the first non-zero entry and removes it when
    /// none is left. A monitor whose size changed loses its controller.
    pub fn set_sizes(&mut self, dh: &DisplayHandle, sizes: Vec<u32>) {
        let sizes: Vec<u32> = sizes
            .into_iter()
            .map(|s| if s <= MAX_SIZE { s } else { 0 })
            .collect();
        self.controllers.resize(sizes.len(), None);
        for (i, c) in self.controllers.iter_mut().enumerate() {
            if self.sizes.get(i) != Some(&sizes[i]) {
                if let Some(old) = c.take() {
                    old.failed();
                }
            }
        }
        self.sizes = sizes;
        let any = self.sizes.iter().any(|&s| s > 0);
        match (any, self.global.is_some()) {
            (true, false) => {
                self.global =
                    Some(dh.create_global::<State, ZwlrGammaControlManagerV1, ()>(VERSION, ()));
            }
            (false, true) => {
                if let Some(g) = self.global.take() {
                    dh.remove_global::<State>(g);
                }
            }
            _ => {}
        }
    }
}

/// Decode `3 * size` native-endian u16 from the client's file. `None` for
/// anything that is not exactly that: wrong length, not a regular file (a
/// FIFO would block the compositor), or a short read.
fn read_ramp(fd: std::os::fd::OwnedFd, size: u32) -> Option<Vec<u16>> {
    let mut f = std::fs::File::from(fd);
    let want = u64::from(size) * 3 * 2;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.len() != want {
        return None;
    }
    f.seek(SeekFrom::Start(0)).ok()?;
    let mut bytes = vec![0u8; want as usize];
    f.read_exact(&mut bytes).ok()?;
    let (pairs, _) = bytes.as_chunks::<2>();
    Some(pairs.iter().map(|b| u16::from_ne_bytes(*b)).collect())
}

impl GlobalDispatch<ZwlrGammaControlManagerV1, (), State> for State {
    fn bind(
        _state: &mut State,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrGammaControlManagerV1>,
        (): &(),
        data_init: &mut DataInit<'_, State>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrGammaControlManagerV1, (), State> for State {
    fn request(
        state: &mut State,
        _client: &Client,
        _manager: &ZwlrGammaControlManagerV1,
        request: zwlr_gamma_control_manager_v1::Request,
        (): &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, State>,
    ) {
        if let zwlr_gamma_control_manager_v1::Request::GetGammaControl { id, output } = request {
            let mon = Output::from_resource(&output)
                .and_then(|o| state.layer_outputs.iter().position(|x| *x == o));
            let gc = &mut state.gamma;
            let size = mon.and_then(|m| gc.sizes.get(m).copied()).unwrap_or(0);
            let busy = mon.is_some_and(|m| {
                gc.controllers
                    .get(m)
                    .is_some_and(|c| c.as_ref().is_some_and(wayland_server::Resource::is_alive))
            });
            let ctl = data_init.init(id, mon.unwrap_or(usize::MAX));
            match mon {
                Some(m) if size > 0 && !busy => {
                    ctl.gamma_size(size);
                    gc.controllers[m] = Some(ctl);
                }
                _ => ctl.failed(),
            }
        }
    }
}

impl Dispatch<ZwlrGammaControlV1, usize, State> for State {
    fn request(
        state: &mut State,
        _client: &Client,
        ctl: &ZwlrGammaControlV1,
        request: zwlr_gamma_control_v1::Request,
        &mon: &usize,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, State>,
    ) {
        let gc = &mut state.gamma;
        // Only the live controller may act; a `failed` one is inert.
        if gc.controllers.get(mon).and_then(|c| c.as_ref()) != Some(ctl) {
            return;
        }
        if let zwlr_gamma_control_v1::Request::SetGamma { fd } = request {
            if let Some(ramp) = read_ramp(fd, gc.sizes[mon]) {
                crate::output::queue_gamma(mon, Some(ramp));
            } else {
                // The protocol's answer to a bad table: the controller is dead.
                gc.controllers[mon] = None;
                ctl.failed();
                crate::output::queue_gamma(mon, None);
            }
        }
    }

    fn destroyed(
        state: &mut State,
        _client: wayland_server::backend::ClientId,
        ctl: &ZwlrGammaControlV1,
        &mon: &usize,
    ) {
        let gc = &mut state.gamma;
        if gc.controllers.get(mon).and_then(|c| c.as_ref()) == Some(ctl) {
            gc.controllers[mon] = None;
            crate::output::queue_gamma(mon, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::OwnedFd;

    fn file_with(bytes: &[u8]) -> OwnedFd {
        let mut f = tempfile_in_tmp();
        f.write_all(bytes).unwrap();
        OwnedFd::from(f)
    }

    fn tempfile_in_tmp() -> std::fs::File {
        let p = std::env::temp_dir().join(format!(
            "veil-gamma-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let f = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&p)
            .unwrap();
        let _ = std::fs::remove_file(&p);
        f
    }

    #[test]
    fn a_ramp_of_exactly_three_channels_is_decoded() {
        let ramp: Vec<u16> = (0..12).map(|i| i * 1000).collect();
        let bytes: Vec<u8> = ramp.iter().flat_map(|v| v.to_ne_bytes()).collect();
        assert_eq!(read_ramp(file_with(&bytes), 4), Some(ramp));
    }

    #[test]
    fn wrong_length_files_are_rejected() {
        let bytes = vec![0u8; 4 * 3 * 2];
        assert_eq!(read_ramp(file_with(&bytes[..bytes.len() - 2]), 4), None);
        let mut long = bytes;
        long.extend_from_slice(&[0, 0]);
        assert_eq!(read_ramp(file_with(&long), 4), None);
    }

    #[test]
    fn a_pipe_is_not_read() {
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let r = unsafe { std::os::fd::FromRawFd::from_raw_fd(fds[0]) };
        let _w: OwnedFd = unsafe { std::os::fd::FromRawFd::from_raw_fd(fds[1]) };
        assert_eq!(read_ramp(r, 4), None);
    }
}
