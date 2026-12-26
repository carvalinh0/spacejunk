//! Application state and key handling.

use std::collections::{BTreeSet, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::Receiver;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::{Position, Rect};
use rayon::ThreadPool;
use sysinfo::Disks;

use crate::dupes::{self, Compare, Set};
use crate::platform;
use crate::remove::{Remover, Removing};
use crate::scan::{self, Node, Progress};
use crate::tree::{self, Listed, NONE, Row};
use crate::update;

pub struct DiskEntry {
    pub mount: PathBuf,
    pub device: String,
    pub fs: String,
    pub total: u64,
    pub used: u64,
}

/// A scanned (or still scanning) directory tree on screen.
pub struct TreeView {
    pub path: PathBuf,
    pub root: Arc<Node>,
    pub rows: Vec<Row>,
    pub selected: usize,
    pub offset: usize,
    pub page: usize,
    pub progress: Arc<Progress>,
    /// A flat list shown instead of the tree while open (`f`, `e`).
    pub panel: Option<Box<Panel>>,
    /// Entries marked with `x`, what `d` and `D` then act on.
    pub marks: BTreeSet<PathBuf>,
    /// The duplicates found (`u`), kept until a rescan.
    pub dupes: Option<Vec<Set>>,
    /// The deletion in progress.
    pub removing: Option<Removing>,
    /// The comparison in progress.
    pub comparing: Option<(Arc<Compare>, JoinHandle<Vec<Set>>)>,
    started: Instant,
    finished: Option<Duration>,
    job: Option<JoinHandle<()>>,
}

/// How many lines a list built from the tree keeps.
pub const LIST_LIMIT: usize = 1000;
/// Such a list walks the whole tree, so a running scan refreshes it this
/// often, not every frame.
const LIST_REFRESH: Duration = Duration::from_secs(1);

pub enum Panel {
    /// A list built from the tree: the largest files (`f`) or the junk (`c`).
    List(ListView),
    /// The folders that could not be read (`e`): `Progress::failed`, which
    /// grows during the scan, so only the selection lives here.
    Errors(ListNav),
}

/// Selection and scrolling of a flat list.
pub struct ListNav {
    pub selected: usize,
    pub offset: usize,
    pub page: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListKind {
    LargestFiles,
    Junk,
    /// Names containing `ListView::query` (`/`).
    Search,
    /// Files with the same content (`u`).
    Duplicates,
}

pub struct ListView {
    pub kind: ListKind,
    /// What a search looks for; empty for the other kinds.
    pub query: String,
    /// Largest first.
    pub items: Vec<Listed>,
    /// `--slim`: the query was typed but not searched yet.
    pub pending: bool,
    pub nav: ListNav,
    built: Instant,
}

pub enum Screen {
    Disks,
    Tree(Box<TreeView>),
}

pub struct App {
    pub screen: Screen,
    pub disks: Vec<DiskEntry>,
    pub disk_selected: usize,
    /// Text of the "scan a path" prompt, while it is open.
    pub input: Option<String>,
    /// An error, in red in the title.
    pub message: Option<String>,
    /// What just worked (a move to the trash), until the next key.
    pub notice: Option<String>,
    /// Waiting for `y` to remove these.
    pub confirm: Option<Removal>,
    /// Typing a search (`/`): keys edit `ListView::query`.
    pub searching: bool,
    /// A newer version published on crates.io, once the background check answers.
    pub update: Option<String>,
    pub quit: bool,
    /// `--slim`: scans keep folders only.
    pub slim: bool,
    /// Where the current list's lines were drawn, for mouse clicks.
    pub list_area: Rect,
    /// First disk shown, when the disk list scrolls.
    pub disk_offset: usize,
    pool: Arc<ThreadPool>,
    update_rx: Receiver<String>,
    /// `platform::trash`; tests put a fake here that only records the path.
    trash: Remover,
    /// `platform::delete`, faked by tests the same way.
    delete: Remover,
}

pub struct Removal {
    /// None is inside another one.
    pub paths: Vec<PathBuf>,
    pub size: u64,
    /// `D`: deleted for good instead of moved to the trash.
    pub permanent: bool,
    /// Sets of duplicates of which no copy would be left.
    pub whole_sets: usize,
}

impl Removal {
    /// The path, or how many there are.
    pub fn what(&self) -> String {
        match self.paths.as_slice() {
            [path] => path.display().to_string(),
            paths => format!("{} marked items", paths.len()),
        }
    }
}

pub fn build_pool() -> ThreadPool {
    // Directory scanning is syscall/IO bound: oversubscribing the CPUs keeps
    // the disk queue full while some threads block in the kernel.
    // Measured with hyperfine on 16 cores: 20-50 threads are equally fast;
    // 10 threads were 12% slower, 8 threads 27%, and 60 gained nothing.
    let threads = thread::available_parallelism().map_or(4, std::num::NonZero::get) * 2;
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads.clamp(4, 64))
        .stack_size(16 * 1024 * 1024) // deep directory trees recurse
        .thread_name(|i| format!("scan-{i}"))
        .build()
        .expect("failed to build thread pool")
}

pub fn list_disks() -> Vec<DiskEntry> {
    let Ok(disks) = Disks::new_with_refreshed_list() else {
        return Vec::new();
    };
    let mut out: Vec<DiskEntry> = disks
        .iter()
        .filter(|d| d.total_space() > 0)
        .map(|d| DiskEntry {
            mount: d.mount_point().to_path_buf(),
            device: platform::unescape_mount(&d.name().to_string_lossy()),
            fs: d.file_system().to_string_lossy().into_owned(),
            total: d.total_space(),
            used: d.total_space().saturating_sub(d.available_space()),
        })
        .filter(|d| !HIDDEN_FS.contains(&d.fs.as_str()))
        .collect();
    // Sorted by mount, a device's top-most mount comes first; later ones are
    // bind mounts of the same data (e.g. /var/lib/docker on the root disk).
    out.sort_by(|a, b| a.mount.cmp(&b.mount));
    let mut seen = HashSet::new();
    // Windows volumes without a label have an empty name: never merge those.
    out.retain(|d| matches!(d.device.as_str(), "" | "none") || seen.insert(d.device.clone()));
    out.dedup_by(|a, b| a.mount == b.mount);
    out
}

/// Virtual filesystems that are not worth analyzing.
const HIDDEN_FS: [&str; 6] = [
    "overlay", "squashfs", "tmpfs", "devtmpfs", "ramfs", "efivarfs",
];

/// The shell would expand `~`; a path typed in the TUI does not go through one.
fn expand_tilde(s: &str) -> PathBuf {
    match (s.strip_prefix('~'), platform::home_dir()) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            PathBuf::from(format!("{}{rest}", home.to_string_lossy()))
        }
        _ => PathBuf::from(s),
    }
}

fn removed_notice(permanent: bool, gone: &[&Path], size: u64) -> String {
    let what = match gone {
        [path] => path.display().to_string(),
        gone => format!("{} items", gone.len()),
    };
    let size = crate::ui::human(size);
    if permanent {
        format!("Permanently deleted {what} ({size})")
    } else {
        let trash = platform::TRASH_NAME;
        format!("Moved {what} ({size}) to the {trash}: empty it to free the space")
    }
}

