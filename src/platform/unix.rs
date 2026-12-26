//! Linux and macOS: `read_dir` plus an lstat per entry.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{Entry, Root};

/// `st_blocks` is always in 512-byte units, regardless of the fs block size.
fn disk_usage(meta: &fs::Metadata) -> u64 {
    meta.blocks() * 512
}

pub fn root(path: &Path) -> io::Result<Root> {
    let meta = fs::symlink_metadata(path)?;
    Ok(Root {
        is_dir: meta.is_dir(),
        size: disk_usage(&meta),
        dev: meta.dev(),
    })
}

/// Calls `found` for each entry of `path`; returns how many entries could not
/// be read. Directories on a filesystem other than `dev` are skipped.
pub fn list(path: &Path, dev: u64, mut found: impl FnMut(Entry)) -> io::Result<u64> {
    let mut errors = 0;
    for entry in fs::read_dir(path)? {
        // `DirEntry::metadata` is an lstat relative to the open directory.
        let Ok((entry, meta)) = entry.and_then(|e| e.metadata().map(|m| (e, m))) else {
            errors += 1;
            continue;
        };
        let is_dir = meta.is_dir();
        if is_dir && meta.dev() != dev {
            continue;
        }
        found(Entry {
            name: entry.file_name(),
            is_dir,
            size: disk_usage(&meta),
            link: (!is_dir && meta.nlink() > 1).then(|| (meta.dev(), meta.ino())),
        });
    }
    Ok(errors)
}

/// Whether another filesystem is mounted at or below the folder `path`: a
/// permanent delete must not reach into it.
pub fn holds_mount(path: &Path) -> io::Result<bool> {
    let path = fs::canonicalize(path)?;
    // Only the table names a bind mount of the same filesystem. Linux only:
    // elsewhere the file is missing and the device check is what is left. Any
    // other failure refuses the delete, as a mount cannot be ruled out.
    let table = match fs::read("/proc/self/mounts") {
        Err(e) if e.kind() == io::ErrorKind::NotFound && !cfg!(target_os = "linux") => Vec::new(),
        table => table?,
    };
    Ok(mounted_below(&table, &path) || crosses_device(&path, fs::symlink_metadata(&path)?.dev())?)
}

/// Bytes throughout: a mount point need not be UTF-8.
fn mounted_below(table: &[u8], path: &Path) -> bool {
    table
        .split(|&c| c == b'\n')
        .filter_map(|line| line.split(|&c| c == b' ').nth(1))
        .any(|mount| Path::new(OsStr::from_bytes(&super::unescape_bytes(mount))).starts_with(path))
}

fn crosses_device(path: &Path, dev: u64) -> io::Result<bool> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        // The listing already says what is a folder: only those need an lstat,
        // one per file made deleting 30% slower than `rm -rf`.
        if entry.file_type()?.is_dir()
            && (entry.metadata()?.dev() != dev || crosses_device(&entry.path(), dev)?)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the terminal says it shows 24-bit colors. Some (macOS Terminal,
/// the Linux console) garble them. Windows Terminal under WSL does not set
/// `COLORTERM`, only `WT_SESSION`.
pub fn has_truecolor() -> bool {
    std::env::var_os("WT_SESSION").is_some()
        || std::env::var("COLORTERM").is_ok_and(|v| v == "truecolor" || v == "24bit")
}

/// The system's appearance setting; `defaults` fails when it is the light one.
#[cfg(target_os = "macos")]
pub fn prefers_light() -> bool {
    Command::new("defaults")
        .args(["read", "-g", "AppleInterfaceStyle"])
        .output()
        .is_ok_and(|o| !o.status.success())
}

/// Under WSL the system is Windows. Elsewhere only GNOME is asked: other
/// desktops answer "default" even when dark. Unknown means dark.
#[cfg(not(target_os = "macos"))]
pub fn prefers_light() -> bool {
    if std::env::var_os("WSL_DISTRO_NAME").is_some() {
        return super::windows_uses_light("reg.exe");
    }
    let gnome = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.contains("GNOME"));
    gnome
        && Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "color-scheme"])
            .output()
            .is_ok_and(|o| {
                o.status.success() && !String::from_utf8_lossy(&o.stdout).contains("dark")
            })
}

