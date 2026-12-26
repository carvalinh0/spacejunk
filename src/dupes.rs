//! Files with the same content (`u`).
//!
//! Only files taking `MIN_SIZE` or more on disk: small copies free little and
//! reading millions of them takes long. It also leaves out cloud placeholders,
//! which reading would download, and the extra names of a hard link, which
//! the scan counts as empty.
//!
//! Files are compared byte by byte, never by a hash alone: the answer is used
//! to delete.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fs::{self, File};
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use rayon::prelude::*;

use crate::scan::{self, Node, Progress};
use crate::tree::Listed;

pub const MIN_SIZE: u64 = 1024 * 1024;
const CHUNK: usize = 64 * 1024;

/// Copies of one content.
#[derive(Debug, PartialEq, Eq)]
pub struct Set {
    /// What each copy takes on disk.
    pub size: u64,
    pub paths: Vec<PathBuf>,
}

/// Shared with the UI while comparing.
#[derive(Default)]
pub struct Compare {
    done: AtomicU64,
    total: AtomicU64,
    pub cancel: AtomicBool,
}

impl Compare {
    /// Files compared, and files to compare.
    pub fn counts(&self) -> (u64, u64) {
        (self.done.load(Relaxed), self.total.load(Relaxed))
    }
}

/// The sets of equal files below `root` (the node of `path`), those freeing
/// the most space first. Files that cannot be read are left out.
pub fn find(root: &Node, path: &Path, progress: &Progress, state: &Compare, min: u64) -> Vec<Set> {
    let files = collect(root, path, progress, state, min);
    let mut by_length: HashMap<u64, Vec<(u64, PathBuf)>> = HashMap::new();
    for (size, path) in files {
        if let Ok(meta) = fs::symlink_metadata(&path)
            && meta.is_file()
        {
            by_length.entry(meta.len()).or_default().push((size, path));
        }
    }
    by_length.retain(|_, same| same.len() > 1);
    let total = by_length.values().map(|same| same.len() as u64).sum();
    state.total.store(total, Relaxed);
    let mut sets: Vec<Set> = by_length
        .into_par_iter()
        .flat_map_iter(|(_, same)| equal_sets(same, state))
        .collect();
    sets.sort_unstable_by(|a, b| {
        let extra = |s: &Set| Reverse(s.size * (s.paths.len() as u64 - 1));
        extra(a).cmp(&extra(b)).then_with(|| a.paths.cmp(&b.paths))
    });
    sets
}

/// The files worth comparing. Folders in parallel: `--slim` reads each one
/// from the disk, which took 3.6 s one at a time on 926k files.
fn collect(
    dir: &Node,
    path: &Path,
    progress: &Progress,
    state: &Compare,
    min: u64,
) -> Vec<(u64, PathBuf)> {
    if state.cancel.load(Relaxed) {
        return Vec::new();
    }
    // `--slim` did not keep most files: they are read from the disk.
    let read = if progress.slim {
        scan::read_files(path, progress)
    } else {
        Vec::new()
    };
    dir.children()
        .par_iter()
        .chain(read.par_iter())
        .filter(|node| !node.is_removed())
        .flat_map(|node| {
            if node.is_dir {
                let child = path.join(&*node.name);
                collect(node, &child, progress, state, min)
            } else if node.size() >= min {
                vec![(node.size(), path.join(&*node.name))]
            } else {
                Vec::new()
            }
        })
        .collect()
}

/// Splits files of the same length into sets of equal content.
fn equal_sets(files: Vec<(u64, PathBuf)>, state: &Compare) -> Vec<Set> {
    // A hash of the start separates most different files with one short read.
    let mut by_start: HashMap<u64, Vec<Set>> = HashMap::new();
    for (size, path) in files {
        if state.cancel.load(Relaxed) {
            break;
        }
        state.done.fetch_add(1, Relaxed);
        let Ok(start) = start_hash(&path) else {
            continue;
        };
        let sets = by_start.entry(start).or_default();
        match sets
            .iter_mut()
            .find(|s| same_content(&s.paths[0], &path).unwrap_or(false))
        {
            Some(set) => set.paths.push(path),
            None => sets.push(Set {
                size,
                paths: vec![path],
            }),
        }
    }
    let mut sets: Vec<Set> = by_start.into_values().flatten().collect();
    sets.retain(|s| s.paths.len() > 1);
    for set in &mut sets {
        set.paths.sort_unstable();
    }
    sets
}

fn start_hash(path: &Path) -> io::Result<u64> {
    let mut start = Vec::with_capacity(CHUNK);
    File::open(path)?
        .take(CHUNK as u64)
        .read_to_end(&mut start)?;
    let mut hasher = DefaultHasher::new();
    hasher.write(&start);
    Ok(hasher.finish())
}

fn same_content(a: &Path, b: &Path) -> io::Result<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    let (mut left, mut right) = (Vec::new(), Vec::new());
    loop {
        left.clear();
        right.clear();
        (&mut a).take(CHUNK as u64).read_to_end(&mut left)?;
        (&mut b).take(CHUNK as u64).read_to_end(&mut right)?;
        if left != right {
            return Ok(false);
        }
        if left.is_empty() {
            return Ok(true);
        }
    }
}

/// The lines of the list: whole sets, one after the other, until `limit`.
pub fn listed(sets: &[Set], limit: usize) -> Vec<Listed> {
    let mut lines = Vec::new();
    for (n, set) in sets.iter().enumerate() {
        if lines.len() + set.paths.len() > limit {
            break;
        }
        lines.extend(set.paths.iter().map(|path| Listed {
            size: set.size,
            path: path.clone(),
            is_dir: false,
            tag: format!("set {}", n + 1).into(),
        }));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(dir: &Path, slim: bool, min: u64) -> Vec<Set> {
        let root = Node::root(dir).unwrap();
        let progress = Progress::new(slim);
        scan::scan(dir, &root, &progress);
        find(&root, dir, &progress, &Compare::default(), min)
    }

    #[test]
    fn only_files_with_the_same_content_are_a_set() {
        let dir = std::env::temp_dir().join(format!("spacejunk-dupes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("sub")).unwrap();
        let data = vec![1u8; 3 * CHUNK];
        let mut tail = data.clone();
        *tail.last_mut().unwrap() = 2; // same length and start
        fs::write(dir.join("a"), &data).unwrap();
        fs::write(dir.join("sub/b"), &data).unwrap();
        fs::write(dir.join("tail"), &tail).unwrap();
        fs::write(dir.join("other"), vec![3u8; 2 * CHUNK]).unwrap();
        #[cfg(unix)]
        fs::hard_link(dir.join("other"), dir.join("other-link")).unwrap();

        for slim in [false, true] {
            let sets = found(&dir, slim, 1);
            assert_eq!(sets.len(), 1, "slim={slim}: {sets:?}");
            assert_eq!(sets[0].paths, [dir.join("a"), dir.join("sub").join("b")]);
            assert!(found(&dir, slim, 4 * CHUNK as u64).is_empty(), "too small");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_set_is_never_cut_by_the_limit() {
        let set = |name: &str| Set {
            size: 9,
            paths: vec![name.into(), format!("{name}2").into()],
        };
        let lines = listed(&[set("a"), set("b")], 3);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].tag, "set 1");
    }
}
