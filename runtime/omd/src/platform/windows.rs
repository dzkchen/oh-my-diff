mod access;
mod directory;
mod files;
mod folders;
mod names;
mod output;
mod process;

pub use access::*;
pub use directory::*;
pub use files::*;
pub use folders::*;
pub use names::*;
pub use output::*;
pub use process::*;

fn check(result: i32) -> std::io::Result<()> {
    if result == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
