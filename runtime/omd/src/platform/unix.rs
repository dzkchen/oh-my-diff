use super::FileStatus;
use rustix::fs::AtFlags;
use rustix::fs::Mode;
use rustix::fs::OFlags;
use rustix::fs::RenameFlags;
use rustix::fs::mkdirat;
use rustix::fs::open;
use rustix::fs::openat;
use rustix::fs::renameat_with;
use rustix::fs::unlinkat;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::FileExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

mod process;
pub use process::launch_refused;
pub(crate) use process::*;

pub(crate) const SEPARATORS: [char; 1] = ['/'];

pub fn canonical(path: &Path) -> io::Result<PathBuf> {
    path.canonicalize()
}

/// An absolute path as mods read it.
pub fn slashed(path: &Path) -> PathBuf {
    path.to_path_buf()
}

/// Fills `bytes` with random data fit for a secret.
pub fn random(bytes: &mut [u8]) -> io::Result<()> {
    fs::File::open("/dev/urandom")?.read_exact(bytes)
}

/// A relative path as stored and compared: its parts joined with `/`, or `None` when it can't be written that way.
pub fn portable(path: &Path) -> Option<String> {
    path.to_str().map(str::to_owned)
}

pub(crate) fn component_ok(_name: &str) -> bool {
    true
}

pub(crate) fn spelled(path: PathBuf) -> io::Result<PathBuf> {
    Ok(path)
}

pub(crate) fn same_name(left: &str, right: &str) -> bool {
    left == right
}

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Every folder a program may take for the user's home.
pub(crate) fn homes() -> Result<Vec<PathBuf>, String> {
    Ok(home().into_iter().collect())
}

impl From<&fs::Metadata> for FileStatus {
    fn from(metadata: &fs::Metadata) -> Self {
        Self {
            kind: metadata.file_type().into(),
            stamp: (
                metadata.dev(),
                metadata.ino().into(),
                metadata.len(),
                metadata.mtime(),
                metadata.mtime_nsec(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            ),
            links: metadata.nlink(),
            mode: metadata.mode(),
        }
    }
}

impl FileStatus {
    pub fn of(file: &fs::File) -> io::Result<Self> {
        Ok((&file.metadata()?).into())
    }

    /// Describes a final link itself.
    pub fn at(path: &Path) -> io::Result<Self> {
        Ok((&fs::symlink_metadata(path)?).into())
    }

    pub fn followed(path: &Path) -> io::Result<Self> {
        Ok((&fs::metadata(path)?).into())
    }

    pub(crate) fn executable(&self) -> bool {
        self.mode & 0o111 != 0
    }
}

/// The permissions a rewritten file keeps.
#[derive(Clone)]
pub(crate) struct Access(fs::Permissions);

impl Access {
    pub(crate) fn of(file: &fs::File) -> io::Result<Self> {
        Ok(Self(file.metadata()?.permissions()))
    }

    pub(crate) fn new_file(executable: bool) -> Self {
        Self(fs::Permissions::from_mode(if executable {
            0o755
        } else {
            0o644
        }))
    }

    pub(crate) fn apply(&self, file: &fs::File) -> io::Result<()> {
        file.set_permissions(self.0.clone())
    }
}

pub fn private_dir(path: &Path, recursive: bool) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(recursive)
        .mode(0o700)
        .create(path)
}

pub fn private_tempdir(prefix: &str, parent: &Path) -> io::Result<tempfile::TempDir> {
    tempfile::Builder::new().prefix(prefix).tempdir_in(parent)
}

pub(crate) fn private_tempfile(prefix: &str, parent: &Path) -> io::Result<tempfile::NamedTempFile> {
    tempfile::Builder::new().prefix(prefix).tempfile_in(parent)
}

pub(crate) fn make_private(path: &Path) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

/// Opens or creates a private lock file, refusing a link.
pub(crate) fn open_lock(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(OFlags::NOFOLLOW.bits() as i32)
        .open(path)
}

