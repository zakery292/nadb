//! What a power cut leaves of nadb's files (docs/00, T4).
//!
//! A `Recorder` watches a directory through the file layer (nadb-store
//! `disk`) and writes down every change in order. The changes up to any
//! moment make a `Disk`: what is on it for certain (synced) and what is
//! still on its way. `Disk::cut` gives one state the power cut may leave:
//! - a sector (512 bytes) holds what it held after some unsynced write or
//!   before all of them; each sector for itself, or a page (4 KiB) at once
//! - a file has the length it had before or after some unsynced change; what
//!   was not written of it is zeros
//! - names made, changed or removed are lost if their directory was not
//!   synced; changes to the same name keep their order, others have none.
//!
//! One recorded run so gives as many power cuts as wanted, at any point.

pub mod trace;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use nadb_core::SmallRng;
use nadb_store::disk::{self, Change, Watch};

const SECTOR: usize = 512;
const PAGE: usize = 4096;

/// A `Change` that keeps what it names; paths are below the watched directory.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Open { file: u64, path: PathBuf, create: bool, truncate: bool },
    Write { file: u64, at: u64, data: Arc<Vec<u8>> },
    SetLen { file: u64, len: u64 },
    Sync { file: u64 },
    SyncPart { file: u64, at: u64, len: u64 },
    /// It gave an error. What it was to write may be lost without another:
    /// the kernel reports it once and then takes the pages for written.
    SyncFailed { file: u64 },
    MakeDir { path: PathBuf },
    SyncDir { path: PathBuf },
    Rename { from: PathBuf, to: PathBuf },
    Remove { path: PathBuf },
    RemoveDir { path: PathBuf },
}

impl Op {
    fn new(c: &Change, root: &Path) -> Op {
        let p = |path: &Path| path.strip_prefix(root).expect("below the watched directory").to_path_buf();
        match *c {
            Change::Open { file, path, create, truncate } => Op::Open { file, path: p(path), create, truncate },
            Change::Write { file, at, data } => Op::Write { file, at, data: Arc::new(data.to_vec()) },
            Change::SetLen { file, len } => Op::SetLen { file, len },
            Change::Sync { file } => Op::Sync { file },
            Change::SyncPart { file, at, len } => Op::SyncPart { file, at, len },
            Change::MakeDir { path } => Op::MakeDir { path: p(path) },
            Change::SyncDir { path } => Op::SyncDir { path: p(path) },
            Change::Rename { from, to } => Op::Rename { from: p(from), to: p(to) },
            Change::Remove { path } => Op::Remove { path: p(path) },
            Change::RemoveDir { path } => Op::RemoveDir { path: p(path) },
        }
    }
}

type Ino = usize;

#[derive(Clone, Debug)]
enum Data {
    Write(usize, Arc<Vec<u8>>),
    SetLen(usize),
}

impl Data {
    fn apply(&self, to: &mut Vec<u8>) {
        match self {
            Data::Write(at, d) => {
                to.resize(to.len().max(at + d.len()), 0);
                to[*at..at + d.len()].copy_from_slice(d);
            }
            Data::SetLen(n) => to.resize(*n, 0),
        }
    }
}

#[derive(Clone, Default)]
struct Inode {
    /// Of a directory: its names now. A directory has no data.
    names: Option<BTreeMap<String, Ino>>,
    /// The same, on the disk.
    synced_names: BTreeMap<String, Ino>,
    synced: Arc<Vec<u8>>,
    /// Changes since, oldest first; the first `failed` met a failed sync.
    pending: Vec<Data>,
    failed: usize,
}

type Name = (Ino, String);

/// Names set (or removed) in one step.
#[derive(Clone)]
struct NameChange(Vec<(Name, Option<Ino>)>);

impl NameChange {
    fn touches(&self, names: &BTreeSet<Name>) -> bool {
        self.0.iter().any(|(n, _)| names.contains(n))
    }
}

#[derive(Clone)]
pub struct Disk {
    inodes: Vec<Inode>,
    open: BTreeMap<u64, Ino>,
    pending: Vec<NameChange>,
}

/// Files and directories (None) by path.
pub type Image = BTreeMap<PathBuf, Option<Vec<u8>>>;