/// MSIX packages only exist on Windows.
pub fn is_packaged() -> bool {
    false
}

/// Finder reveals a file (`open -R`) or opens a folder.
#[cfg(target_os = "macos")]
#[expect(
    clippy::unnecessary_wraps,
    reason = "same signature on every platform; Linux can fail"
)]
pub fn file_manager(path: &Path, is_dir: bool) -> io::Result<Command> {
    let mut cmd = Command::new("open");
    if !is_dir {
        cmd.arg("-R");
    }
    cmd.arg(path);
    Ok(cmd)
}

/// The desktop's default file manager, on the folder (there is no portable
/// way to select a file in it).
#[cfg(not(target_os = "macos"))]
pub fn file_manager(path: &Path, is_dir: bool) -> io::Result<Command> {
    let graphical = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|v| std::env::var_os(v).is_some_and(|s| !s.is_empty()));
    xdg_open(path, is_dir, graphical)
}

#[cfg(not(target_os = "macos"))]
fn xdg_open(path: &Path, is_dir: bool, graphical: bool) -> io::Result<Command> {
    // Without a desktop (SSH, a bare console), xdg-open falls back to a text
    // browser that would take over the terminal spacejunk is drawing on.
    if !graphical {
        return Err(io::Error::other("no graphical session to show it in"));
    }
    let folder = if is_dir {
        path
    } else {
        path.parent().unwrap_or(path)
    };
    let mut cmd = Command::new("xdg-open");
    cmd.arg(folder);
    Ok(cmd)
}

/// Shown under the list of folders that could not be read. macOS also
/// guards some folders (Mail, Messages...) from every app not granted Full
/// Disk Access, root included.
#[cfg(target_os = "macos")]
pub const ELEVATE_HINT: &str =
    "Run with sudo, or give your terminal Full Disk Access in System Settings";
#[cfg(not(target_os = "macos"))]
pub const ELEVATE_HINT: &str = "Run spacejunk with sudo to read them";

pub const TRASH_NAME: &str = "Trash";

/// The operating system's own folders (`/usr/local` included: it is still
/// what other programs run from).
pub fn system_folders() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    let folders = [
        "/System",
        "/bin",
        "/sbin",
        "/usr",
        "/dev",
        "/etc",
        "/private/etc",
    ];
    #[cfg(not(target_os = "macos"))]
    let folders = [
        "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/libx32", "/proc", "/run",
        "/sbin", "/sys", "/usr", "/var/lib",
    ];
    folders.iter().map(PathBuf::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn args(cmd: &Command) -> Vec<&OsStr> {
        cmd.get_args().collect()
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn finder_reveals_files_and_opens_folders() {
        let file = file_manager(Path::new("/a/b.txt"), false).unwrap();
        assert_eq!(file.get_program(), "open");
        assert_eq!(args(&file), ["-R", "/a/b.txt"]);
        assert_eq!(args(&file_manager(Path::new("/a"), true).unwrap()), ["/a"]);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn xdg_open_gets_the_folder_and_needs_a_desktop() {
        let file = xdg_open(Path::new("/a/b.txt"), false, true).unwrap();
        assert_eq!(file.get_program(), "xdg-open");
        assert_eq!(args(&file), ["/a"]);
        assert_eq!(
            args(&xdg_open(Path::new("/a/b"), true, true).unwrap()),
            ["/a/b"]
        );
        assert!(xdg_open(Path::new("/a"), true, false).is_err());
    }
}

#[cfg(test)]
mod mount_tests {
    use super::*;

    #[test]
    fn mounts_at_or_below_a_folder_are_found() {
        // One name that is not UTF-8 must not hide the others.
        let table = b"/dev/a / ext4 rw 0 0\n/dev/c /mnt/\xff ext4 rw 0 0\n\
            /dev/b /data/my\\040disk ext4 rw 0 0\n";
        assert!(mounted_below(table, Path::new("/data")));
        assert!(mounted_below(table, Path::new("/data/my disk")));
        assert!(!mounted_below(table, Path::new("/data/my")));
        assert!(!mounted_below(table, Path::new("/home")));
        let odd = Path::new(OsStr::from_bytes(b"/mnt/\xff"));
        assert!(mounted_below(table, odd));
    }
}
