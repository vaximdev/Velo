//! Native pause actions for the identified Series build.

pub mod exitgame;
pub(crate) mod offsets;

use velo_loader::{LoadedImage, callhook};

/// Enables the title's existing Exit row when the pause provider opens.
///
/// # Safety
/// The dispatcher is installed on the supported image and title threads have not started.
pub unsafe fn install(picture: &LoadedImage) -> Result<(), &'static str> {
    if !exitgame::enabled() {
        return Ok(());
    }
    let location = picture
        .code_address(offsets::EXIT_ARGUMENT)
        .map_err(|_| "invalid pause provider")?;
    let setter = picture
        .code_address(offsets::EXIT_SETTER)
        .map_err(|_| "invalid Exit visibility setter")?;
    // SAFETY: both addresses are in the identified image. Match the provider member
    // and the complete argument/call sequence before changing the visibility input.
    if unsafe { *(setter as *const [u8; 15]) } != offsets::EXIT_SETTER_BYTES
        || unsafe { *(location as *const [u8; 8]) } != offsets::EXIT_CALL
    {
        return Err("unexpected Exit visibility binding");
    }
    exitgame::install()?;
    unsafe { callhook::patch_bytes(location, &offsets::EXIT_CALL, &offsets::ALWAYS_SHOW_EXIT) }
        .map_err(|_| "failed to enable native Exit visibility")
}
