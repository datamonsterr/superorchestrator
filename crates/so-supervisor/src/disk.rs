//! Disk free-space helpers using `statvfs`.

use std::path::Path;

pub(crate) const GIB: u128 = 1024 * 1024 * 1024;

/// Available bytes for unprivileged processes on the filesystem containing `path`.
/// Walks up `path.ancestors()` to find an existing directory if `path` does not exist yet.
pub(crate) fn free_bytes(path: &Path) -> std::io::Result<u64> {
    let target = path.ancestors().find(|p| p.exists()).unwrap_or(path);
    let st = rustix::fs::statvfs(target)?;
    Ok(st.f_bavail.saturating_mul(st.f_frsize))
}

pub(crate) fn gib_to_bytes(gb: u64) -> u128 {
    u128::from(gb).saturating_mul(GIB)
}

pub(crate) fn format_gib(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / (GIB as f64))
}
