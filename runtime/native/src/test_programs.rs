//! The small program tests run where a mod would run its own: a shell, or Node on Windows, which has no `sh`.

pub(crate) const PROGRAM: &str = if cfg!(windows) { "node" } else { "sh" };
pub(crate) const EVAL: &str = if cfg!(windows) { "-e" } else { "-c" };

/// The same steps for either program.
pub(crate) fn script<'a>(shell: &'a str, node: &'a str) -> &'a str {
    if cfg!(windows) { node } else { shell }
}
