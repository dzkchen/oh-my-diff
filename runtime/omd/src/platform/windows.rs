mod access;
mod directory;
mod files;
mod folders;
mod names;
mod process;

pub(crate) use access::*;
pub(crate) use directory::*;
pub(crate) use files::*;
pub use folders::*;
pub use names::*;
pub(crate) use process::*;

fn check(result: i32) -> std::io::Result<()> {
    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
