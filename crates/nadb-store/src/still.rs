//! A directory that is only looked at. What decides whether a node starts
//! gets one of these and no path: it can read files and list names, and has
//! no way to write, make, rename or remove anything (docs/02, 5).

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone)]
pub struct Still(PathBuf);

/// None for what is not there.
fn there<T>(r: io::Result<T>) -> io::Result<Option<T>> {
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        r => r.map(Some),
    }
}

impl Still {
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    pub fn sub(&self, name: &str) -> Still {
        Still(self.0.join(name))
    }

    pub fn exists(&self) -> io::Result<bool> {
        self.0.try_exists()
    }

    pub fn has(&self, name: &str) -> io::Result<bool> {
        self.0.join(name).try_exists()
    }

    /// The file's bytes; None: there is none.
    pub fn read(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
        there(fs::read(self.0.join(name)))
    }

    /// The names in it; None: there is no such directory.
    pub fn names(&self) -> io::Result<Option<Vec<String>>> {
        let Some(list) = there(fs::read_dir(&self.0))? else { return Ok(None) };
        list.map(|f| Ok(f?.file_name().to_string_lossy().into_owned())).collect::<io::Result<_>>().map(Some)
    }

    /// Open for reading only: the kernel refuses a write to it.
    pub(crate) fn open(&self, name: &str) -> io::Result<fs::File> {
        fs::File::open(self.0.join(name))
    }

    /// For messages.
    pub fn show(&self, name: &str) -> String {
        self.0.join(name).display().to_string()
    }
}

impl fmt::Display for Still {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.0.display().fmt(f)
    }
}

impl<P: AsRef<Path>> From<P> for Still {
    fn from(p: P) -> Still {
        Still(p.as_ref().to_path_buf())
    }
}