impl App {
    pub fn new(start: Option<PathBuf>, slim: bool) -> Self {
        let mut app = App {
            screen: Screen::Disks,
            disks: list_disks(),
            disk_selected: 0,
            input: None,
            message: None,
            notice: None,
            confirm: None,
            searching: false,
            update: None,
            quit: false,
            slim,
            list_area: Rect::default(),
            disk_offset: 0,
            pool: Arc::new(build_pool()),
            update_rx: update::spawn_check(),
            trash: Arc::new(platform::trash),
            delete: Arc::new(platform::delete),
        };
        if let Some(path) = start {
            app.start_scan(&path);
        }
        app
    }

    /// Something in the background is changing what is on screen.
    pub fn is_busy(&self) -> bool {
        let Screen::Tree(v) = &self.screen else {
            return false;
        };
        v.is_scanning() || v.comparing.is_some() || v.removing.is_some()
    }

    pub fn start_scan(&mut self, path: &Path) {
        self.stop_scan();
        match TreeView::start(path, self.pool.clone(), self.slim) {
            Ok(view) => {
                self.message = None;
                self.screen = Screen::Tree(Box::new(view));
            }
            Err(e) => self.message = Some(format!("{}: {e}", path.display())),
        }
    }

    fn stop_scan(&self) {
        if let Screen::Tree(view) = &self.screen {
            view.progress.cancel.store(true, Relaxed);
            if let Some((state, _)) = &view.comparing {
                state.cancel.store(true, Relaxed);
            }
        }
    }

    pub fn tick(&mut self) {
        if let Screen::Tree(view) = &mut self.screen {
            view.tick();
        }
        self.finish_removal();
        if let Ok(version) = self.update_rx.try_recv() {
            self.update = Some(version);
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.stop_scan();
            self.quit = true;
            return;
        }
        self.notice = None;
        if let Some(removal) = self.confirm.take() {
            if key.code == KeyCode::Char('y') {
                self.remove(removal);
            }
            return;
        }
        if self.input.is_some() {
            self.on_key_input(key.code);
            return;
        }
        if self.searching {
            self.on_key_search(key.code);
            return;
        }
        match self.screen {
            Screen::Disks => self.on_key_disks(key.code),
            Screen::Tree(_) => self.on_key_view(key.code),
        }
    }

    /// The selection follows the pointer and the wheel; a click on the
    /// selected line does what Enter does (open a folder, scan a disk). In
    /// terminals that report no pointer moves, the first click selects.
    pub fn on_mouse(&mut self, m: MouseEvent) {
        if self.input.is_some() || self.confirm.is_some() || self.searching {
            return;
        }
        let key = |code: KeyCode| KeyEvent::from(code);
        match m.kind {
            MouseEventKind::ScrollDown => (0..3).for_each(|_| self.on_key(key(KeyCode::Down))),
            MouseEventKind::ScrollUp => (0..3).for_each(|_| self.on_key(key(KeyCode::Up))),
            MouseEventKind::Down(MouseButton::Left) => self.click(m.column, m.row),
            MouseEventKind::Moved => {
                self.point_at(m.column, m.row);
            }
            _ => {}
        }
    }

    /// On a checkbox, marks the line; elsewhere, a click on the selected
    /// line opens it.
    fn click(&mut self, x: u16, y: u16) {
        let Some(already) = self.point_at(x, y) else {
            return;
        };
        let on_checkbox = x < self.list_area.x + crate::ui::CHECKBOX_WIDTH;
        match &mut self.screen {
            Screen::Tree(view) if on_checkbox && view.has_checkboxes() => {
                self.notice = None;
                view.toggle_mark();
            }
            _ if already => self.on_key(KeyCode::Enter.into()),
            _ => {}
        }
    }

    /// Selects the line under the pointer, if there is one; says whether it
    /// was selected already.
    fn point_at(&mut self, x: u16, y: u16) -> Option<bool> {
        if !self.list_area.contains(Position { x, y }) {
            return None;
        }
        let line = usize::from(y - self.list_area.y);
        let (selected, offset, len) = self.current_list();
        let target = offset + line;
        if target >= len {
            return None;
        }
        let already = *selected == target;
        *selected = target;
        Some(already)
    }

    /// The selection, first visible line and length of the list on screen.
    fn current_list(&mut self) -> (&mut usize, usize, usize) {
        let Screen::Tree(view) = &mut self.screen else {
            let len = self.disks.len();
            return (&mut self.disk_selected, self.disk_offset, len);
        };
        match view.panel.as_deref_mut() {
            None => (&mut view.selected, view.offset, view.rows.len()),
            Some(Panel::List(l)) => (&mut l.nav.selected, l.nav.offset, l.items.len()),
            Some(Panel::Errors(nav)) => {
                let len = view.progress.failed.lock().unwrap().len();
                (&mut nav.selected, nav.offset, len)
            }
        }
    }

    /// Typing a search: the results follow every key.
    fn on_key_search(&mut self, code: KeyCode) {
        let Screen::Tree(view) = &mut self.screen else {
            self.searching = false;
            return;
        };
        match code {
            KeyCode::Enter => {
                self.searching = false;
                view.run_slim_search();
            }
            KeyCode::Esc => {
                self.searching = false;
                view.panel = None;
            }
            KeyCode::Char(c) => view.edit_search(|q| q.push(c)),
            KeyCode::Backspace => view.edit_search(|q| {
                q.pop();
            }),
            _ => {}
        }
    }

    fn on_key_input(&mut self, code: KeyCode) {
        let Some(text) = &mut self.input else {
            return;
        };
        match code {
            KeyCode::Char(c) => text.push(c),
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Esc => self.input = None,
            KeyCode::Enter => {
                let path = expand_tilde(text.trim());
                self.input = None;
                self.start_scan(&path);
            }
            _ => {}
        }
    }

