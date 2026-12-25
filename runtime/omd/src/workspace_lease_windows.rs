use std::io;
use std::path::Path;
use std::path::PathBuf;

/// Windows has no lease store yet, so nobody can own a workspace exclusively.
pub struct Lease(());

fn unavailable() -> io::Error {
    io::Error::other("workspace_ownership_unavailable")
}

pub fn directories() -> Vec<PathBuf> {
    Vec::new()
}

pub fn shared(_path: &Path) -> io::Result<Lease> {
    Err(unavailable())
}

pub fn exclusive(_path: &Path) -> io::Result<Lease> {
    Err(unavailable())
}
