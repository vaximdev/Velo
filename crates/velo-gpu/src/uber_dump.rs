//! Resolves watched descriptor words without reading GPU-owned title memory.

use crate::descriptor::View;
use crate::descriptor::host;

/// The 4-byte word's console address and the readable view size.
pub(crate) fn resolve(resource_view: &View, byte: u32) -> Option<(u64, u32)> {
    let (base, length) = host::readable_view_range(resource_view, byte)?;
    Some((base.checked_add(u64::from(byte))?, length))
}