    fn on_key_tree(&mut self, code: KeyCode) {
        let Screen::Tree(view) = &mut self.screen else {
            return;
        };
        if view.panel.is_some() {
            self.on_key_panel(code);
            return;
        }
        match code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Esc | KeyCode::Char('b') => {
                self.stop_scan();
                self.disks = list_disks();
                self.screen = Screen::Disks;
            }
            KeyCode::Char('r') => self.rescan(),
            KeyCode::Char('o') => {
                let path = tree::path_of(&view.root, &view.rows, view.selected);
                let is_dir = view.selected_node().is_dir;
                self.reveal(&path, is_dir);
            }
            KeyCode::Char(key @ ('f' | 'c' | 'e')) => view.switch_panel(key),
            KeyCode::Char('/') => {
                view.start_search();
                self.searching = true;
            }
            code => view.on_key(code),
        }
    }

    fn on_key_panel(&mut self, code: KeyCode) {
        let Screen::Tree(view) = &mut self.screen else {
            return;
        };
        match code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Esc | KeyCode::Char('b' | 'h') | KeyCode::Left => view.panel = None,
            KeyCode::Char(key @ ('f' | 'c' | 'e')) => view.switch_panel(key),
            KeyCode::Char('/') => {
                view.start_search();
                self.searching = true;
            }
            KeyCode::Char('r') => self.rescan(),
            // Both lists hold things to find in their folder: a file, or a
            // folder that cannot be opened.
            KeyCode::Char('o') => {
                if let Some(path) = view.panel_selection() {
                    self.reveal(&path, false);
                }
            }
            code => view.panel_key(code),
        }
    }

    fn rescan(&mut self) {
        if let Screen::Tree(view) = &self.screen {
            let path = view.path.clone();
            self.start_scan(&path);
        }
    }

    fn on_key_view(&mut self, code: KeyCode) {
        if matches!(&self.screen, Screen::Tree(v) if v.held_by_removal(code)) {
            self.message = Some("wait for the deletion to finish (Ctrl-C stops it)".to_owned());
        } else if !self.on_key_files(code) {
            self.on_key_tree(code);
        }
    }

    /// Marking, deleting and `u` work the same in the tree and in the lists.
    fn on_key_files(&mut self, code: KeyCode) -> bool {
        let Screen::Tree(view) = &mut self.screen else {
            return false;
        };
        if !view.has_checkboxes() {
            return false;
        }
        match code {
            KeyCode::Char('x') => {
                view.toggle_mark();
                view.on_key_any(KeyCode::Down);
            }
            KeyCode::Char('X') => view.marks.clear(),
            KeyCode::Char('u') => self.show_duplicates(),
            KeyCode::Char(key @ ('d' | 'D')) => self.ask_removal(key == 'D'),
            _ => return false,
        }
        true
    }

    fn show_duplicates(&mut self) {
        let Screen::Tree(view) = &mut self.screen else {
            return;
        };
        if view.is_scanning() {
            self.message = Some("wait for the scan to finish before comparing files".to_owned());
            return;
        }
        if view.removing.is_some() && view.dupes.is_none() {
            self.message = Some("wait for the deletion to finish".to_owned());
            return;
        }
        view.toggle_duplicates(self.pool.clone());
    }

    /// `d` / `D`: asks before removing the marked entries, or the selected one,
    /// or says why it will not.
    fn ask_removal(&mut self, permanent: bool) {
        let Screen::Tree(view) = &self.screen else {
            return;
        };
        if let Some(busy) = view.busy_with() {
            self.message = Some(format!("wait for the {busy} to finish before deleting"));
            return;
        }
        let paths = view.targets();
        if let Some(refusal) = paths.iter().find_map(|p| view.refusal(p)) {
            self.message = Some(refusal);
            return;
        }
        for path in &paths {
            view.load_parent(path);
        }
        let size = paths.iter().filter_map(|p| view.size_of(p)).sum();
        if !paths.is_empty() {
            let whole_sets = view.whole_sets(&paths);
            self.confirm = Some(Removal {
                paths,
                size,
                permanent,
                whole_sets,
            });
        }
    }

    fn remove(&mut self, removal: Removal) {
        let act = if removal.permanent {
            self.delete.clone()
        } else {
            self.trash.clone()
        };
        if let Screen::Tree(view) = &mut self.screen {
            view.removing = Some(Removing::start(removal.paths, removal.permanent, act));
        }
    }

    /// Takes what a finished deletion removed off the screen, and says so.
    fn finish_removal(&mut self) {
        let Screen::Tree(view) = &mut self.screen else {
            return;
        };
        let Some(job) = view.removing.take_if(|job| job.is_finished()) else {
            return;
        };
        let permanent = job.permanent;
        let outcome = job.join();
        let gone: Vec<&Path> = outcome.gone.iter().map(PathBuf::as_path).collect();
        let freed = gone.iter().filter_map(|p| view.size_of(p)).sum();
        view.forget(&gone);
        // A permanent delete that failed may have removed part of a folder.
        let hint = if permanent { " (r rescans)" } else { "" };
        self.message = outcome.failed.map(|e| format!("{e}{hint}  "));
        if !gone.is_empty() {
            self.notice = Some(removed_notice(permanent, &gone, freed));
        }
    }

    fn reveal(&mut self, path: &Path, is_dir: bool) {
        self.message = platform::reveal(path, is_dir)
            .err()
            .map(|e| format!("cannot open the file manager: {e}"));
    }

    fn on_key_disks(&mut self, code: KeyCode) {
        let n = self.disks.len();
        match code {
            KeyCode::Char('q') | KeyCode::Esc => self.quit = true,
            KeyCode::Up | KeyCode::Char('k') => {
                self.disk_selected = self.disk_selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.disk_selected = (self.disk_selected + 1).min(n.saturating_sub(1));
            }
            KeyCode::Char('r') => {
                self.disks = list_disks();
                self.disk_selected = self.disk_selected.min(self.disks.len().saturating_sub(1));
            }
            KeyCode::Char('p' | '/') => {
                // Prefilled so a relative target is one subfolder name away.
                let mut cwd = std::env::current_dir()
                    .unwrap_or_default()
                    .display()
                    .to_string();
                if !cwd.ends_with(std::path::MAIN_SEPARATOR) {
                    cwd.push(std::path::MAIN_SEPARATOR);
                }
                self.input = Some(cwd);
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                if let Some(d) = self.disks.get(self.disk_selected) {
                    let mount = d.mount.clone();
                    self.start_scan(&mount);
                }
            }
            _ => {}
        }
    }
}

impl TreeView {
    /// Opens the view at once and fills it from a background scan.
    fn start(path: &Path, pool: Arc<ThreadPool>, slim: bool) -> io::Result<Self> {
        let root = Arc::new(Node::root(path)?);
        let progress = Arc::new(Progress::new(slim));
        let (r, p, scan_path) = (root.clone(), progress.clone(), path.to_path_buf());
        let job = thread::spawn(move || pool.install(|| scan::scan(&scan_path, &r, &p)));
        let mut view = TreeView {
            path: path.to_path_buf(),
            root,
            rows: Vec::new(),
            selected: 0,
            offset: 0,
            page: 10,
            progress,
            panel: None,
            marks: BTreeSet::new(),
            dupes: None,
            removing: None,
            comparing: None,
            started: Instant::now(),
            finished: None,
            job: Some(job),
        };
        view.refresh();
        Ok(view)
    }

    pub fn is_scanning(&self) -> bool {
        self.job.is_some()
    }

    pub fn elapsed(&self) -> Duration {
        self.finished.unwrap_or_else(|| self.started.elapsed())
    }

    fn tick(&mut self) {
        self.tick_scan();
        self.tick_compare();
    }

    /// While scanning, re-sorts the rows so the view tracks the growing sizes.
    fn tick_scan(&mut self) {
        let Some(job) = &self.job else {
            return;
        };
        let done = job.is_finished();
        if done {
            self.job = None;
            self.finished = Some(self.started.elapsed());
        }
        self.refresh();
        // With `--slim` a list reads the disk: only once more, at the end.
        let slim = self.progress.slim;
        if let Some(Panel::List(list)) = self.panel.as_deref_mut()
            && (done || (!slim && list.built.elapsed() >= LIST_REFRESH))
        {
            list.rebuild(&self.root, &self.progress);
        }
    }

    /// `f` / `c` / `e`: opens that list, or goes back to the tree if it is
    /// the one already open.
    fn switch_panel(&mut self, key: char) {
        let open = match self.panel.as_deref() {
            Some(Panel::List(l)) => match l.kind {
                ListKind::LargestFiles => 'f',
                ListKind::Junk => 'c',
                ListKind::Search => '/',
                ListKind::Duplicates => 'u',
            },
            Some(Panel::Errors(_)) => 'e',
            None => ' ',
        };
        let list = |kind| Panel::List(ListView::new(kind, &self.root, &self.progress));
        self.panel = match key {
            _ if key == open => None,
            'f' => Some(Box::new(list(ListKind::LargestFiles))),
            'c' => Some(Box::new(list(ListKind::Junk))),
            _ => Some(Box::new(Panel::Errors(ListNav::new()))),
        };
    }