pub(crate) fn append_private(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
}

pub fn create_private(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

/// Opens a file for reading, refusing a link and never waiting for a pipe's writer.
pub fn open_no_follow(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(path)
}

pub(crate) fn touch(path: &Path) -> io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .custom_flags(OFlags::NOFOLLOW.bits() as i32)
        .open(path)?
        .set_modified(std::time::SystemTime::now())
}

pub(crate) fn sync_directory(path: &Path) -> io::Result<()> {
    fs::File::open(path)?.sync_all()
}

pub(crate) fn barrier(file: &fs::File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "macos")]
    // SAFETY: `file` owns an open descriptor for the duration of the call.
    let status = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_BARRIERFSYNC) };
    #[cfg(not(target_os = "macos"))]
    // SAFETY: `file` owns an open descriptor for the duration of the call.
    let status = unsafe { libc::fsync(file.as_raw_fd()) };
    match status {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

pub(crate) fn replace(file: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    file.persist(path).map(drop).map_err(|error| error.error)
}

pub(crate) fn persist_new(file: tempfile::NamedTempFile, path: &Path) -> io::Result<()> {
    file.persist_noclobber(path)
        .map(drop)
        .map_err(|error| error.error)
}

/// Renames onto an absent target; where the filesystem has no exclusive rename, the caller's absence check stands in.
fn rename_exclusive<D: std::os::fd::AsFd + Copy, P: rustix::path::Arg + Copy>(
    old_dir: D,
    old: P,
    new_dir: D,
    new: P,
) -> io::Result<()> {
    match renameat_with(old_dir, old, new_dir, new, RenameFlags::NOREPLACE) {
        Err(rustix::io::Errno::INVAL | rustix::io::Errno::NOTSUP | rustix::io::Errno::NOSYS) => {
            Ok(rustix::fs::renameat(old_dir, old, new_dir, new)?)
        }
        result => Ok(result?),
    }
}

/// Renames onto a target the caller found absent.
pub(crate) fn rename(old: &Path, new: &Path) -> io::Result<()> {
    fs::rename(old, new)
}

/// Renames a file or folder onto an absent target.
pub(crate) fn rename_new(old: &Path, new: &Path) -> io::Result<()> {
    rename_exclusive(rustix::fs::CWD, old, rustix::fs::CWD, new)
}

pub(crate) fn read_exact_at(file: &fs::File, bytes: &mut [u8], offset: u64) -> io::Result<()> {
    file.read_exact_at(bytes, offset)
}

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// An open folder reached without following a link; every name below it is opened the same way.
pub(crate) struct Directory(fs::File);

impl Directory {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let mut directory = fs::File::from(open("/", DIRECTORY, Mode::empty())?);
        for component in path.components() {
            if let Component::Normal(name) = component {
                directory = fs::File::from(openat(&directory, name, DIRECTORY, Mode::empty())?);
            }
        }
        Ok(Self(directory))
    }

    /// The folder holding `name` and the last part of `name`.
    pub(crate) fn parent(&self, name: &str) -> io::Result<(Self, OsString)> {
        let mut directory = self.0.try_clone()?;
        let mut parts = Path::new(name).components().peekable();
        while let Some(Component::Normal(part)) = parts.next() {
            if parts.peek().is_none() {
                return Ok((Self(directory), part.to_os_string()));
            }
            directory = fs::File::from(openat(&directory, part, DIRECTORY, Mode::empty())?);
        }
        Err(io::Error::other("workspace parent missing"))
    }

    pub(crate) fn read(&self, name: &str) -> io::Result<fs::File> {
        let mut directory = self.0.try_clone()?;
        let mut parts = Path::new(name).components().peekable();
        while let Some(Component::Normal(name)) = parts.next() {
            let flags = OFlags::RDONLY
                | OFlags::NOFOLLOW
                | OFlags::CLOEXEC
                | if parts.peek().is_some() {
                    OFlags::DIRECTORY
                } else {
                    OFlags::NONBLOCK
                };
            directory = fs::File::from(openat(&directory, name, flags, Mode::empty())?);
        }
        Ok(directory)
    }

    pub(crate) fn create(&self, name: &OsStr) -> io::Result<fs::File> {
        Ok(fs::File::from(openat(
            &self.0,
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o600),
        )?))
    }

    /// Moves `file`, created here as `temporary`, over `name`.
    pub(crate) fn replace(
        &self,
        _file: &fs::File,
        temporary: &OsStr,
        name: &OsStr,
    ) -> io::Result<()> {
        Ok(rustix::fs::renameat(&self.0, temporary, &self.0, name)?)
    }

    pub(crate) fn remove(&self, name: &OsStr) -> io::Result<()> {
        Ok(unlinkat(&self.0, name, AtFlags::empty())?)
    }

    pub(crate) fn rename_new(&self, old: &OsStr, to: &Self, new: &OsStr) -> io::Result<()> {
        rename_exclusive(&self.0, old, &to.0, new)
    }

    pub(crate) fn create_directory(&self, name: &OsStr) -> io::Result<Self> {
        mkdirat(&self.0, name, Mode::from_raw_mode(0o700))?;
        self.child(name)
    }

    pub(crate) fn child(&self, name: &OsStr) -> io::Result<Self> {
        Ok(Self(fs::File::from(openat(
            &self.0,
            name,
            DIRECTORY,
            Mode::empty(),
        )?)))
    }

    pub(crate) fn read_link(&self, name: &OsStr) -> io::Result<Vec<u8>> {
        Ok(rustix::fs::readlinkat(&self.0, name, Vec::new())?.into_bytes())
    }

    pub(crate) fn symlink(&self, target: &[u8], name: &OsStr) -> io::Result<()> {
        Ok(rustix::fs::symlinkat(
            OsStr::from_bytes(target),
            &self.0,
            name,
        )?)
    }
}

