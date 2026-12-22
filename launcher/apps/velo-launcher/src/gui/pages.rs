//! One module per place in the launcher. Every page paints on the same grid
//! (`skin::LEFT`..`skin::RIGHT`, `skin::TOP`..`skin::BOTTOM`) inside the shell.

pub(crate) mod achievements;
mod home;
pub(crate) mod mods;
mod session;
mod settings;
mod setup;
mod storage;
mod tools;
