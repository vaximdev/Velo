//! Where a frame is in its work.
//!
//! [`inside`] knows whether any thread is in the render phases, which scheduling asks. [`timeline`]
//! writes when each step of a frame happened to the file `VELO_PHASE_LOG` names, and [`parity`]
//! writes the draws of a few frames to the file `VELO_LIGHTING_PARITY` names, to compare the order
//! of split lighting work. Without those variables an event costs one relaxed load.

mod inside;
mod parity;
mod timeline;

use crate::flight;
use crate::thread_policy;
pub use inside::{enable_run_phases_tracking, in_run_phases};
pub use parity::{
    ParityDraw, parity_active, parity_finish_frame, parity_init, parity_record, parity_role,
    parity_set_marker, parity_set_role,
};
pub use timeline::{
    SubrenderRole, capture_gantt_next, copy_send_done, enabled, flip, frame_posted,
    host_submit_done, init, now_us, present_begin, present_end, set_subrender_role,
    subrender_role_wait, subrender_task, tick_begin, tick_end,
};

/// This thread begins the render phases. Calls nest.
pub fn run_phases_enter() {
    if inside::enter() {
        thread_policy::enter_critical_phases_thread();
    }
    flight::note_phases_begin();
    timeline::phases_begin();
}

/// This thread is done with the render phases it entered last.
pub fn run_phases_exit() {
    if inside::exit() {
        thread_policy::exit_critical_phases_thread();
    }
    timeline::phases_end();
}

/// The render thread begins to submit.
pub fn submit_begin() {
    thread_policy::enter_critical_render_thread();
}