    /// `/`: opens an empty search, or goes back to the open one.
    fn start_search(&mut self) {
        let open =
            matches!(self.panel.as_deref(), Some(Panel::List(l)) if l.kind == ListKind::Search);
        if !open {
            let search = ListView::new(ListKind::Search, &self.root, &self.progress);
            self.panel = Some(Box::new(Panel::List(search)));
        }
    }

    fn edit_search(&mut self, edit: impl FnOnce(&mut String)) {
        if let Some(Panel::List(l)) = self.panel.as_deref_mut()
            && l.kind == ListKind::Search
        {
            edit(&mut l.query);
            // With `--slim` a search reads the disk, so it waits for Enter.
            l.items = if self.progress.slim {
                Vec::new()
            } else {
                tree::search(&self.root, &l.query, LIST_LIMIT)
            };
            l.pending = self.progress.slim && !l.query.is_empty();
            l.nav.selected = 0;
            l.nav.offset = 0;
        }
    }

    fn run_slim_search(&mut self) {
        if let Some(Panel::List(l)) = self.panel.as_deref_mut()
            && self.progress.slim
        {
            l.rebuild(&self.root, &self.progress);
        }
    }

    fn panel_selection(&self) -> Option<PathBuf> {
        match self.panel.as_deref()? {
            Panel::List(l) => l.items.get(l.nav.selected).map(|i| i.path.clone()),
            Panel::Errors(nav) => {
                let failed = self.progress.failed.lock().unwrap();
                failed.get(nav.selected).map(|(p, _)| p.clone())
            }
        }
    }

    fn panel_key(&mut self, code: KeyCode) {
        match self.panel.as_deref_mut() {
            Some(Panel::List(l)) => l.nav.on_key(code, l.items.len()),
            Some(Panel::Errors(nav)) => {
                nav.on_key(code, self.progress.failed.lock().unwrap().len());
            }
            None => {}
        }
    }

    /// `--slim`: a file in a list may be in a folder never opened.
    fn load_parent(&self, path: &Path) {
        if let Some(parent) = path.parent()
            && let Some(chain) = tree::find(&self.root, parent)
            && let Some(dir) = chain.last()
        {
            dir.load_files(parent, &self.progress);
        }
    }

    /// What has to end before anything else can be removed.
    fn busy_with(&self) -> Option<&'static str> {
        if self.is_scanning() {
            Some("scan")
        } else if self.comparing.is_some() {
            Some("comparison")
        } else {
            self.removing.as_ref().map(|_| "deletion")
        }
    }

    /// Leaving the tree would lose the deletion's result, and quitting would
    /// cut it in half.
    fn held_by_removal(&self, code: KeyCode) -> bool {
        self.removing.is_some()
            && match code {
                KeyCode::Char('q' | 'r') => true,
                KeyCode::Char('b') | KeyCode::Esc => self.panel.is_none(),
                _ => false,
            }
    }

    /// Every list but the unreadable folders holds things to remove.
    fn has_checkboxes(&self) -> bool {
        !matches!(self.panel.as_deref(), Some(Panel::Errors(_)))
    }

    fn selection(&self) -> Option<PathBuf> {
        match self.panel {
            None => Some(tree::path_of(&self.root, &self.rows, self.selected)),
            Some(_) => self.panel_selection(),
        }
    }

    fn on_key_any(&mut self, code: KeyCode) {
        match self.panel {
            None => self.on_key(code),
            Some(_) => self.panel_key(code),
        }
    }

    /// The scanned folder itself cannot be marked.
    fn toggle_mark(&mut self) {
        let Some(path) = self.selection() else {
            return;
        };
        if path != self.path && !self.marks.remove(&path) {
            self.load_parent(&path);
            self.marks.insert(path);
        }
    }

    /// What `d` acts on. A marked entry inside a marked folder goes with it.
    pub fn targets(&self) -> Vec<PathBuf> {
        if self.marks.is_empty() {
            return self.selection().into_iter().collect();
        }
        let mut targets: Vec<PathBuf> = Vec::new();
        // Paths sort by component: what is inside a folder comes right after.
        for path in &self.marks {
            if !targets.last().is_some_and(|t| path.starts_with(t)) {
                targets.push(path.clone());
            }
        }
        targets
    }

    fn refusal(&self, path: &Path) -> Option<String> {
        let why = if path == self.path {
            "the scanned folder itself, go up a level to delete it"
        } else if platform::is_protected(path) {
            "a system folder, spacejunk does not delete it"
        } else {
            return None;
        };
        Some(format!("{}: {why}", path.display()))
    }

    pub fn size_of(&self, path: &Path) -> Option<u64> {
        tree::find(&self.root, path).and_then(|chain| chain.last().map(|n| n.size()))
    }

    fn whole_sets(&self, targets: &[PathBuf]) -> usize {
        let goes = |p: &PathBuf| targets.iter().any(|t| p.starts_with(t));
        let sets = self.dupes.iter().flatten();
        sets.filter(|s| s.paths.iter().all(goes)).count()
    }

    /// Takes what was removed out of the tree, the marks and the lists.
    fn forget(&mut self, gone: &[&Path]) {
        for path in gone {
            if let Some(chain) = tree::find(&self.root, path)
                && let Some((node, ancestors)) = chain.split_last()
            {
                node.remove(ancestors);
            }
        }
        let left = |p: &PathBuf| !gone.iter().any(|g| p.starts_with(g));
        self.marks.retain(left);
        if let Some(sets) = &mut self.dupes {
            for set in sets.iter_mut() {
                set.paths.retain(left);
            }
            sets.retain(|s| s.paths.len() > 1);
        }
        self.refresh();
        match self.panel.as_deref_mut() {
            Some(Panel::List(l)) if l.kind == ListKind::Duplicates => self.show_sets(),
            Some(Panel::List(l)) => l.rebuild(&self.root, &self.progress),
            _ => {}
        }
    }

    /// `u`: opens the duplicates, comparing the files the first time.
    fn toggle_duplicates(&mut self, pool: Arc<ThreadPool>) {
        if matches!(self.panel.as_deref(), Some(Panel::List(l)) if l.kind == ListKind::Duplicates) {
            self.panel = None;
            return;
        }
        if self.dupes.is_none() && self.comparing.is_none() {
            let state = Arc::new(Compare::default());
            let (root, path) = (self.root.clone(), self.path.clone());
            let (progress, shared) = (self.progress.clone(), state.clone());
            let job = thread::spawn(move || {
                pool.install(|| dupes::find(&root, &path, &progress, &shared, dupes::MIN_SIZE))
            });
            self.comparing = Some((state, job));
        }
        let list = ListView::new(ListKind::Duplicates, &self.root, &self.progress);
        self.panel = Some(Box::new(Panel::List(list)));
        self.show_sets();
    }

    fn tick_compare(&mut self) {
        if self
            .comparing
            .as_ref()
            .is_some_and(|(_, job)| job.is_finished())
            && let Some((_, job)) = self.comparing.take()
        {
            self.dupes = Some(job.join().unwrap_or_default());
            self.show_sets();
        }
    }

    fn show_sets(&mut self) {
        if let Some(Panel::List(l)) = self.panel.as_deref_mut()
            && l.kind == ListKind::Duplicates
        {
            let sets = self.dupes.as_deref().unwrap_or_default();
            l.items = dupes::listed(sets, LIST_LIMIT);
            l.nav.selected = l.nav.selected.min(l.items.len().saturating_sub(1));
        }
    }

    pub fn selected_node(&self) -> &Node {
        tree::node(&self.root, &self.rows, self.selected)
    }

    fn refresh(&mut self) {
        let keep: *const Node = if self.rows.is_empty() {
            Arc::as_ptr(&self.root)
        } else {
            self.selected_node()
        };
        if self.progress.slim {
            tree::load_open(&self.root, &self.path, &self.progress);
        }
        let (rows, found) = tree::build(&self.root, keep);
        self.rows = rows;
        self.selected = found.unwrap_or(self.selected).min(self.rows.len() - 1);
    }

    fn move_by(&mut self, delta: isize) {
        let last = self.rows.len() - 1;
        self.selected = self.selected.saturating_add_signed(delta).min(last);
    }

    fn on_key(&mut self, code: KeyCode) {
        let page = self.page.max(1) as isize;
        match code {
            KeyCode::Up | KeyCode::Char('k') => self.move_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_by(1),
            KeyCode::PageUp => self.move_by(-page),
            KeyCode::PageDown => self.move_by(page),
            KeyCode::Home | KeyCode::Char('g') => self.selected = 0,
            KeyCode::End | KeyCode::Char('G') => self.selected = self.rows.len() - 1,
            KeyCode::Right | KeyCode::Char('l') => self.open(),
            KeyCode::Enter | KeyCode::Char(' ') => self.toggle(),
            KeyCode::Left | KeyCode::Char('h') => self.close(),
            _ => {}
        }
    }

    fn is_open(&self) -> bool {
        let n = self.selected_node();
        n.expanded.load(Relaxed) && n.can_expand()
    }

    fn set_open(&mut self, open: bool) {
        self.selected_node().expanded.store(open, Relaxed);
        self.refresh();
    }

    /// Opens the selected folder; on an already open one, steps into it.
    fn open(&mut self) {
        if self.is_open() {
            self.move_by(1);
        } else if self.selected_node().can_expand() {
            self.set_open(true);
        }
    }

    fn toggle(&mut self) {
        if self.selected_node().can_expand() {
            let open = self.is_open();
            self.set_open(!open);
        }
    }

    /// Closes the selected folder; on a closed one, jumps to its parent.
    fn close(&mut self) {
        let parent = self.rows[self.selected].parent;
        if self.is_open() {
            self.set_open(false);
        } else if parent != NONE {
            self.selected = parent as usize;
        }
    }
}