impl Disk {
    /// A disk that holds exactly `image`.
    pub fn new(image: &Image) -> Disk {
        let dir = Inode { names: Some(BTreeMap::new()), ..Inode::default() };
        let mut d = Disk { inodes: vec![dir.clone()], open: BTreeMap::new(), pending: Vec::new() };
        for (path, data) in image {
            let ino = d.inodes.len();
            d.inodes.push(match data {
                None => dir.clone(),
                Some(b) => Inode { synced: Arc::new(b.clone()), ..Inode::default() },
            });
            let (up, name) = d.place(path);
            d.inodes[up].names.as_mut().unwrap().insert(name.clone(), ino);
            d.inodes[up].synced_names.insert(name, ino);
        }
        d
    }

    fn find(&self, path: &Path) -> Option<Ino> {
        path.components().filter(|c| *c != Component::CurDir).try_fold(0, |ino, c| {
            self.inodes[ino].names.as_ref()?.get(c.as_os_str().to_str().unwrap()).copied()
        })
    }

    fn place(&self, path: &Path) -> Name {
        let up = self.find(path.parent().unwrap()).unwrap_or_else(|| panic!("no directory for {path:?}"));
        (up, path.file_name().unwrap().to_str().unwrap().to_string())
    }

    fn set_names(&mut self, sets: Vec<(Name, Option<Ino>)>) {
        for ((dir, name), to) in &sets {
            let names = self.inodes[*dir].names.as_mut().unwrap();
            match to {
                Some(ino) => names.insert(name.clone(), *ino),
                None => names.remove(name),
            };
        }
        self.pending.push(NameChange(sets));
    }

    pub fn apply(&mut self, op: &Op) {
        match op {
            Op::Open { file, path, create, truncate } => {
                let ino = self.find(path).unwrap_or_else(|| {
                    assert!(create, "{path:?} opened and not there");
                    self.inodes.push(Inode::default());
                    let ino = self.inodes.len() - 1;
                    self.set_names(vec![(self.place(path), Some(ino))]);
                    ino
                });
                self.open.insert(*file, ino);
                if *truncate {
                    self.apply(&Op::SetLen { file: *file, len: 0 });
                }
            }
            Op::Write { file, at, data } => self.file(*file).pending.push(Data::Write(*at as usize, data.clone())),
            Op::SetLen { file, len } => self.file(*file).pending.push(Data::SetLen(*len as usize)),
            Op::Sync { file } => {
                let f = self.file(*file);
                let mut data = std::mem::take(&mut f.synced);
                let to = Arc::make_mut(&mut data);
                for (i, c) in f.pending.drain(..).enumerate() {
                    match c {
                        // Lost, if the length is not.
                        Data::Write(at, d) if i < f.failed => to.resize(to.len().max(at + d.len()), 0),
                        c => c.apply(to),
                    }
                }
                f.failed = 0;
                f.synced = data;
            }
            Op::SyncPart { file, at, len } => {
                // What else was written stays on its way, also what the same
                // write call before had beside these bytes.
                let (from, to) = (*at as usize, (at + len) as usize);
                let f = self.file(*file);
                let (mut rest, mut failed) = (Vec::new(), 0);
                for (i, c) in std::mem::take(&mut f.pending).into_iter().enumerate() {
                    let Data::Write(at, d) = c else { panic!("a part synced and the file's length is not") };
                    let (a, z) = (from.clamp(at, at + d.len()), to.clamp(at, at + d.len()));
                    if a < z && i >= f.failed {
                        Data::Write(a, Arc::new(d[a - at..z - at].to_vec())).apply(Arc::make_mut(&mut f.synced));
                    }
                    for (a, z) in if a < z { [(at, a), (z, at + d.len())] } else { [(at, at + d.len()), (0, 0)] } {
                        if a < z {
                            rest.push(Data::Write(a, Arc::new(d[a - at..z - at].to_vec())));
                        }
                    }
                    if i < f.failed {
                        failed = rest.len();
                    }
                }
                (f.pending, f.failed) = (rest, failed);
            }
            Op::SyncFailed { file } => {
                let f = self.file(*file);
                f.failed = f.pending.len();
            }
            Op::MakeDir { path } => {
                self.inodes.push(Inode { names: Some(BTreeMap::new()), ..Inode::default() });
                let ino = self.inodes.len() - 1;
                self.set_names(vec![(self.place(path), Some(ino))]);
            }
            Op::SyncDir { path } => {
                let dir = self.find(path).unwrap_or_else(|| panic!("{path:?} synced and not there"));
                // Also what came before for the same names.
                let mut names = BTreeSet::new();
                let mut keep = Vec::new();
                let mut done = Vec::new();
                for c in self.pending.drain(..).rev() {
                    if c.touches(&names) || c.0.iter().any(|((d, _), _)| *d == dir) {
                        names.extend(c.0.iter().map(|(n, _)| n.clone()));
                        done.push(c);
                    } else {
                        keep.push(c);
                    }
                }
                keep.reverse();
                self.pending = keep;
                for c in done.iter().rev() {
                    for ((d, name), to) in &c.0 {
                        set_name(&mut self.inodes[*d].synced_names, name, *to);
                    }
                }
            }
            Op::Rename { from, to } => {
                let ino = self.find(from);
                assert!(ino.is_some(), "{from:?} renamed and not there");
                self.set_names(vec![(self.place(from), None), (self.place(to), ino)]);
            }
            Op::Remove { path } => self.set_names(vec![(self.place(path), None)]),
            Op::RemoveDir { path } => {
                // One by one: any part of it may be left.
                let ino = self.find(path).expect("directory to remove");
                let names: Vec<String> = self.inodes[ino].names.iter().flatten().map(|(n, _)| n.clone()).collect();
                for n in names {
                    let p = path.join(n);
                    let dir = self.inodes[self.find(&p).unwrap()].names.is_some();
                    self.apply(&if dir { Op::RemoveDir { path: p } } else { Op::Remove { path: p } });
                }
                self.set_names(vec![(self.place(path), None)]);
            }
        }
    }

