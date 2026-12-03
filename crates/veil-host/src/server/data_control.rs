//! wlr-data-control + ext-data-control: clipboard managers, `wl-copy`, `wl-paste`.
//!
//! These only add the protocol surface. Selection traffic still flows through
//! `SelectionHandler for State` in `selection.rs`, so a `wl-copy` ends up in
//! the same `new_selection` / `pending_copy_out` path as a normal client copy.

use super::*;
use smithay::wayland::selection::ext_data_control::{
    DataControlHandler as ExtDataControlHandler, DataControlState as ExtDataControlState,
};
use smithay::wayland::selection::wlr_data_control::{
    DataControlHandler as WlrDataControlHandler, DataControlState as WlrDataControlState,
};

impl WlrDataControlHandler for State {
    fn data_control_state(&self) -> &WlrDataControlState {
        &self._wlr_data_control
    }
}
smithay::delegate_data_control!(State);

impl ExtDataControlHandler for State {
    fn data_control_state(&self) -> &ExtDataControlState {
        &self._ext_data_control
    }
}
smithay::delegate_ext_data_control!(State);