impl ListView {
    fn new(kind: ListKind, root: &Node, progress: &Progress) -> Self {
        ListView {
            kind,
            query: String::new(),
            items: Self::build(kind, root, "", progress),
            pending: false,
            nav: ListNav::new(),
            built: Instant::now(),
        }
    }

    fn build(kind: ListKind, root: &Node, query: &str, progress: &Progress) -> Vec<Listed> {
        let kept = match kind {
            ListKind::LargestFiles => tree::largest_files(root, LIST_LIMIT),
            ListKind::Junk => return tree::junk_folders(root, LIST_LIMIT),
            ListKind::Search => tree::search(root, query, LIST_LIMIT),
            // Comparing takes a while: `TreeView` fills the list when done.
            ListKind::Duplicates => return Vec::new(),
        };
        let asks_nothing = kind == ListKind::Search && query.is_empty();
        if !progress.slim || asks_nothing {
            return kept;
        }
        tree::from_disk(root, query, LIST_LIMIT, progress, kept)
    }

    /// Re-reads the sizes; the selection stays on its entry if still listed.
    fn rebuild(&mut self, root: &Node, progress: &Progress) {
        let nav = &mut self.nav;
        let keep = self.items.get(nav.selected).map(|i| i.path.clone());
        self.items = Self::build(self.kind, root, &self.query, progress);
        self.pending = false;
        self.built = Instant::now();
        let found = keep.and_then(|k| self.items.iter().position(|i| i.path == k));
        nav.selected = found
            .unwrap_or(nav.selected)
            .min(self.items.len().saturating_sub(1));
    }
}

impl ListNav {
    fn new() -> Self {
        ListNav {
            selected: 0,
            offset: 0,
            page: 10,
        }
    }

    fn on_key(&mut self, code: KeyCode, len: usize) {
        let last = len.saturating_sub(1);
        let page = self.page.max(1);
        self.selected = match code {
            KeyCode::Up | KeyCode::Char('k') => self.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.selected + 1,
            KeyCode::PageUp => self.selected.saturating_sub(page),
            KeyCode::PageDown => self.selected + page,
            KeyCode::Home | KeyCode::Char('g') => 0,
            KeyCode::End | KeyCode::Char('G') => last,
            _ => self.selected,
        }
        .min(last);
    }
}

#[cfg(test)]
impl App {
    /// An app showing `screen`, without listing the real disks or asking
    /// crates.io for updates.
    pub fn for_test(screen: Screen, disks: Vec<DiskEntry>) -> Self {
        App {
            screen,
            disks,
            disk_selected: 0,
            input: None,
            message: None,
            notice: None,
            confirm: None,
            searching: false,
            update: None,
            quit: false,
            slim: false,
            list_area: Rect::default(),
            disk_offset: 0,
            pool: Arc::new(
                rayon::ThreadPoolBuilder::new()
                    .num_threads(1)
                    .build()
                    .unwrap(),
            ),
            update_rx: std::sync::mpsc::channel().1,
            trash: Arc::new(platform::trash),
            delete: Arc::new(platform::delete),
        }
    }
}