/// Options every git call here needs on this system.
pub(crate) const GIT_OPTIONS: &[&str] = &[];

/// Git's setting for a hooks folder that can't hold any.
pub(crate) const NO_HOOKS: &str = "core.hooksPath=/dev/null";

/// A program the system installs, with a cleared environment whose `PATH` holds only system folders.
pub(crate) fn system_command(program: &str) -> io::Result<Command> {
    let mut command = Command::new(program);
    command.env_clear().env("PATH", "/usr/bin:/bin");
    Ok(command)
}

/// Codex's own system-wide configuration file.
pub fn system_configuration() -> io::Result<PathBuf> {
    Ok(PathBuf::from("/etc/codex/config.toml"))
}

/// Opens the user's terminal for a question and its answer.
pub fn terminal() -> io::Result<(fs::File, fs::File)> {
    let terminal = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")?;
    Ok((terminal.try_clone()?, terminal))
}

pub fn shell_quote(text: &str) -> String {
    if !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"/._-+=:@".contains(&byte))
    {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

pub(crate) fn temporary_roots() -> Vec<PathBuf> {
    [
        "/tmp",
        "/private/tmp",
        "/var/folders",
        "/private/var/folders",
    ]
    .map(PathBuf::from)
    .into_iter()
    .chain(std::env::var_os("TMPDIR").map(PathBuf::from))
    .collect()
}

/// Refuses a path whose opening alone would sign the user in to another computer; only Windows does that.
pub(crate) fn stays_local(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Whether `program` is where only an administrator or a package manager puts programs.
pub(crate) fn installed(program: &Path) -> bool {
    system_roots().iter().any(|root| program.starts_with(root))
}

/// Only the Windows sandbox needs such a folder in the repository.
pub(crate) fn remove_placeholder(_folder: &Path) {}

pub fn remove_scratch(folder: &Path) {
    let _ = fs::remove_dir_all(folder);
}

pub(crate) fn system_roots() -> Vec<PathBuf> {
    [
        "/bin",
        "/sbin",
        "/usr/bin",
        "/usr/sbin",
        "/System",
        "/usr/local",
        "/opt/homebrew",
        "/home/linuxbrew/.linuxbrew",
    ]
    .map(PathBuf::from)
    .into()
}

/// The file names a bare program name may stand for, in order.
pub fn program_names(name: &str) -> Vec<String> {
    vec![name.to_owned()]
}

pub(crate) fn startable(_program: &Path) -> Result<(), String> {
    Ok(())
}

pub(crate) fn inherited_socket(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::FileTypeExt;
    let path = PathBuf::from(std::env::var_os(name)?);
    let metadata = fs::symlink_metadata(&path).ok()?;
    (path.is_absolute()
        && path.canonicalize().ok()? == path
        && metadata.file_type().is_socket()
        && metadata.uid() == rustix::process::geteuid().as_raw())
    .then_some(path)
}

pub(crate) fn thread_cpu_nanos() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a writable timespec.
    unsafe {
        libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time);
    }
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

pub(crate) fn same_path(left: &Path, right: &Path) -> bool {
    left == right
}

/// Makes a bare repository read and write its objects in the folder `objects`.
pub(crate) fn share_objects(repository: &Path, objects: &Path) -> io::Result<()> {
    fs::remove_dir_all(repository.join("objects"))?;
    std::os::unix::fs::symlink(objects, repository.join("objects"))
}

/// The variable that sends Git's new objects to a shared folder, where `share_objects` alone doesn't.
pub(crate) fn object_store(_objects: &Path) -> Option<(&'static str, &Path)> {
    None
}

/// The path in a `file://` address.
pub(crate) fn url_path(path: &str) -> &str {
    path
}

/// Takes the lock in `path`, waiting at most `limit` for its holder.
pub(crate) fn lock_within(path: &Path, limit: Duration) -> io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(OFlags::NOFOLLOW.bits() as i32)
        .open(path)?;
    let deadline = std::time::Instant::now() + limit;
    loop {
        match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(file),
            Err(rustix::io::Errno::WOULDBLOCK) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(rustix::io::Errno::WOULDBLOCK) => return Err(super::store_busy()),
            Err(error) => return Err(error.into()),
        }
    }
}

