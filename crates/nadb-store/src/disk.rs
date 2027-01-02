//! The file layer: every change to a file that must survive a power cut goes
//! through here (the log, hard state and log base of a node too).
//!
//! In normal use each call is the `std::fs` one after a look at one flag. A
//! test can `watch` a directory: it then sees every change under it in order,
//! can make it fail, and can work out what a power cut would leave
//! (crates/nadb-power). Reading needs no watching.

use std::fs::{self, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, RwLock};

/// One change. `file` names an open file (not a path: a file keeps its name
/// when it is renamed).
#[derive(Clone, Debug, PartialEq)]
pub enum Change<'a> {
    /// Opened for writing.
    Open { file: u64, path: &'a Path, create: bool, truncate: bool },
    Write { file: u64, at: u64, data: &'a [u8] },
    SetLen { file: u64, len: u64 },
    Sync { file: u64 },
    /// These bytes of it, and nothing else.
    SyncPart { file: u64, at: u64, len: u64 },
    MakeDir { path: &'a Path },
    SyncDir { path: &'a Path },
    Rename { from: &'a Path, to: &'a Path },
    Remove { path: &'a Path },
    /// A directory with all that is in it.
    RemoveDir { path: &'a Path },
}

pub trait Watch: Send + Sync {
    /// `act` makes the change; without it the change does not happen.
    fn change(&self, what: Change, act: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()>;
    /// How many of `n` bytes one write call takes (at least 1).
    fn takes(&self, n: usize) -> usize {
        n
    }
    /// How many of `n` blocks `write_through` writes before the file system
    /// says that it cannot; all of them: it can.
    fn through(&self, n: usize) -> usize {
        n
    }
}

static WATCHED: AtomicBool = AtomicBool::new(false);
static WATCHERS: RwLock<Vec<(PathBuf, Arc<dyn Watch>)>> = RwLock::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(0);

/// Show `w` every change under `dir` from now on; None ends it. (Files
/// already open stay as they were opened.)
pub fn watch(dir: &Path, w: Option<Arc<dyn Watch>>) {
    let mut all = WATCHERS.write().unwrap_or_else(|p| p.into_inner());
    all.retain(|(d, _)| d != dir);
    all.extend(w.map(|w| (dir.to_path_buf(), w)));
    WATCHED.store(!all.is_empty(), Relaxed);
}

fn watcher(path: &Path) -> Option<Arc<dyn Watch>> {
    if !WATCHED.load(Relaxed) {
        return None;
    }
    let all = WATCHERS.read().unwrap_or_else(|p| p.into_inner());
    all.iter().find(|(d, _)| path.starts_with(d)).map(|(_, w)| w.clone())
}

fn change(path: &Path, what: Change, mut act: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    match watcher(path) {
        None => act(),
        Some(w) => w.change(what, &mut act),
    }
}

/// What `write_through` writes starts at a multiple of this, in the file and
/// in memory, and is as long as one.
pub const BLOCK: usize = 4096;

/// O_DIRECT | O_DSYNC; None: not known here, or not there.
const THROUGH: Option<i32> = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
    Some(0o40000 | 0o10000)
} else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    Some(0o200000 | 0o10000)
} else {
    None
};

/// A file open for writing.
pub struct File {
    f: fs::File,
    id: u64,
    watch: Option<Arc<dyn Watch>>,
    /// Once more, for `write_through`. Some(None): that does not work here.
    direct: Option<Option<fs::File>>,
}

impl File {
    fn open_with(path: &Path, create: bool, truncate: bool) -> io::Result<File> {
        let mut o = OpenOptions::new();
        o.read(true).write(true).create(create).truncate(truncate);
        let Some(w) = watcher(path) else {
            return Ok(File { f: o.open(path)?, id: 0, watch: None, direct: None });
        };
        // (The process id: two runs over one directory must not share names.)
        let id = (std::process::id() as u64) << 32 | NEXT.fetch_add(1, Relaxed);
        let mut f = None;
        w.change(Change::Open { file: id, path, create, truncate }, &mut || {
            f = Some(o.open(path)?);
            Ok(())
        })?;
        Ok(File { f: f.expect("the watcher let the open pass"), id, watch: Some(w), direct: None })
    }

    /// A new, empty file, in place of any there is.
    pub fn create(path: &Path) -> io::Result<File> {
        Self::open_with(path, true, true)
    }

    /// An existing file.
    pub fn open(path: &Path) -> io::Result<File> {
        Self::open_with(path, false, false)
    }

    fn change(&self, what: Change, mut act: impl FnMut() -> io::Result<()>) -> io::Result<()> {
        match &self.watch {
            None => act(),
            Some(w) => w.change(what, &mut act),
        }
    }

    pub fn len(&self) -> io::Result<u64> {
        Ok(self.f.metadata()?.len())
    }

    pub fn set_len(&self, len: u64) -> io::Result<()> {
        self.change(Change::SetLen { file: self.id, len }, || self.f.set_len(len))
    }

    /// The contents, and the length if it changed, are on the disk after this.
    pub fn sync_data(&self) -> io::Result<()> {
        self.change(Change::Sync { file: self.id }, || self.f.sync_data())
    }

    pub fn sync_all(&self) -> io::Result<()> {
        self.change(Change::Sync { file: self.id }, || self.f.sync_all())
    }

    pub fn write_all_at(&self, mut data: &[u8], mut at: u64) -> io::Result<()> {
        let Some(w) = &self.watch else { return self.f.write_all_at(data, at) };
        while !data.is_empty() {
            let n = w.takes(data.len());
            w.change(Change::Write { file: self.id, at, data: &data[..n] }, &mut || self.f.write_all_at(&data[..n], at))?;
            (data, at) = (&data[n..], at + n as u64);
        }
        Ok(())
    }

    /// Is `write_through` worth a try?
    pub fn may_through(&self) -> bool {
        THROUGH.is_some() && !matches!(self.direct, Some(None))
    }

    /// `data` is on the disk after this, and nothing else that was written:
    /// it goes past the kernel's memory and through the disk's own. With a
    /// disk that can do that (FUA) it neither takes other files' data along
    /// nor waits for their flushes; for any other the kernel adds a flush.
    /// `path` is this file's. False: not possible here, and nothing is
    /// certain; write and sync it.
    pub fn write_through(&mut self, path: &Path, data: &[u8], at: u64) -> io::Result<bool> {
        let len = data.len();
        assert!(at % BLOCK as u64 == 0 && len % BLOCK == 0 && data.as_ptr() as usize % BLOCK == 0);
        if let Some(w) = &self.watch {
            let data = &data[..w.through(data.len() / BLOCK) * BLOCK];
            let all = data.len() == len;
            if !data.is_empty() {
                self.write_all_at(data, at)?;
                self.change(Change::SyncPart { file: self.id, at, len: data.len() as u64 }, || self.f.sync_data())?;
            }
            if !all {
                self.direct = Some(None);
            }
            return Ok(all);
        }
        let open = || fs::OpenOptions::new().write(true).custom_flags(THROUGH?).open(path).ok();
        let Some(f) = self.direct.get_or_insert_with(open) else { return Ok(false) };
        match f.write_all_at(data, at) {
            // (A disk with larger blocks, or a file system that says so late.)
            Err(e) if e.kind() == io::ErrorKind::InvalidInput => {
                self.direct = Some(None);
                Ok(false)
            }
            done => done.map(|_| true),
        }
    }

    /// The same as `write_all_at` inside one sector: the kernel takes it whole, and a power cut
    /// leaves the old sector or the new one.
    pub fn write_sector_at(&self, data: &[u8], at: u64) -> io::Result<()> {
        assert!(at % 512 + data.len() as u64 <= 512);
        self.change(Change::Write { file: self.id, at, data }, || self.f.write_all_at(data, at))
    }
}

impl Write for File {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let Some(w) = &self.watch else { return self.f.write(data) };
        let at = self.f.stream_position()?;
        let n = w.takes(data.len());
        w.change(Change::Write { file: self.id, at, data: &data[..n] }, &mut || self.f.write_all_at(&data[..n], at))?;
        self.f.seek(SeekFrom::Start(at + n as u64))?;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for File {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.f.seek(to)
    }
}

/// Names made, changed and removed in `dir` are on the disk after this.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    change(dir, Change::SyncDir { path: dir }, || fs::File::open(dir)?.sync_all())
}

/// `path` itself is in its directory after a power cut.
pub fn sync_parent(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(up) if up.as_os_str().is_empty() => sync_dir(Path::new(".")),
        Some(up) => sync_dir(up),
        None => Ok(()),
    }
}

pub fn create_dir_all(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    if let Some(up) = dir.parent().filter(|up| !up.as_os_str().is_empty()) {
        create_dir_all(up)?;
    }
    // (Another node that starts at the same moment may have made it since we looked.)
    change(dir, Change::MakeDir { path: dir }, || match fs::create_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(()),
        made => made,
    })
}

pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    change(from, Change::Rename { from, to }, || fs::rename(from, to))
}

