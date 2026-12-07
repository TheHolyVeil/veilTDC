use super::*;

/// S9: clipboard pipe I/O with a bound on how long a stalled peer can pin a
/// thread. Both directions used to block forever — a client that never reads
/// its paste fd (or never closes/writes the copy-out pipe) leaked a thread
/// per attempt. Each wait gives up after `CLIP_IO_TIMEOUT_MS` with no
/// progress, and copy-out is capped at `CLIP_MAX_BYTES` so a client can't make
/// us buffer without limit. SIGPIPE is ignored by Rust's runtime, so a closed
/// peer shows up as an EPIPE error here, not a signal.
pub(super) const CLIP_IO_TIMEOUT_MS: i32 = 5000;
pub(super) const CLIP_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Images (screenshots, copied pictures) are much bigger than text; PNGs of a
/// 4K screen run into the tens of MB, so they get their own, higher cap.
pub(super) const CLIP_MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

/// Image formats bridged to and from the host clipboard, in preference order
/// (the first one a source offers wins).
pub(super) const CLIP_IMAGE_MIMES: [&str; 4] =
    ["image/png", "image/jpeg", "image/webp", "image/gif"];

/// What the host-clipboard poller found on the host compositor's clipboard.
pub enum HostClip {
    Text(String),
    /// One of `CLIP_IMAGE_MIMES` and its raw bytes.
    Image {
        mime: &'static str,
        bytes: Vec<u8>,
    },
}

pub(super) fn clip_set_nonblocking(fd: std::os::unix::io::RawFd) {
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFL);
        if fl >= 0 {
            libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
    }
}

/// True if `fd` became ready (or hung up / errored — the caller's next
/// read/write reports which); false on timeout or a real poll failure.
pub(super) fn clip_wait(fd: std::os::unix::io::RawFd, events: i16) -> bool {
    let mut p = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    loop {
        let r = unsafe { libc::poll(&mut p, 1, CLIP_IO_TIMEOUT_MS) };
        if r > 0 {
            return true;
        }
        if r == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return false;
        }
    }
}

/// Write all of `data` to a client's paste fd, then close it (EOF tells the
/// client the paste is complete). Gives up quietly on a stalled/closed peer.
pub(super) fn clip_write_bounded(fd: OwnedFd, data: &[u8]) {
    let raw = fd.as_raw_fd();
    clip_set_nonblocking(raw);
    let mut off = 0;
    while off < data.len() {
        let n = unsafe { libc::write(raw, data[off..].as_ptr().cast(), data.len() - off) };
        if n > 0 {
            off += n as usize;
            continue;
        }
        if n == 0 {
            return;
        }
        match std::io::Error::last_os_error().kind() {
            std::io::ErrorKind::WouldBlock => {
                if !clip_wait(raw, libc::POLLOUT) {
                    return;
                }
            }
            std::io::ErrorKind::Interrupted => {}
            _ => return,
        }
    }
}

/// Read a client's copy-out pipe to EOF. `None` on timeout, error, or if the
/// client sends more than `max` bytes (`CLIP_MAX_BYTES` for text,
/// `CLIP_MAX_IMAGE_BYTES` for images).
pub(super) fn clip_read_bounded(fd: OwnedFd, max: usize) -> Option<Vec<u8>> {
    let raw = fd.as_raw_fd();
    clip_set_nonblocking(raw);
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = unsafe { libc::read(raw, chunk.as_mut_ptr().cast(), chunk.len()) };
        if n > 0 {
            buf.extend_from_slice(&chunk[..n as usize]);
            if buf.len() > max {
                return None;
            }
            continue;
        }
        if n == 0 {
            return Some(buf);
        }
        match std::io::Error::last_os_error().kind() {
            std::io::ErrorKind::WouldBlock => {
                if !clip_wait(raw, libc::POLLIN) {
                    return None;
                }
            }
            std::io::ErrorKind::Interrupted => {}
            _ => return None,
        }
    }
}

impl SelectionHandler for State {
    type SelectionUserData = ();

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        _seat: Seat<Self>,
    ) {
        if ty != SelectionTarget::Clipboard {
            return;
        }
        self.client_has_selection = source.is_some();
        if source.is_some() {
            // Schedule a deferred read: Smithay updates seat_data AFTER this callback returns,
            // so we request the data on the next tick when seat_data is current.
            self.pending_copy_out = true;
        }
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        fd: OwnedFd,
        _seat: Seat<Self>,
        _user_data: &(),
    ) {
        if ty != SelectionTarget::Clipboard {
            return;
        }
        // Host image on offer (see the paste-in path): serve it for the one
        // mime we advertised, drop the fd for anything else.
        if let Some((mime, bytes)) = &self.host_clipboard_image {
            if *mime == mime_type {
                let bytes = bytes.clone();
                std::thread::spawn(move || clip_write_bounded(fd, &bytes));
            }
            return;
        }
        // S9: only serve the mimes we actually advertised (see the
        // `set_data_device_selection` call in the paste-in path). Anything
        // else gets its fd dropped, i.e. an empty paste, instead of text
        // being handed over as an unrelated type.
        if mime_type != "text/plain;charset=utf-8" && mime_type != "text/plain" {
            return;
        }
        let Some(text) = self.host_clipboard.clone() else {
            return;
        };
        std::thread::spawn(move || clip_write_bounded(fd, text.as_bytes()));
    }
}

impl DataDeviceHandler for State {
    fn data_device_state(&self) -> &DataDeviceState {
        &self._data_device
    }
}
impl ClientDndGrabHandler for State {}
impl ServerDndGrabHandler for State {}

impl OutputHandler for State {}

impl PrimarySelectionHandler for State {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self._primary_sel
    }
}
