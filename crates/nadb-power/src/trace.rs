//! The changes of a real server, in a file: `Tracer` appends each as it is
//! made, so whatever has been confirmed to anybody is in it when the process
//! is killed. (A server built with the feature `power` does this.)

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nadb_store::disk::{self, Change, Watch};

use crate::{Fault, Op, EIO, ENOSPC};

pub struct Tracer {
    root: PathBuf,
    to: Mutex<(File, Option<Fault>)>,
    sync: Duration,
}

impl Tracer {
    /// Watch `dir`; what is in `trace` stays. `fault`: "sync:N", "write:N"
    /// (EIO at the Nth) or "full:N" (no space from the Nth write on).
    /// `sync`: how long one takes.
    pub fn start(dir: &Path, trace: &Path, fault: Option<&str>, sync: Duration) -> io::Result<()> {
        let f = OpenOptions::new().create(true).append(true).open(trace)?;
        let fault = fault.map(|s| {
            let (kind, n) = s.split_once(':').expect("KIND:N");
            let (on, errno): (fn(&Op) -> bool, _) = match kind {
                "sync" => (crate::is_sync, EIO),
                "write" => (crate::is_write, EIO),
                "full" => (crate::is_write, ENOSPC),
                _ => panic!("a fault is sync, write or full"),
            };
            Fault { nth: n.parse().expect("KIND:N"), on, errno, stays: kind == "full" }
        });
        disk::watch(dir, Some(Arc::new(Tracer { root: dir.to_path_buf(), to: Mutex::new((f, fault)), sync })));
        Ok(())
    }
}

impl Watch for Tracer {
    fn change(&self, what: Change, act: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()> {
        let op = Op::new(&what, &self.root);
        if crate::is_sync(&op) {
            std::thread::sleep(self.sync);
        }
        let mut to = self.to.lock().unwrap_or_else(|p| p.into_inner());
        let (file, fault) = &mut *to;
        // (Zeros ahead of the log are only for speed: it goes on without.)
        let zeros = matches!(&op, Op::Write { data, .. } if data.iter().all(|b| *b == 0));
        if let Some(f) = fault.as_mut().filter(|f| (f.on)(&op) && !zeros) {
            if f.nth == 0 {
                let e = io::Error::from_raw_os_error(f.errno);
                eprintln!("nadb-power: {what:.60?} fails: {e}");
                if !f.stays {
                    *fault = None;
                }
                if let Op::Sync { file: id } | Op::SyncPart { file: id, .. } = op {
                    file.write_all(&encode(&Op::SyncFailed { file: id }))?;
                }
                return Err(e);
            }
            f.nth -= 1;
        }
        match op {
            _ if crate::is_sync(&op) => {}
            _ => act()?,
        }
        file.write_all(&encode(&op))
    }
}

/// u32 length of the rest, tag, two numbers, two flags, then u32 length and
/// bytes of the (first) path or data, then the second path.
fn encode(op: &Op) -> Vec<u8> {
    let p = |p: &PathBuf| p.as_os_str().as_bytes().to_vec();
    let none = Vec::new;
    let (tag, a, b, x, y, one, two) = match op {
        Op::Open { file, path, create, truncate } => (0, *file, 0, *create, *truncate, p(path), none()),
        Op::Write { file, at, data } => (1, *file, *at, false, false, data.to_vec(), none()),
        Op::SetLen { file, len } => (2, *file, *len, false, false, none(), none()),
        Op::Sync { file } => (3, *file, 0, false, false, none(), none()),
        Op::SyncFailed { file } => (4, *file, 0, false, false, none(), none()),
        Op::MakeDir { path } => (5, 0, 0, false, false, p(path), none()),
        Op::SyncDir { path } => (6, 0, 0, false, false, p(path), none()),
        Op::Rename { from, to } => (7, 0, 0, false, false, p(from), p(to)),
        Op::Remove { path } => (8, 0, 0, false, false, p(path), none()),
        Op::RemoveDir { path } => (9, 0, 0, false, false, p(path), none()),
        Op::SyncPart { file, at, len } => (10, *file, *at, false, false, len.to_le_bytes().to_vec(), none()),
    };
    let mut o = vec![0; 4];
    o.push(tag);
    o.extend_from_slice(&a.to_le_bytes());
    o.extend_from_slice(&b.to_le_bytes());
    o.extend_from_slice(&[x as u8, y as u8]);
    o.extend_from_slice(&(one.len() as u32).to_le_bytes());
    o.extend_from_slice(&one);
    o.extend_from_slice(&two);
    let n = o.len() as u32 - 4;
    o[..4].copy_from_slice(&n.to_le_bytes());
    o
}

/// Every whole change in the file (the kill may have cut the last one).
pub fn read(trace: &Path) -> io::Result<Vec<Op>> {
    let mut all = Vec::new();
    File::open(trace)?.read_to_end(&mut all)?;
    let mut b = &all[..];
    let mut ops = Vec::new();
    while b.len() >= 4 {
        let n = u32::from_le_bytes(b[..4].try_into().unwrap()) as usize;
        let Some(r) = b.get(4..4 + n) else { break };
        b = &b[4 + n..];
        let num = |i: usize| u64::from_le_bytes(r[i..i + 8].try_into().unwrap());
        let (file, at) = (num(1), num(9));
        let one = u32::from_le_bytes(r[19..23].try_into().unwrap()) as usize;
        let (one, two) = r[23..].split_at(one);
        let p = |b: &[u8]| PathBuf::from(std::ffi::OsStr::from_bytes(b));
        ops.push(match r[0] {
            0 => Op::Open { file, path: p(one), create: r[17] == 1, truncate: r[18] == 1 },
            1 => Op::Write { file, at, data: Arc::new(one.to_vec()) },
            2 => Op::SetLen { file, len: at },
            3 => Op::Sync { file },
            4 => Op::SyncFailed { file },
            5 => Op::MakeDir { path: p(one) },
            6 => Op::SyncDir { path: p(one) },
            7 => Op::Rename { from: p(one), to: p(two) },
            8 => Op::Remove { path: p(one) },
            9 => Op::RemoveDir { path: p(one) },
            10 => Op::SyncPart { file, at, len: u64::from_le_bytes(one.try_into().unwrap()) },
            t => return Err(io::Error::other(format!("trace has a change of kind {t}"))),
        });
    }
    Ok(ops)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trace_reads_back() {
        let d = crate::test_dir("trace");
        let p = |s: &str| PathBuf::from(s);
        let ops = vec![
            Op::Open { file: 7 << 40, path: p("a/b"), create: true, truncate: false },
            Op::Write { file: 7 << 40, at: 1 << 33, data: Arc::new(vec![1, 2, 3]) },
            Op::SetLen { file: 1, len: 9 },
            Op::Sync { file: 1 },
            Op::SyncFailed { file: 1 },
            Op::SyncPart { file: 1, at: 1 << 33, len: 4096 },
            Op::MakeDir { path: p("a") },
            Op::SyncDir { path: p("") },
            Op::Rename { from: p("a/b"), to: p("c") },
            Op::Remove { path: p("c") },
            Op::RemoveDir { path: p("a") },
        ];
        let mut b: Vec<u8> = ops.iter().flat_map(encode).collect();
        b.extend_from_slice(&encode(&ops[1])[..20]);
        std::fs::write(d.join("t"), b).unwrap();
        assert_eq!(read(&d.join("t")).unwrap(), ops);
        let _ = std::fs::remove_dir_all(&d);
    }
}