pub(crate) const SQLITE: Option<&str> = Some("/usr/bin/sqlite3");

pub const TEMPORARY_NAMES: &[&str] = &["TMPDIR"];

/// What a sandboxed program keeps of the host's environment, besides `PATH` and the language.
pub const SANDBOX_ENVIRONMENT: &[&str] = &[];

/// The folders a sandboxed program believes are the user's own.
pub const HOME_NAMES: &[&str] = &["HOME"];

/// The name the runner knows a package's file by.
pub(crate) fn module_name(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// What an unsandboxed program keeps of the host's environment, besides `PATH`.
pub(crate) const PROGRAM_ENVIRONMENT: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "SSH_AUTH_SOCK",
];

#[cfg(target_os = "linux")]
pub(crate) const RESERVED_ENVIRONMENT: &[&str] = &[
    "GLIBC_TUNABLES",
    "LOCPATH",
    "NLSPATH",
    "GCONV_PATH",
    "HOSTALIASES",
    "DBUS_SESSION_BUS_ADDRESS",
    "WAYLAND_DISPLAY",
    "DISPLAY",
];
#[cfg(not(target_os = "linux"))]
pub(crate) const RESERVED_ENVIRONMENT: &[&str] = &[];
#[cfg(target_os = "linux")]
pub(crate) const RESERVED_PREFIXES: &[&str] = &["MALLOC_"];
#[cfg(not(target_os = "linux"))]
pub(crate) const RESERVED_PREFIXES: &[&str] = &[];

/// Credential folders only this system has, besides the ones below a home.
pub(crate) fn credential_stores() -> Result<Vec<PathBuf>, String> {
    Ok(Vec::new())
}
