//! What a prepared statement keeps of the session, as in MySQL.

/// Set once, when the client prepares it: there is no way to change one.
/// Whatever happens to its tables later, it means the same database, and its
/// texts compare the same way; what is made anew for a changed table is only
/// the types of its parameters (typed.rs) and its plan.
#[derive(Clone, Debug)]
pub struct Kept {
    /// None: no database was chosen. It is not the one of later.
    db: Option<String>,
    /// The collation of its texts and parameters (Rare::names).
    names: u16,
    /// Its text, with sql_mode's reading of it (ansi.rs).
    text: String,
}

impl Kept {
    /// `db`: of the session, "" if none is chosen.
    pub fn at_prepare(db: &str, names: u16, text: String) -> Kept {
        Kept { db: (!db.is_empty()).then(|| db.to_string()), names, text }
    }
    /// The database, "" if there was none.
    pub fn db(&self) -> &str {
        self.db.as_deref().unwrap_or("")
    }
    pub fn names(&self) -> u16 {
        self.names
    }
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// The session's own values while a prepared statement runs with those it
/// keeps. What the statement changes in the session is written here.
#[derive(Clone, Debug)]
pub struct Aside {
    pub db: String,
    pub names: u16,
}