#[cfg(test)]
impl TreeView {
    /// The view of a scan of `root` that already finished, in `secs`.
    pub fn finished(root: Node, files: u64, dirs: u64, secs: f64) -> Self {
        let progress = Progress::default();
        progress.files.store(files, Relaxed);
        progress.dirs.store(dirs, Relaxed);
        root.expanded.store(true, Relaxed);
        let mut view = TreeView {
            path: PathBuf::from(&*root.name),
            root: Arc::new(root),
            rows: Vec::new(),
            selected: 0,
            offset: 0,
            page: 10,
            progress: Arc::new(progress),
            panel: None,
            marks: BTreeSet::new(),
            dupes: None,
            removing: None,
            comparing: None,
            started: Instant::now(),
            finished: Some(Duration::from_secs_f64(secs)),
            job: None,
        };
        view.refresh();
        view
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Mutex;

    #[test]
    fn tilde_expands_to_home_only_as_a_prefix() {
        let home = platform::home_dir().unwrap().to_string_lossy().into_owned();
        assert_eq!(expand_tilde("~"), PathBuf::from(&home));
        assert_eq!(expand_tilde("~/x"), PathBuf::from(format!("{home}/x")));
        assert_eq!(expand_tilde("~user"), PathBuf::from("~user"));
        assert_eq!(expand_tilde("/a/~"), PathBuf::from("/a/~"));
    }

    /// `root/` (open) > `a/` (closed, holds `a1`), then the smaller file `b`.
    fn view(tag: &str) -> TreeView {
        let dir = std::env::temp_dir().join(format!("spacejunk-app-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a")).unwrap();
        fs::write(dir.join("a/a1"), vec![1u8; 256 * 1024]).unwrap();
        fs::write(dir.join("b"), vec![1u8; 4096]).unwrap();
        let mut v = TreeView::start(&dir, Arc::new(build_pool()), false).unwrap();
        v.job.take().unwrap().join().unwrap();
        fs::remove_dir_all(&dir).unwrap();
        v.refresh();
        v
    }

    fn selected_name(v: &TreeView) -> &str {
        &v.selected_node().name
    }

    fn files_root(small: u64) -> Node {
        Node::fake_dir(
            "/r",
            vec![
                Node::fake_dir("a", vec![Node::fake_file("big", 50)]),
                Node::fake_file("small", small),
            ],
        )
    }

    fn file_names(files: &ListView) -> Vec<String> {
        let names = files.items.iter().map(|i| i.path.file_name().unwrap());
        names.map(|n| n.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn f_lists_the_largest_files_and_esc_goes_back_to_the_tree() {
        let view = TreeView::finished(files_root(1), 2, 2, 0.1);
        let mut app = App::for_test(Screen::Tree(Box::new(view)), Vec::new());
        app.on_key(KeyCode::Char('f').into());
        app.on_key(KeyCode::Down.into());
        let Screen::Tree(view) = &app.screen else {
            unreachable!()
        };
        let Some(Panel::List(files)) = view.panel.as_deref() else {
            panic!("files view not open")
        };
        assert_eq!(file_names(files), ["big", "small"]);
        assert_eq!(files.nav.selected, 1);
        app.on_key(KeyCode::Esc.into());
        let Screen::Tree(view) = &app.screen else {
            panic!("Esc left the scan instead of the files view")
        };
        assert!(view.panel.is_none());
    }

    #[test]
    fn e_lists_unreadable_folders_and_f_switches_lists() {
        let view = TreeView::finished(files_root(1), 2, 2, 0.1);
        view.progress
            .failed
            .lock()
            .unwrap()
            .push(("/r/locked".into(), "Permission denied".into()));
        let mut app = App::for_test(Screen::Tree(Box::new(view)), Vec::new());
        let panel = |app: &App| match &app.screen {
            Screen::Tree(v) => match v.panel.as_deref() {
                None => "tree",
                Some(Panel::List(_)) => "files",
                Some(Panel::Errors(_)) => "errors",
            },
            Screen::Disks => "disks",
        };
        app.on_key(KeyCode::Char('e').into());
        assert_eq!(panel(&app), "errors");
        let Screen::Tree(view) = &app.screen else {
            unreachable!()
        };
        assert_eq!(view.panel_selection(), Some(PathBuf::from("/r/locked")));
        app.on_key(KeyCode::Char('f').into());
        assert_eq!(panel(&app), "files");
        app.on_key(KeyCode::Char('f').into());
        assert_eq!(panel(&app), "tree");
    }

    fn mouse(kind: MouseEventKind, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column: 10,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn click_selects_a_line_and_a_second_click_opens_it() {
        let view = TreeView::finished(files_root(1), 2, 2, 0.1); // /r, a/, small
        let mut app = App::for_test(Screen::Tree(Box::new(view)), Vec::new());
        app.list_area = Rect::new(1, 3, 78, 6);
        let click = MouseEventKind::Down(MouseButton::Left);
        app.on_mouse(mouse(click, 4));
        let Screen::Tree(view) = &app.screen else {
            unreachable!()
        };
        assert_eq!(selected_name(view), "a");
        assert_eq!(view.rows.len(), 3);
        app.on_mouse(mouse(click, 4));
        app.on_mouse(mouse(click, 1)); // outside the list: ignored
        app.on_mouse(mouse(click, 8)); // below the last row: ignored
        let Screen::Tree(view) = &app.screen else {
            unreachable!()
        };
        assert_eq!(view.rows.len(), 4, "a opened");
        assert_eq!(selected_name(view), "a");
    }

    #[test]
    fn the_selection_follows_the_pointer_and_a_click_then_opens() {
        let view = TreeView::finished(files_root(1), 2, 2, 0.1); // /r, a/, small
        let mut app = App::for_test(Screen::Tree(Box::new(view)), Vec::new());
        app.list_area = Rect::new(1, 3, 78, 6);
        app.on_mouse(mouse(MouseEventKind::Moved, 5));
        assert_eq!(selected_name(tree(&app)), "small");
        app.on_mouse(mouse(MouseEventKind::Moved, 8)); // below the last row
        app.on_mouse(mouse(MouseEventKind::Moved, 1)); // outside the list
        assert_eq!(selected_name(tree(&app)), "small", "kept");
        app.on_mouse(mouse(MouseEventKind::Moved, 4));
        assert_eq!(tree(&app).rows.len(), 3, "pointing does not open");
        app.on_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 4));
        assert_eq!(tree(&app).rows.len(), 4, "one click opens a/");
    }

    #[test]
    fn wheel_moves_the_selection_three_lines() {
        let view = TreeView::finished(files_root(1), 2, 2, 0.1);
        let mut app = App::for_test(Screen::Tree(Box::new(view)), Vec::new());
        app.on_key(KeyCode::Char('f').into());
        app.on_mouse(mouse(MouseEventKind::ScrollDown, 0));
        let Screen::Tree(view) = &app.screen else {
            unreachable!()
        };
        let Some(Panel::List(files)) = view.panel.as_deref() else {
            panic!("files view not open")
        };
        assert_eq!(files.nav.selected, 1, "clamped to the last of 2 files");
    }

    fn trash_app() -> App {
        let view = TreeView::finished(files_root(1), 2, 2, 0.1); // /r, a/, small
        let mut app = App::for_test(Screen::Tree(Box::new(view)), Vec::new());
        app.trash = recorder(TRASHED.with(Arc::clone));
        app.delete = recorder(DELETED.with(Arc::clone));
        app
    }

    type Log = Arc<Mutex<Vec<PathBuf>>>;

    // Per test thread; the deleting thread gets a handle.
    thread_local! {
        static TRASHED: Log = Log::default();
        static DELETED: Log = Log::default();
    }

    fn recorder(log: Log) -> Remover {
        Arc::new(move |path| {
            log.lock().unwrap().push(path.to_path_buf());
            Ok(())
        })
    }

    /// Waits for the background work, as the event loop would.
    fn settle(app: &mut App) {
        while app.is_busy() {
            thread::sleep(Duration::from_millis(1));
            app.tick();
        }
    }

    fn tree(app: &App) -> &TreeView {
        let Screen::Tree(view) = &app.screen else {
            panic!("not on the tree")
        };
        view
    }

    #[test]
    fn d_asks_first_and_y_moves_to_the_trash() {
        let mut app = trash_app();
        app.on_key(KeyCode::Down.into()); // a/
        app.on_key(KeyCode::Char('d').into());
        let a = PathBuf::from("/r").join("a");
        assert_eq!(
            app.confirm.as_ref().map(|c| c.paths.clone()),
            Some(vec![a.clone()])
        );
        app.on_key(KeyCode::Char('n').into());
        assert!(app.confirm.is_none(), "any other key cancels");
        assert!(TRASHED.with(|t| t.lock().unwrap().is_empty()));

        app.on_key(KeyCode::Char('d').into());
        app.on_key(KeyCode::Char('y').into());
        settle(&mut app);
        assert_eq!(TRASHED.with(|t| t.lock().unwrap().clone()), [a]);
        let view = tree(&app);
        assert_eq!(view.root.size(), 1, "a's 50 bytes left the total");
        assert_eq!(view.rows.len(), 2, "/r and small");
        assert!(app.notice.as_deref().unwrap().contains("(50 B)"));
    }

    #[test]
    fn shift_d_deletes_for_good_and_not_through_the_trash() {
        let mut app = trash_app();
        app.on_key(KeyCode::Down.into()); // a/
        app.on_key(KeyCode::Char('D').into());
        app.on_key(KeyCode::Char('n').into());
        assert!(DELETED.with(|t| t.lock().unwrap().is_empty()), "n cancels");
        app.on_key(KeyCode::Char('D').into());
        app.on_key(KeyCode::Char('y').into());
        settle(&mut app);
        let a = PathBuf::from("/r").join("a");
        assert_eq!(DELETED.with(|t| t.lock().unwrap().clone()), [a]);
        assert!(TRASHED.with(|t| t.lock().unwrap().is_empty()));
        assert_eq!(tree(&app).root.size(), 1);
        assert!(app.notice.as_deref().unwrap().starts_with("Permanently"));
    }

    #[test]
    fn x_marks_entries_and_d_removes_all_of_them_once() {
        let mut app = trash_app(); // /r, a/, small
        type_keys(&mut app, "x"); // the scanned folder cannot be marked
        assert!(tree(&app).marks.is_empty());
        app.on_key(KeyCode::Up.into());
        app.on_key(KeyCode::Down.into());
        app.on_key(KeyCode::Right.into()); // /r, a/, big, small
        type_keys(&mut app, "xxx"); // moves down: a, big, small
        assert_eq!(tree(&app).marks.len(), 3);
        type_keys(&mut app, "d");
        let confirm = app.confirm.as_ref().unwrap();
        assert_eq!(confirm.size, 51, "big is counted with a/");
        assert_eq!(confirm.what(), "2 marked items");
        type_keys(&mut app, "y");
        settle(&mut app);
        let r = PathBuf::from("/r");
        assert_eq!(
            TRASHED.with(|t| t.lock().unwrap().clone()),
            [r.join("a"), r.join("small")]
        );
        assert!(tree(&app).marks.is_empty());
        assert_eq!(tree(&app).root.size(), 0);
    }

    #[test]
    fn marks_toggle_in_a_list_and_capital_x_clears_them() {
        let mut app = trash_app();
        type_keys(&mut app, "fxx");
        assert_eq!(tree(&app).marks.len(), 2);
        app.on_key(KeyCode::Up.into());
        app.on_key(KeyCode::Up.into());
        type_keys(&mut app, "x");
        assert_eq!(tree(&app).marks.len(), 1);
        type_keys(&mut app, "X");
        assert!(tree(&app).marks.is_empty());
    }

    #[test]
    fn a_click_on_the_checkbox_marks_without_opening() {
        let view = TreeView::finished(files_root(1), 2, 2, 0.1); // /r, a/, small
        let mut app = App::for_test(Screen::Tree(Box::new(view)), Vec::new());
        app.list_area = Rect::new(1, 3, 78, 6);
        let mut click = mouse(MouseEventKind::Down(MouseButton::Left), 4);
        click.column = 2;
        app.on_mouse(click);
        assert_eq!(tree(&app).marks.len(), 1);
        app.on_mouse(click);
        assert!(tree(&app).marks.is_empty());
        assert_eq!(tree(&app).rows.len(), 3, "a/ was not opened");
    }

    #[test]
    fn a_failed_removal_stays_in_the_tree_and_marked() {
        let mut app = trash_app();
        app.trash = Arc::new(|path| {
            if path.ends_with("small") {
                return Err(io::Error::other("busy"));
            }
            Ok(())
        });
        app.on_key(KeyCode::Down.into());
        type_keys(&mut app, "xxdy"); // a/ and small
        settle(&mut app);
        assert_eq!(tree(&app).root.size(), 1);
        assert_eq!(tree(&app).marks.len(), 1);
        assert!(app.message.as_deref().unwrap().contains("busy"));
    }

    #[test]
    fn a_running_deletion_holds_quit_rescan_leaving_and_another_delete() {
        let mut app = trash_app();
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        app.delete = Arc::new(move |_| {
            let _ = wait.lock().unwrap().recv();
            Ok(())
        });
        app.on_key(KeyCode::Down.into()); // a/
        type_keys(&mut app, "Dy");
        assert!(app.is_busy());
        for key in ['q', 'r', 'b'] {
            app.on_key(KeyCode::Char(key).into());
            assert!(!app.quit && tree(&app).removing.is_some(), "{key}");
            assert!(app.message.as_deref().unwrap().contains("wait"), "{key}");
        }
        app.on_key(KeyCode::Down.into()); // moving around still works
        type_keys(&mut app, "d");
        assert!(app.confirm.is_none());
        release.send(()).unwrap();
        settle(&mut app);
        assert_eq!(tree(&app).root.size(), 1);
        assert!(app.notice.as_deref().unwrap().starts_with("Permanently"));
    }

    #[test]
    fn u_lists_duplicates_and_warns_when_no_copy_would_be_left() {
        let dir = std::env::temp_dir().join(format!("spacejunk-u-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for name in ["one", "two"] {
            fs::write(dir.join(name), vec![7u8; 2 * 1024 * 1024]).unwrap();
        }
        let mut app = App::for_test(Screen::Disks, Vec::new());
        app.trash = Arc::new(|_| Ok(()));
        app.start_scan(&dir);
        while app.is_busy() {
            app.tick();
        }
        type_keys(&mut app, "u");
        while app.is_busy() {
            app.tick();
        }
        assert_eq!(listed(&app), ["one", "two"]);
        type_keys(&mut app, "xxd");
        assert_eq!(app.confirm.as_ref().unwrap().whole_sets, 1);
        type_keys(&mut app, "n");
        type_keys(&mut app, "X");
        type_keys(&mut app, "d");
        assert_eq!(app.confirm.as_ref().unwrap().whole_sets, 0);
        type_keys(&mut app, "y");
        settle(&mut app);
        assert!(listed(&app).is_empty(), "a single copy is no duplicate");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn d_refuses_the_scanned_folder_itself() {
        let mut app = trash_app();
        app.on_key(KeyCode::Char('d').into());
        assert!(app.confirm.is_none());
        assert!(app.message.is_some());
    }

    #[test]
    fn d_in_the_largest_files_list_trashes_that_file() {
        let mut app = trash_app();
        app.on_key(KeyCode::Char('f').into());
        app.on_key(KeyCode::Char('d').into());
        app.on_key(KeyCode::Char('y').into());
        settle(&mut app);
        let big = PathBuf::from("/r").join("a").join("big");
        assert_eq!(TRASHED.with(|t| t.lock().unwrap().clone()), [big]);
        let Some(Panel::List(files)) = tree(&app).panel.as_deref() else {
            panic!("files view closed")
        };
        assert_eq!(file_names(files), ["small"]);
    }

    #[cfg(unix)]
    #[test]
    fn d_refuses_system_folders() {
        let root = Node::fake_dir(
            "/",
            vec![Node::fake_dir("usr", vec![Node::fake_file("x", 9)])],
        );
        let view = TreeView::finished(root, 1, 2, 0.1);
        let mut app = App::for_test(Screen::Tree(Box::new(view)), Vec::new());
        app.on_key(KeyCode::Down.into());
        app.on_key(KeyCode::Char('d').into());
        assert!(app.confirm.is_none());
        assert!(app.message.as_deref().unwrap().contains("system"));
    }

    #[test]
    fn c_lists_the_junk_and_d_can_trash_it() {
        let root = Node::fake_dir(
            "/r",
            vec![Node::fake_dir(
                "app",
                vec![Node::fake_dir("__pycache__", vec![Node::fake_file("x", 7)])],
            )],
        );
        let mut app = App::for_test(
            Screen::Tree(Box::new(TreeView::finished(root, 1, 3, 0.1))),
            Vec::new(),
        );
        app.trash = Arc::new(|_| Ok(()));
        app.on_key(KeyCode::Char('c').into());
        let Some(Panel::List(junk)) = tree(&app).panel.as_deref() else {
            panic!("junk list not open")
        };
        assert_eq!(junk.kind, ListKind::Junk);
        assert_eq!(file_names(junk), ["__pycache__"]);
        app.on_key(KeyCode::Char('d').into());
        app.on_key(KeyCode::Char('y').into());
        settle(&mut app);
        assert_eq!(tree(&app).root.size(), 0);
        app.on_key(KeyCode::Char('c').into());
        assert!(tree(&app).panel.is_none(), "c again closes it");
    }

    fn search_results(app: &App) -> Option<Vec<String>> {
        match tree(app).panel.as_deref() {
            Some(Panel::List(l)) if l.kind == ListKind::Search => Some(file_names(l)),
            _ => None,
        }
    }

    fn type_keys(app: &mut App, keys: &str) {
        for c in keys.chars() {
            app.on_key(KeyCode::Char(c).into());
        }
    }

    #[test]
    fn slash_searches_as_you_type() {
        let mut app = trash_app(); // /r: a/ (big), small
        type_keys(&mut app, "/");
        assert!(app.searching);
        assert_eq!(search_results(&app), Some(vec![]));
        type_keys(&mut app, "BI");
        assert_eq!(search_results(&app), Some(vec!["big".to_owned()]));
        app.on_key(KeyCode::Backspace.into());
        app.on_key(KeyCode::Backspace.into());
        type_keys(&mut app, "a");
        let both = vec!["a".to_owned(), "small".to_owned()];
        assert_eq!(search_results(&app), Some(both));
    }

    #[test]
    fn enter_browses_the_results_slash_edits_esc_cancels() {
        let mut app = trash_app();
        type_keys(&mut app, "/a");
        app.on_key(KeyCode::Enter.into());
        assert!(!app.searching, "Enter keeps the results to browse");
        app.on_key(KeyCode::Down.into());
        let Some(Panel::List(l)) = tree(&app).panel.as_deref() else {
            panic!("results closed")
        };
        assert_eq!(l.nav.selected, 1);
        type_keys(&mut app, "/");
        assert!(app.searching, "/ edits the search again");
        app.on_key(KeyCode::Esc.into());
        assert!(!app.searching);
        assert!(tree(&app).panel.is_none(), "Esc while typing cancels");
    }

    #[test]
    fn files_selection_follows_its_file_when_the_list_reorders() {
        let mut files = ListView::new(ListKind::LargestFiles, &files_root(1), &Progress::default());
        files.nav.selected = 1; // small
        files.rebuild(&files_root(100), &Progress::default()); // small is now the largest
        assert_eq!(file_names(&files), ["small", "big"]);
        assert_eq!(files.nav.selected, 0);
    }

    #[test]
    fn right_opens_then_steps_in_left_closes_then_goes_up() {
        let mut v = view("nav");
        v.on_key(KeyCode::Down);
        assert_eq!(selected_name(&v), "a");
        v.on_key(KeyCode::Right);
        assert_eq!(v.rows.len(), 4, "a opened");
        v.on_key(KeyCode::Right);
        assert_eq!(selected_name(&v), "a1", "stepped into a");
        v.on_key(KeyCode::Left);
        assert_eq!(selected_name(&v), "a", "leaf jumps to parent");
        v.on_key(KeyCode::Left);
        assert_eq!(v.rows.len(), 3, "a closed");
        assert_eq!(selected_name(&v), "a");
    }

    #[test]
    fn movement_is_clamped() {
        let mut v = view("clamp");
        v.on_key(KeyCode::Up);
        assert_eq!(v.selected, 0);
        v.on_key(KeyCode::PageDown);
        assert_eq!(selected_name(&v), "b");
        v.on_key(KeyCode::Enter);
        assert_eq!(v.rows.len(), 3, "a file does not toggle");
    }

    #[test]
    fn selection_follows_its_node_when_rows_reorder() {
        let mut v = view("follow");
        v.on_key(KeyCode::End);
        assert_eq!(selected_name(&v), "b");
        let a = v.root.children().iter().find(|c| &*c.name == "a").unwrap();
        a.expanded.store(true, Relaxed); // `a` gains a row above `b`
        v.refresh();
        assert_eq!(selected_name(&v), "b");
        assert_eq!(v.selected, 3);
    }

    /// A `--slim` view of `code/big` (64 KiB) and `code/small`.
    fn slim_app(tag: &str) -> (App, PathBuf) {
        let dir = std::env::temp_dir().join(format!("spacejunk-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("code")).unwrap();
        fs::write(dir.join("code/big"), vec![1u8; 64 * 1024]).unwrap();
        fs::write(dir.join("code/small"), vec![1u8; 4096]).unwrap();
        let mut app = App::for_test(Screen::Disks, Vec::new());
        app.slim = true;
        app.start_scan(&dir);
        while app.is_busy() {
            app.tick();
        }
        (app, dir)
    }

    fn press(app: &mut App, code: KeyCode) {
        app.on_key(KeyEvent::from(code));
    }

    fn listed(app: &App) -> Vec<String> {
        let Some(Panel::List(list)) = tree(app).panel.as_deref() else {
            panic!("no list open");
        };
        let names = list.items.iter().map(|i| i.path.file_name().unwrap());
        names.map(|n| n.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn slim_reads_the_files_when_a_folder_opens_and_for_f() {
        let (mut app, dir) = slim_app("slim-open");
        assert_eq!(tree(&app).rows.len(), 2, "root and code/");
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Right);
        assert_eq!(tree(&app).rows.len(), 4);
        press(&mut app, KeyCode::Char('f'));
        assert_eq!(listed(&app), ["big", "small"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn slim_searches_on_enter_and_can_delete_a_result() {
        let (mut app, dir) = slim_app("slim-search");
        app.trash = Arc::new(|_| Ok(()));
        press(&mut app, KeyCode::Char('/'));
        "big"
            .chars()
            .for_each(|c| press(&mut app, KeyCode::Char(c)));
        assert!(listed(&app).is_empty(), "nothing is read before Enter");
        press(&mut app, KeyCode::Enter);
        assert_eq!(listed(&app), ["big"]);
        press(&mut app, KeyCode::Char('d'));
        assert!(app.confirm.as_ref().is_some_and(|r| r.size >= 64 * 1024));
        fs::remove_dir_all(&dir).unwrap();
    }
}