    fn file(&mut self, file: u64) -> &mut Inode {
        let ino = self.open[&file];
        &mut self.inodes[ino]
    }

    /// The files as the running system sees them: what a killed process leaves.
    pub fn now(&self) -> Image {
        let mut out = Image::new();
        self.walk(0, Path::new(""), &|i| i.names.as_ref().unwrap(), &mut |i| {
            let mut b = (*i.synced).clone();
            i.pending.iter().for_each(|c| c.apply(&mut b));
            b
        }, &mut out);
        out
    }

    fn walk<'a>(&'a self, dir: Ino, at: &Path, names: &dyn Fn(&'a Inode) -> &'a BTreeMap<String, Ino>, data: &mut dyn FnMut(&Inode) -> Vec<u8>, out: &mut Image) {
        for (name, ino) in names(&self.inodes[dir]) {
            let (path, i) = (at.join(name), &self.inodes[*ino]);
            if i.names.is_some() {
                out.insert(path.clone(), None);
                self.walk(*ino, &path, names, data, out);
            } else {
                out.insert(path, Some(data(i)));
            }
        }
    }

    /// The files after a power cut now.
    pub fn cut(&self, rng: &mut SmallRng) -> Image {
        // How much of what was on its way arrived differs from cut to cut.
        let (names, len, data) = (Luck::new(rng), Luck::new(rng), Luck::new(rng));
        let mut after = Disk { inodes: self.inodes.clone(), open: BTreeMap::new(), pending: Vec::new() };
        // Changes that share a name stay in order.
        let mut groups: Vec<(BTreeSet<Name>, Vec<&NameChange>)> = Vec::new();
        for c in &self.pending {
            let (same, mut rest): (Vec<_>, Vec<_>) = groups.into_iter().partition(|(n, _)| c.touches(n));
            let mut g = (BTreeSet::new(), Vec::new());
            for (n, cs) in same {
                g.0.extend(n);
                g.1.extend(cs);
            }
            g.0.extend(c.0.iter().map(|(n, _)| n.clone()));
            g.1.push(c);
            rest.push(g);
            groups = rest;
        }
        for (_, g) in groups {
            for c in &g[..names.pick(rng, 0, g.len())] {
                for ((d, name), to) in &c.0 {
                    set_name(&mut after.inodes[*d].synced_names, name, *to);
                }
            }
        }
        let mut out = Image::new();
        after.walk(0, Path::new(""), &|i| &i.synced_names, &mut |i| i.cut(rng, &len, &data), &mut out);
        out
    }
}

fn set_name(names: &mut BTreeMap<String, Ino>, name: &str, to: Option<Ino>) {
    match to {
        Some(ino) => names.insert(name.to_string(), ino),
        None => names.remove(name),
    };
}

/// How likely the newest state of a thing is on the disk, in percent.
struct Luck(u64);

impl Luck {
    fn new(rng: &mut SmallRng) -> Luck {
        Luck([0, 5, 50, 95, 100][rng.below(5) as usize])
    }

