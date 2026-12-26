//! The only code that talks to the OS: everything above it is portable. Each
//! platform lists a directory in one pass and reports the real space every
//! entry uses on disk, and knows how to show a path in its file manager.

use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::thread;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{
    ELEVATE_HINT, TRASH_NAME, file_manager, has_truecolor, holds_mount, is_packaged, list,
    prefers_light, root, system_folders,
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{
    ELEVATE_HINT, TRASH_NAME, file_manager, has_truecolor, holds_mount, is_packaged, list,
    prefers_light, root, system_folders,
};

/// `/proc/mounts` escapes space, tab, newline and backslash as `\ooo` octal.
pub fn unescape_mount(s: &str) -> String {
    String::from_utf8_lossy(&unescape_bytes(s.as_bytes())).into_owned()
}

fn unescape_bytes(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\'
            && i + 3 < b.len()
            && b[i + 1..=i + 3].iter().all(|c| (b'0'..=b'7').contains(c))
        {
            out.push((b[i + 1] - b'0') * 64 + (b[i + 2] - b'0') * 8 + (b[i + 3] - b'0'));
            i += 4;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

/// Windows' "app mode" (light or dark), asked through `reg`, which WSL can run
/// too.
#[cfg(any(windows, target_os = "linux"))]
fn windows_uses_light(reg: &str) -> bool {
    std::process::Command::new(reg)
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "/v",
            "AppsUseLightTheme",
        ])
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|o| reg_says_light(&String::from_utf8_lossy(&o.stdout)))
}

#[cfg(any(windows, target_os = "linux", test))]
fn reg_says_light(output: &str) -> bool {
    output
        .split_whitespace()
        .last()
        .is_some_and(|value| value == "0x1")
}

pub struct Root {
    pub is_dir: bool,
    pub size: u64,
    /// Filesystem id; directories on another one are not descended into.
    pub dev: u64,
}

pub struct Entry {
    pub name: OsString,
    /// A directory to descend into. Symlinks, junctions and mount points of
    /// other filesystems are reported as non-directories (never followed).
    pub is_dir: bool,
    pub size: u64,
    /// Identity of a file that may have other hard links; it is charged once.
    pub link: Option<(u64, u64)>,
}

/// Shows `path` in the system file manager: a folder is opened, a file is
/// selected inside its folder where the platform can do it. Does not wait.
pub fn reveal(path: &Path, is_dir: bool) -> io::Result<()> {
    let mut cmd = file_manager(path, is_dir)?;
    let program = cmd.get_program().to_string_lossy().into_owned();
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| io::Error::new(e.kind(), format!("{program}: {e}")))?;
    // Reaped in the background, so it does not linger as a zombie process.
    thread::spawn(move || child.wait());
    Ok(())
}

/// Moves `path` to the Recycle Bin / Trash, from where the user can restore
/// it. Space is only freed once the trash is emptied.
pub fn trash(path: &Path) -> io::Result<()> {
    ::trash::delete(path).map_err(|e| io::Error::other(e.to_string()))
}

/// Deletes `path` for good. Links are removed, never followed; a folder with
/// another filesystem mounted inside is refused, as the scan does not show it.
pub fn delete(path: &Path) -> io::Result<()> {
    let kind = std::fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        if holds_mount(path)? {
            return Err(io::Error::other("another filesystem is mounted inside"));
        }
        return std::fs::remove_dir_all(path);
    }
    // On Windows a link to a folder is removed as a folder.
    std::fs::remove_file(path).or_else(|e| std::fs::remove_dir(path).map_err(|_| e))
}

/// How many entries `path` holds, itself included; links are not followed.
/// 0 once it is gone.
pub fn count(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return 1;
    }
    1 + std::fs::read_dir(path).map_or(0, |entries| {
        entries
            .flatten()
            .map(|e| match e.file_type() {
                Ok(kind) if kind.is_dir() => count(&e.path()),
                _ => 1,
            })
            .sum()
    })
}

/// Never deleted or moved to the trash, whatever the user's rights: a drive or
/// filesystem root, the home folder and what holds it, and the system's own
/// folders.
pub fn is_protected(path: &Path) -> bool {
    let Ok(path) = std::path::absolute(path) else {
        return true;
    };
    let path = key(&path);
    let inside = |folder: &Path| {
        let folder = key(folder);
        path == folder || path.starts_with(&format!("{folder}{}", std::path::MAIN_SEPARATOR))
    };
    path.is_empty()
        || !path.contains(['/', '\\'])
        || home_dir().is_some_and(|h| holds(&path, &key(Path::new(&h))))
        || system_folders().iter().any(|f| inside(f))
}

/// Whether `folder` is `path` or one of the folders above it.
fn holds(folder: &str, path: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(std::path::MAIN_SEPARATOR))
}

/// For comparing paths: no trailing separator; Windows ignores case.
fn key(path: &Path) -> String {
    let s = path.to_string_lossy();
    let s = s.trim_end_matches(['/', '\\']);
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s.to_owned()
    }
}

/// The user's home folder.
pub fn home_dir() -> Option<OsString> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn unescapes_octal_in_mount_names() {
        assert_eq!(unescape_mount(r"C:\134"), r"C:\");
        assert_eq!(unescape_mount(r"a\040b"), "a b");
        assert_eq!(unescape_mount(r"plain\x"), r"plain\x");
        assert_eq!(unescape_mount(r"end\04"), r"end\04");
    }

    #[test]
    fn windows_light_setting_is_read_from_reg_output() {
        let line = |v| format!("    AppsUseLightTheme    REG_DWORD    {v}\r\n");
        assert!(reg_says_light(&line("0x1")));
        assert!(!reg_says_light(&line("0x0")));
        assert!(!reg_says_light(""));
    }

    #[test]
    fn delete_removes_files_and_folders_but_never_follows_links() {
        let dir = std::env::temp_dir().join(format!("spacejunk-delete-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("gone/sub")).unwrap();
        std::fs::create_dir_all(dir.join("kept")).unwrap();
        std::fs::write(dir.join("gone/sub/a"), "a").unwrap();
        std::fs::write(dir.join("kept/b"), "b").unwrap();
        std::fs::write(dir.join("file"), "f").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.join("kept"), dir.join("gone/link")).unwrap();
        delete(&dir.join("gone")).unwrap();
        delete(&dir.join("file")).unwrap();
        assert!(!dir.join("gone").exists() && !dir.join("file").exists());
        assert!(dir.join("kept/b").exists(), "the link's target stays");
        assert!(delete(&dir.join("gone")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn roots_home_and_system_folders_are_protected() {
        let home = PathBuf::from(home_dir().unwrap());
        assert!(is_protected(&home));
        assert!(
            is_protected(home.parent().unwrap()),
            "holds the home folder"
        );
        assert!(!is_protected(&home.join("Downloads")));
        let temp = std::env::temp_dir().join("spacejunk-x");
        assert!(!is_protected(&temp));
        #[cfg(unix)]
        {
            assert!(is_protected(Path::new("/")));
            assert!(is_protected(Path::new("/usr")));
            assert!(is_protected(Path::new("/usr/lib/x")));
            assert!(!is_protected(Path::new("/usrlocal")));
        }
        #[cfg(windows)]
        {
            assert!(is_protected(Path::new(r"C:\")));
            let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
            assert!(is_protected(&system.join("System32")));
            let upper = system.to_string_lossy().to_uppercase();
            assert!(is_protected(Path::new(&upper)), "case does not matter");
            assert!(!is_protected(Path::new(r"C:\Windowsish")));
        }
    }
}