pub fn remove_file(path: &Path) -> io::Result<()> {
    change(path, Change::Remove { path }, || fs::remove_file(path))
}

pub fn remove_dir_all(dir: &Path) -> io::Result<()> {
    if !dir.exists() {
        return Err(io::ErrorKind::NotFound.into());
    }
    change(dir, Change::RemoveDir { path: dir }, || fs::remove_dir_all(dir))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::fd::AsRawFd;

    #[repr(align(4096))]
    struct Blocks([u8; 2 * BLOCK]);

    /// The file opened for it says what the kernel was asked for, and both
    /// ways of writing see what the other wrote.
    #[test]
    fn what_is_written_through_is_in_the_file() {
        let dir = std::env::temp_dir().join(format!("nadb-through-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f");
        let mut f = File::create(&path).unwrap();
        f.write_all_at(&[1; 3 * BLOCK], 0).unwrap();
        let b = Box::new(Blocks([2; 2 * BLOCK]));
        if f.write_through(&path, &b.0, BLOCK as u64).unwrap() {
            let fd = f.direct.as_ref().unwrap().as_ref().unwrap().as_raw_fd();
            let info = fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).unwrap();
            let flags = info.lines().find_map(|l| l.strip_prefix("flags:")).unwrap().trim();
            let flags = i32::from_str_radix(flags, 8).unwrap();
            assert_eq!(flags & THROUGH.unwrap(), THROUGH.unwrap(), "{flags:o}");
            f.write_all_at(&[3; 10], 2 * BLOCK as u64).unwrap();
            let now = [&[1; BLOCK][..], &[2; BLOCK], &[3; 10], &[2; BLOCK - 10]].concat();
            assert!(fs::read(&path).unwrap() == now);
        }
        // Where the file system has no such thing it is said, and no error.
        f.direct = Some(None);
        assert!(!f.may_through() && !f.write_through(&path, &b.0, 0).unwrap());
        let _ = fs::remove_dir_all(&dir);
    }
}