    /// One of the states `from..=newest`.
    fn pick(&self, rng: &mut SmallRng, from: usize, newest: usize) -> usize {
        if from == newest || rng.below(100) < self.0 {
            newest
        } else {
            from + rng.below((newest - from) as u64) as usize
        }
    }
}

impl Inode {
    fn cut(&self, rng: &mut SmallRng, len: &Luck, data: &Luck) -> Vec<u8> {
        let n = self.pending.len();
        let mut out = (*self.synced).clone();
        if n == 0 {
            return out;
        }
        let lens: Vec<usize> = std::iter::once(out.len())
            .chain(self.pending.iter().scan(out.len(), |l, c| {
                *l = match c {
                    Data::Write(at, d) => (*l).max(at + d.len()),
                    Data::SetLen(n) => *n,
                };
                Some(*l)
            }))
            .collect();
        let at = len.pick(rng, 0, n);
        // The states of each sector that changed: after which changes.
        let mut sectors: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (i, c) in self.pending.iter().enumerate() {
            let (from, to) = match c {
                Data::Write(at, d) => (*at, at + d.len()),
                Data::SetLen(n) => (*n, lens[i]), // empty when it grows
            };
            for s in from / SECTOR..to.div_ceil(SECTOR) {
                sectors.entry(s).or_default().push(i + 1);
            }
        }
        out.resize(lens[at], 0);
        let whole_pages = rng.below(2) == 0;
        let (mut page, mut page_state) = (usize::MAX, 0);
        for (s, states) in sectors {
            let from = s * SECTOR;
            if from >= out.len() {
                continue;
            }
            // A cut that is on the disk took what was behind it along.
            let least = states.iter().rposition(|&i| i <= at && matches!(self.pending[i - 1], Data::SetLen(_))).map_or(0, |i| i + 1);
            let mut k = data.pick(rng, least, states.len());
            if whole_pages {
                if page != from / PAGE {
                    (page, page_state) = (from / PAGE, if k == 0 { 0 } else { states[k - 1] });
                }
                k = states.partition_point(|&i| i <= page_state).max(least);
            }
            let mut b = vec![0; SECTOR];
            if let Some(old) = self.synced.get(from..) {
                let l = old.len().min(SECTOR);
                b[..l].copy_from_slice(&old[..l]);
            }
            for &i in &states[..k] {
                match &self.pending[i - 1] {
                    Data::Write(at, d) => {
                        let (a, z) = (from.max(*at), (from + SECTOR).min(at + d.len()));
                        b[a - from..z - from].copy_from_slice(&d[a - at..z - at]);
                    }
                    Data::SetLen(n) => b[n.saturating_sub(from).min(SECTOR)..].fill(0),
                }
            }
            let l = (out.len() - from).min(SECTOR);
            out[from..from + l].copy_from_slice(&b[..l]);
        }
        out
    }
}

/// Make `dir` hold exactly `image`.
pub fn write_image(dir: &Path, image: &Image) {
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir).unwrap();
    for (path, data) in image {
        match data {
            None => fs::create_dir(dir.join(path)).unwrap(),
            Some(b) => fs::write(dir.join(path), b).unwrap(),
        }
    }
}

pub fn read_image(dir: &Path) -> Image {
    fn walk(root: &Path, at: &Path, out: &mut Image) {
        for e in fs::read_dir(root.join(at)).unwrap() {
            let p = at.join(e.unwrap().file_name());
            if root.join(&p).is_dir() {
                out.insert(p.clone(), None);
                walk(root, &p, out);
            } else {
                out.insert(p.clone(), Some(fs::read(root.join(&p)).unwrap()));
            }
        }
    }
    let mut out = Image::new();
    walk(dir, Path::new(""), &mut out);
    out
}

/// Which change gives an error.
#[derive(Clone, Debug)]
pub struct Fault {
    /// Counted over the changes `on` picks.
    pub nth: usize,
    pub on: fn(&Op) -> bool,
    pub errno: i32,
    /// Every one after it too (a full disk), not that one alone.
    pub stays: bool,
}

pub const EIO: i32 = 5;
pub const ENOSPC: i32 = 28;

pub fn is_write(op: &Op) -> bool {
    matches!(op, Op::Write { .. })
}

/// A disk that goes wrong now and then: the plan for one run.
pub fn any_fault(rng: &mut SmallRng, changes: u64) -> Fault {
    let (on, errno, stays): (fn(&Op) -> bool, _, _) = match rng.below(4) {
        0 => (is_write, EIO, false),
        1 | 2 => (is_sync, EIO, false),
        _ => (is_write, ENOSPC, true),
    };
    Fault { nth: rng.below(changes) as usize, on, errno, stays }
}

pub fn is_sync(op: &Op) -> bool {
    matches!(op, Op::Sync { .. } | Op::SyncPart { .. } | Op::SyncDir { .. })
}

#[derive(Default)]
struct Seen {
    ops: Vec<Op>,
    fault: Option<Fault>,
    failed: Option<Op>,
    short: Option<SmallRng>,
    refuse: Option<SmallRng>,
}

/// Watches a directory and keeps every change.
#[derive(Default)]
pub struct Recorder {
    root: PathBuf,
    seen: Mutex<Seen>,
}

impl Recorder {
    /// Watch `dir` until `stop`.
    pub fn start(dir: &Path) -> Arc<Recorder> {
        let r = Arc::new(Recorder { root: dir.to_path_buf(), seen: Mutex::default() });
        disk::watch(dir, Some(r.clone()));
        r
    }

    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Changes so far: a moment to cut the power at.
    pub fn count(&self) -> usize {
        self.seen().ops.len()
    }

    /// Give errors (once), and take writes in parts if `short` has a seed.
    pub fn inject(&self, fault: Option<Fault>, short: Option<u64>) {
        let mut s = self.seen();
        (s.fault, s.short) = (fault, short.map(SmallRng::new));
    }

    /// Be a file system that now and then finds out late that it has no
    /// `write_through`.
    pub fn refuse(&self, seed: u64) {
        self.seen().refuse = Some(SmallRng::new(seed));
    }

    /// What the planned error was given to.
    pub fn failed(&self) -> Option<Op> {
        self.seen().failed.clone()
    }

    /// The file it was given to (None: another kind of change, or no error).
    pub fn failed_file(&self) -> Option<PathBuf> {
        let s = self.seen();
        let (Op::Write { file: id, .. } | Op::SetLen { file: id, .. } | Op::Sync { file: id } | Op::SyncPart { file: id, .. } | Op::SyncFailed { file: id }) = s.failed.as_ref()? else { return None };
        s.ops.iter().rev().find_map(|op| match op {
            Op::Open { file, path, .. } if file == id => Some(path.clone()),
            _ => None,
        })
    }

    pub fn stop(&self) -> Vec<Op> {
        disk::watch(&self.root, None);
        std::mem::take(&mut self.seen().ops)
    }
}

impl Watch for Recorder {
    fn change(&self, what: Change, act: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()> {
        let op = Op::new(&what, &self.root);
        // Held while it happens: the order written down is the order.
        let mut s = self.seen();
        if let Some(f) = &mut s.fault {
            if (f.on)(&op) {
                if f.nth == 0 {
                    let e = io::Error::from_raw_os_error(f.errno);
                    if !f.stays {
                        s.fault = None;
                    }
                    if let Op::Sync { file } | Op::SyncPart { file, .. } = op {
                        s.ops.push(Op::SyncFailed { file });
                    }
                    s.failed = Some(op);
                    return Err(e);
                }
                f.nth -= 1;
            }
        }
        match &op {
            op if is_sync(op) => {} // the disk is ours: no need to wait for the real one
            _ => act()?,
        }
        s.ops.push(op);
        Ok(())
    }

    fn through(&self, n: usize) -> usize {
        let mut s = self.seen();
        let Some(r) = &mut s.refuse else { return n };
        if r.below(4) == 0 { r.below(n as u64) as usize } else { n }
    }

    fn takes(&self, n: usize) -> usize {
        match &mut self.seen().short {
            Some(r) if n > 1 => 1 + r.below(n as u64) as usize,
            _ => n,
        }
    }
}

/// A new empty directory for a test, in memory if the machine has room there.
pub fn test_dir(name: &str) -> PathBuf {
    let base = Path::new("/dev/shm");
    let base = if base.is_dir() { base.to_path_buf() } else { std::env::temp_dir() };
    let d = base.join(format!("nadb-power-{}-{}", name, std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

/// The seeds to run: `NADB_POWER_SEEDS` ("50" or "100..200"), or the first `n`.
pub fn seeds(n: u64) -> std::ops::Range<u64> {
    let Ok(s) = std::env::var("NADB_POWER_SEEDS") else { return 0..n };
    match s.split_once("..") {
        Some((a, b)) => a.parse().unwrap()..b.parse().unwrap(),
        None => 0..s.parse().unwrap(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Every state a small file can be in after a cut, and no other.
    #[test]
    fn a_cut_leaves_old_or_new_sectors_and_what_was_synced() {
        let d = test_dir("model");
        let r = Recorder::start(&d);
        let p = d.join("f");
        let mut f = disk::File::create(&p).unwrap();
        f.write_all(&[1; 1024]).unwrap();
        f.sync_data().unwrap();
        disk::sync_dir(&d).unwrap();
        f.write_all_at(&[2; 600], 0).unwrap();
        f.write_all_at(&[3; 100], 1024).unwrap();
        disk::rename(&p, &d.join("g")).unwrap();
        disk::File::create(&d.join("h")).unwrap();
        let mut disk = Disk::new(&Image::new());
        r.stop().iter().for_each(|op| disk.apply(op));
        assert!(disk.now() == read_image(&d));
        let mut states = BTreeSet::new();
        let mut rng = SmallRng::new(1);
        for _ in 0..20_000 {
            let i = disk.cut(&mut rng);
            let (f, g) = (i.get(Path::new("f")), i.get(Path::new("g")));
            assert!(f.is_some() != g.is_some(), "a rename is done or not");
            let b = f.or(g).unwrap().clone().unwrap();
            assert!(b.len() == 1024 || b.len() == 1124);
            assert!(b[..512] == [1; 512] || b[..512] == [2; 512]);
            assert!(b[600..1024] == [1; 424]);
            assert!(b[1024..].iter().all(|x| *x == 3) || b[1024..].iter().all(|x| *x == 0));
            states.insert((f.is_some(), i.contains_key(Path::new("h")), b.len(), b[0], b[512], b.last().copied()));
        }
        // The name, the other name, both old sectors; the end old, zeros or new.
        assert_eq!(states.len(), 2 * 2 * 2 * 2 * 3);
        let _ = fs::remove_dir_all(&d);
    }

    /// A part that is synced takes nothing else along, and is whole.
    #[test]
    fn a_synced_part_is_all_that_is_certain() {
        let d = test_dir("part");
        let r = Recorder::start(&d);
        let p = d.join("f");
        let mut f = disk::File::create(&p).unwrap();
        f.write_all(&[1; 3 * PAGE]).unwrap();
        f.sync_data().unwrap();
        disk::sync_dir(&d).unwrap();
        f.write_all_at(&[2; 2 * PAGE], 0).unwrap();
        #[repr(align(4096))]
        struct Page([u8; PAGE]);
        assert!(f.write_through(&p, &Box::new(Page([3; PAGE])).0, PAGE as u64).unwrap());
        let ops = r.stop();
        let mut disk = Disk::new(&Image::new());
        ops[..ops.len() - 1].iter().for_each(|op| disk.apply(op));
        let mut rng = SmallRng::new(1);
        let mut seen = |disk: &Disk, at: usize| (0..2_000).map(|_| disk.cut(&mut rng)[Path::new("f")].as_ref().unwrap()[at]).collect::<BTreeSet<u8>>();
        assert_eq!(seen(&disk, PAGE), BTreeSet::from([1, 2, 3]), "on its way: any of them");
        disk.apply(ops.last().unwrap());
        assert!(disk.now() == read_image(&d));
        assert_eq!(seen(&disk, PAGE), BTreeSet::from([3]));
        assert_eq!(seen(&disk, 2 * PAGE - 1), BTreeSet::from([3]));
        assert_eq!(seen(&disk, 0), BTreeSet::from([1, 2]), "nobody synced this");
        assert_eq!(seen(&disk, 2 * PAGE), BTreeSet::from([1]));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn what_a_failed_sync_lost_no_later_one_saves() {
        let d = test_dir("failed");
        let r = Recorder::start(&d);
        let mut f = disk::File::create(&d.join("f")).unwrap();
        disk::sync_dir(&d).unwrap();
        r.inject(Some(Fault { nth: 0, on: is_sync, errno: EIO, stays: false }), None);
        f.write_all(&[1; 512]).unwrap();
        assert!(f.sync_data().is_err());
        f.write_all(&[2; 512]).unwrap();
        f.sync_data().unwrap();
        let mut disk = Disk::new(&Image::new());
        r.stop().iter().for_each(|op| disk.apply(op));
        let b = disk.cut(&mut SmallRng::new(1))[Path::new("f")].clone().unwrap();
        assert!(b[..512] == [0; 512] && b[512..] == [2; 512]);
        let _ = fs::remove_dir_all(&d);
    }
}
