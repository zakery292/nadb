//! LOAD DATA lives on the connection. The cluster sees only ordinary
//! inserts in one transaction. The name and the bytes of the file, which the
//! client sends (LOCAL) or this node reads, never leave here.
use super::*;
use nadb_sql::lexer::Tok;
use nadb_sql::parser::infile::Infile;
use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};
use std::path::Path;

mod input;
pub(super) const LOCAL_FILES: u32 = 0x80;

pub(super) fn is_load(sql: &str) -> bool {
    if !matches!(sql.as_bytes().first(), Some(b'L' | b'l' | b'#' | b'/' | b'-')) {
        return false;
    }
    if !contains_ci(sql, "load") {
        return false;
    }
    nadb_sql::lexer::tokenize(sql).is_ok_and(|t| {
        matches!(&t[0].tok, Tok::Word(w) if w.eq_ignore_ascii_case("LOAD"))
            && matches!(&t[1].tok, Tok::Word(w) if w.eq_ignore_ascii_case("DATA"))
    })
}

enum Error {
    Broken,
    Sql(u16, &'static str, String),
    Answer(String),
}
type Result<T> = std::result::Result<T, Error>;

impl Error {
    fn memory() -> Self {
        Self::Sql(1197, "HY000", format!("Multi-statement transaction required more than {} MiB of storage (open transactions of this node together); use smaller rows or fewer concurrent uploads", crate::answer::budget() >> 20))
    }
}

impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Broken
    }
}

impl From<(u16, &'static str, String)> for Error {
    fn from((code, state, msg): (u16, &'static str, String)) -> Self {
        Self::Sql(code, state, msg)
    }
}

impl From<nadb_sql::ParseError> for Error {
    fn from(e: nadb_sql::ParseError) -> Self {
        Self::Sql(1064, "42000", e.to_string())
    }
}

/// The folder of --secure-file-priv, as its real path. What the node itself
/// keeps (the log, its keys) is never in it.
pub fn good_folder(folder: &Path, data: &Path, keys: &[String]) -> std::result::Result<String, String> {
    let no = |why: &str| format!("--secure-file-priv {}: {}", folder.display(), why);
    let real = folder.canonicalize().map_err(|e| no(&e.to_string()))?;
    let data = data.canonicalize().unwrap_or_else(|_| std::path::absolute(data).unwrap_or(data.into()));
    if !folder.is_absolute() || !real.is_dir() || real.parent().is_none() {
        return Err(no("give the whole path of a folder, not /"));
    }
    if data.starts_with(&real) || real.starts_with(&data) {
        return Err(no("it must be apart from the data folder"));
    }
    // (Where the name is, and where a link of that name leads.)
    let inside = |k: &String| {
        let k = Path::new(k);
        let named = std::path::absolute(k).ok().and_then(|k| Some(k.parent()?.canonicalize().ok()?.join(k.file_name()?)));
        [named, k.canonicalize().ok()].into_iter().flatten().any(|k| k.starts_with(&real))
    };
    if let Some(k) = keys.iter().find(|k| inside(k)) {
        return Err(no(&format!("the key file {} is in it: keep keys elsewhere", k)));
    }
    real.to_str().map(String::from).ok_or_else(|| no("its name is not UTF-8"))
}

/// Opens a file in `folder`, and looks where it is AFTER that: so neither
/// `..` nor a symbolic link leads out of it, one put there meanwhile neither.
fn open_below(folder: &str, path: &str) -> Result<std::fs::File> {
    let outside = || Error::Sql(1290, "HY000", "The MySQL server is running with the --secure-file-priv option so it cannot execute this statement".into());
    let asked = Path::new(path);
    if !asked.is_absolute() {
        return Err(outside());
    }
    // (Nothing outside is opened or told of, not even that it is not there.)
    let real = match asked.canonicalize() {
        Ok(real) => real,
        Err(e) => {
            let near = asked.parent().and_then(|p| p.canonicalize().ok());
            let plain = asked.symlink_metadata().is_err();
            return Err(if plain && near.is_some_and(|p| p.starts_with(folder)) {
                Error::Sql(13, "HY000", format!("Can't get stat of '{}' (OS errno {} - {})", path, e.raw_os_error().unwrap_or(0), if e.kind() == std::io::ErrorKind::NotFound { "No such file or directory".into() } else { e.to_string() }))
            } else {
                outside()
            });
        }
    };
    if !real.starts_with(folder) {
        return Err(outside());
    }
    let unfit = || Error::Sql(1085, "HY000", format!("The file '{}' must be in the database directory or be readable by all", path));
    if !real.is_file() {
        return Err(unfit());
    }
    // (A pipe put in its place would wait for a writer for ever.)
    const NONBLOCK: i32 = 0o4000;
    let file = std::fs::File::options().read(true).custom_flags(NONBLOCK).open(&real)
        .map_err(|e| Error::Sql(29, "HY000", format!("File '{}' not found (OS errno {} - {})", path, e.raw_os_error().unwrap_or(0), e)))?;
    let opened = std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).map_err(|_| outside())?;
    if !opened.starts_with(folder) {
        return Err(outside());
    }
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(unfit());
    }
    Ok(file)
}

/// What a column makes of bytes.
#[derive(Clone, Copy, PartialEq)]
enum Takes {
    Bytes,
    Text,
    Whole,
    Number,
    Member,
    Other,
}

fn literal(bytes: &[u8], charset: &str, takes: Takes) -> Result<String> {
    if charset == "ascii" && !bytes.is_ascii() {
        return Err(Error::Sql(1300, "HY000", "Invalid ascii character string: ''".into()));
    }
    let wide = || quote(bytes.iter().copied().map(nadb_sql::value::latin1_char).collect::<String>().as_bytes());
    Ok(match takes {
        _ if bytes.is_ascii() => quote(bytes),
        Takes::Bytes => quote(bytes),
        _ if charset == "latin1" => wide(),
        Takes::Text => quote(bytes),
        Takes::Member => quote(&bytes[..std::str::from_utf8(bytes).map_or_else(|e| e.valid_up_to(), str::len)]),
        // (No number or date has such bytes: as letters they end one.)
        _ if std::str::from_utf8(bytes).is_err() => wide(),
        _ => quote(bytes),
    })
}

fn ident(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

struct Plan {
    file: Infile,
    /// The server's own file.
    from: Option<std::fs::File>,
    /// What does not fit is an error.
    strict: bool,
    at: u64,
    db: String,
    insert: String,
    // An input field, or an expression from the SET clause.
    values: Vec<Source>,
    // How each input column handles a short row.
    targets: Vec<Target>,
    // The columns of the table that SET gives.
    set: Vec<String>,
    // Rows in one INSERT. Those a CHECK keeps out are counted by their
    // warnings, so all of a page's have to be among those kept.
    rows: u64,
    // Empty for separated fields. Fixed-width files count bytes.
    widths: Vec<usize>,
}

impl Plan {
    /// The input column and the row of the file a message names.
    fn place(&self, text: &str) -> Option<(usize, u64)> {
        let col = named(text)?;
        let i = self.targets.iter().rposition(|t| matches!(t, Target::Column { name, .. } if name == col))?;
        Some((i, text[text.rfind(' ')? + 1..].parse().ok()?))
    }
}

fn width(kind: &nadb_sql::value::Kind) -> Result<usize> {
    use nadb_sql::value::{Charset, Kind};
    let n = match kind {
        Kind::Text { max_chars: Some(n), cs, members: None, .. } => *n as usize * match cs {
            Charset::Latin1 | Charset::Ascii => 1,
            Charset::Ucs2 => 2,
            Charset::Mb3 => 3,
            _ => 4,
        },
        Kind::Bytes { max: Some(n), .. } if *n <= 255 => *n as usize,
        Kind::Int { .. } | Kind::Date | Kind::DateTime { .. } | Kind::Time { .. } | Kind::Year =>
            col_type(Some(&nadb_sql::value::type_name(kind)), &[]).len as usize,
        _ => 0,
    };
    if n == 0 {
        return Err(Error::Sql(1235, "42000", "This column needs a field separator in LOAD DATA".into()));
    }
    Ok(n)
}

/// What an input column takes where the file has no value for it.
enum Target {
    Variable,
    Generated,
    Column {
        name: String,
        /// For a field the line does not have.
        missing: &'static str,
        /// NULL here is the value of `reset` and MySQL's 1263.
        reset: Option<&'static str>,
        /// A value of the type that no sql_mode refuses.
        any: &'static str,
        takes: Takes,
        /// Letters a text may have.
        letters: Option<usize>,
    },
}

fn target(c: &nadb_sql::catalog::ColDef, fixed: bool, fires: bool) -> Target {
    use nadb_sql::ast::{Default, Lit};
    use nadb_sql::value::Kind;
    // MySQL consumes the field even for a generated column.
    if c.generated.is_some() {
        return Target::Generated;
    }
    let plain = matches!(c.default, None | Some(Default::None | Default::Value(Lit::Null)));
    let (zero, any) = match &c.kind {
        Kind::DateTime { .. } if c.stamp && !c.nullable => ("CURRENT_TIMESTAMP", "CURRENT_TIMESTAMP"),
        Kind::Text { members: Some(m), .. } if !m.set => ("''", "1"),
        Kind::Text { .. } | Kind::Bytes { .. } => ("''", "''"),
        Kind::Date => ("'0000-00-00'", "'2000-01-01'"),
        Kind::DateTime { .. } => ("'0000-00-00 00:00:00'", "'2000-01-01'"),
        Kind::Time { .. } => ("'00:00:00'", "'00:00:00'"),
        Kind::Json => ("'null'", "'null'"),
        _ => ("0", "0"),
    };
    // A missing separated field resets the column, keeping its initial
    // NULL bit. With fixed widths the column has its default, never NULL.
    let missing = match (c.auto_increment, plain, fixed) {
        (true, ..) => "NULL",
        (_, true, false) if c.nullable => "NULL",
        (_, false, true) => "DEFAULT",
        _ => zero,
    };
    // (A BEFORE trigger is to see the NULL.)
    let reset = (!c.nullable && !c.auto_increment && !fires).then_some(zero);
    let takes = match c.kind {
        Kind::Bytes { .. } => Takes::Bytes,
        Kind::Text { members: None, .. } | Kind::Json => Takes::Text,
        Kind::Int { .. } => Takes::Whole,
        Kind::Dec { .. } | Kind::Float { .. } => Takes::Number,
        Kind::Text { members: Some(ref m), .. } if !m.set => Takes::Member,
        _ => Takes::Other,
    };
    let letters = if let Kind::Text { max_chars: Some(n), .. } = c.kind { Some(n as usize) } else { None };
    Target::Column { name: c.name.clone(), missing, reset, any, takes, letters }
}

/// What MySQL's reader says of a line. It is told with what the server says
/// of the values, in MySQL's order.
#[derive(Default)]
struct Remarks {
    missing: usize,
    // Input columns given NULL that take none.
    nulls: Vec<usize>,
    // Input columns with a value the file did not have.
    resets: Vec<usize>,
    // Number columns sent only what their text begins with, and that text.
    led: Vec<(usize, String)>,
    // Strictly: text that is none in its set of characters.
    bad: Option<(usize, String)>,
    cut: bool,
}

impl Remarks {
    fn any(&self) -> bool {
        self.missing > 0 || self.cut || self.bad.is_some() || !self.nulls.is_empty()
    }

    fn missing(row: u64) -> String {
        format!("Row {} doesn't contain data for all columns", row)
    }

    fn null(name: &str, row: u64) -> String {
        format!("Column set to default value; NULL supplied to NOT NULL column '{}' at row {}", name, row)
    }

    fn cut(row: u64) -> String {
        format!("Row {} was truncated; it contained more data than there were input columns", row)
    }
}

/// The column a message of a value names.
fn named(text: &str) -> Option<&str> {
    let head = &text[..text.rfind("' at row ")?];
    let at = head.rfind(" column '")?;
    Some(&head[at + 9..])
}

/// Of a row a CHECK, or that of a view, kept out: MySQL does not count it.
fn kept_out(w: &Warning) -> bool {
    matches!(w.code, 3819 | 1369)
}

/// A message shows all of a text, also where only its number was sent.
fn show_whole(w: &mut Warning, text: &str) {
    if let (1366, Some(a), Some(b)) = (w.code, w.text.find(" value: '"), w.text.rfind("' for column '")) {
        w.text.replace_range(a + 9..b, text);
    }
}

/// A page's INSERT counts its rows from 1, the file goes on.
fn renumber(text: &str, before: u64, end: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut rest = text;
    while let Some(i) = rest.find(" at row ") {
        let (head, tail) = rest.split_at(i + 8);
        out.push_str(head);
        let digits = tail.len() - tail.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        rest = &tail[digits..];
        match tail[..digits].parse::<u64>() {
            Ok(n) if if end.is_empty() { rest.is_empty() } else { rest.starts_with(end) } => out.push_str(&(n + before).to_string()),
            _ => out.push_str(&tail[..digits]),
        }
    }
    out + rest
}

/// A number column takes the number a text begins with, here also of a text
/// like 2024-01-31, which INSERT IGNORE refuses: it cannot tell it from a date.
/// And in binary a space at the end is no space to a whole number.
fn leading(text: &[u8], spaces: bool) -> Option<Vec<u8>> {
    let begins = text.trim_ascii_start();
    let begins = begins.strip_prefix(b"-").or(begins.strip_prefix(b"+")).unwrap_or(begins);
    if !begins.first().is_some_and(|b| b.is_ascii_digit() || *b == b'.') {
        return None;
    }
    if spaces && text.last().is_some_and(u8::is_ascii_whitespace) {
        return Some([text.trim_ascii_end(), b"x"].concat());
    }
    let sign = text.len() - begins.len();
    let at = (sign + 1..text.len()).find(|&i| text[i] == b':' || text[i] == b'-' && !matches!(text[i - 1], b'e' | b'E'))?;
    Some([&text[..at], b"x"].concat())
}

enum Source {
    Field(usize),
    Set(Vec<Part>),
}

enum Part {
    Text(String),
    Field(usize),
}

// Bind the variable tokens once. Never substitute inside a string or run
// the result through another round of variable expansion. A SET on an input
// column may itself read the value in that column, e.g. SET s=UPPER(s).
fn assignment(f: &Infile, target: &str, expr: &str, vars: &HashMap<String, String>) -> Result<Source> {
    let tokens = nadb_sql::lexer::tokenize(expr).map_err(|e| Error::Sql(1064, "42000", e.msg))?;
    let mut parts = Vec::new();
    let mut start = 0;
    for (i, token) in tokens.iter().enumerate() {
        let part = match &token.tok {
            Tok::Word(w) if w.starts_with('@') && !w.starts_with("@@") => {
                if let Some(j) = f.columns.iter().rposition(|c| c.eq_ignore_ascii_case(w)) {
                    Part::Field(j)
                } else {
                    Part::Text(put_vars(w, vars).unwrap_or_else(|| "NULL".into()))
                }
            }
            Tok::Word(w) | Tok::Quoted(w) if w.eq_ignore_ascii_case(target)
                && !matches!(tokens[i + 1].tok, Tok::Sym("(" | "."))
                && (i == 0 || tokens[i - 1].tok != Tok::Sym(".")) => {
                let Some(j) = f.columns.iter().rposition(|c| c.eq_ignore_ascii_case(w)) else { continue };
                Part::Field(j)
            }
            _ => continue,
        };
        parts.push(Part::Text(expr[start..token.start].into()));
        parts.push(part);
        start = token.end;
    }
    parts.push(Part::Text(expr[start..].into()));
    Ok(Source::Set(parts))
}

#[derive(Default)]
struct Counts {
    records: u64,
    affected: u64,
    id: u64,
}

/// Rows on their way into the next INSERT.
#[derive(Default)]
struct Page {
    sql: String,
    rows: u64,
    /// Rows of the file before them.
    before: u64,
    /// Values in it that are not the file's: row, from 1, and input column.
    resets: std::collections::HashSet<(u64, usize)>,
    /// Texts of which it has only the number.
    led: HashMap<(u64, usize), String>,
    /// Whether a column warns of such a value.
    noisy: HashMap<usize, bool>,
}

impl Conn {
    fn plan_file(&mut self, sql: &str) -> Result<Plan> {
        let mut file = nadb_sql::Parser::new(sql)?.in_db(&self.db).infile()?;
        let folder = nadb_sql::query::SECURE_FILE_PRIV.get();
        if !file.local && folder.is_none() {
            return Err(Error::Sql(1290, "HY000", "The MySQL server is running with the --secure-file-priv option so it cannot execute this statement: nadb reads no files of this node unless it is started with --secure-file-priv FOLDER. LOAD DATA LOCAL INFILE sends one of the client".into()));
        }
        if file.local && !self.local_files || file.local && !nadb_sql::query::LOCAL_INFILE.load(Ordering::Relaxed) {
            return Err(Error::Sql(3948, "42000", "Loading local data is disabled; this must be enabled on both the client and server sides".into()));
        }
        if self.sql.lost_locks() {
            return Err(Error::Sql(1053, "08S01", crate::LOCKS_LOST.into()));
        }
        let read_only = if self.sql.tx.is_some() { self.tx_read_only } else { self.set.next_read_only() };
        if read_only {
            let (code, state, msg) = crate::settings::READ_ONLY;
            return Err(Error::Sql(code, state, msg.into()));
        }
        if !matches!(file.charset.as_str(), "utf8mb4" | "utf8mb3" | "utf8" | "ascii" | "binary" | "latin1") {
            return Err(Error::Sql(1115, "42000", format!("Unknown character set: '{}'", file.charset)));
        }
        // One text that ends both fields and lines ends fields only.
        if file.line == file.field {
            file.line.clear();
        }
        let current = self.db.clone();
        let (schema, table) = file.table.split_once('.').unwrap_or((&current, &file.table));
        if schema.is_empty() {
            return Err(Error::Sql(1046, "3D000", "No database selected".into()));
        }
        let full = format!("{}.{}", schema, table);
        let db = if self.db.is_empty() { "main".into() } else { self.db.clone() };
        // Wait for the catalog, and bind every page to this look. A schema
        // change can refuse the import, never change the meaning of a field.
        let at = self.tables_at()?;
        let behind = || Error::Sql(1205, "HY000", typed::BEHIND.into());
        let (_, home) = crate::direct::HOME.get().ok_or_else(behind)?;
        crate::server::DEFINED.fetch_max(at, Ordering::AcqRel);
        let (_, cat) = home.catalog().filter(|_| home.applied() >= at).ok_or_else(behind)?;
        // Use the view's columns for input only. Keep the view name on
        // the INSERT so its rights, checks and mapping run as usual.
        let def = if self.temps.has(&full) {
            self.temps.table(&full)
        } else {
            cat.get(&full).or_else(|| cat.views.get(&full).map(|v| &v.def))
        }.cloned();
        if let Some(t) = &def {
            if file.columns.is_empty() {
                file.columns.extend(t.shown().iter().map(|c| c.name.clone()));
            }
        }
        let mut names = Vec::new();
        let mut values = Vec::new();
        let mut dry = Vec::new();
        // With a repeated input column MySQL keeps the last field.
        let mut last = HashMap::new();
        for (i, name) in file.columns.iter().enumerate() {
            last.insert(name.to_ascii_lowercase(), i);
        }
        for (name, _) in &file.set {
            last.remove(&name.to_ascii_lowercase());
        }
        for (i, name) in file.columns.iter().enumerate() {
            if !name.starts_with('@') && last.get(&name.to_ascii_lowercase()) == Some(&i) {
                names.push(name);
                values.push(Source::Field(i));
                dry.push("NULL");
            }
        }
        for (name, expr) in &file.set {
            names.push(name);
            values.push(assignment(&file, name, expr, &self.vars)?);
            dry.push(expr.as_str());
        }
        // (As MySQL: a client that sends a file cannot stop halfway, so LOCAL
        // says IGNORE by itself.)
        let op = if file.replace { "REPLACE" } else if file.local || file.ignore { "INSERT IGNORE" } else { "INSERT" };
        let strict = !self.set.lax() && op != "INSERT IGNORE";
        let cols = names.iter().map(|n| ident(n)).collect::<Vec<_>>().join(",");
        let insert = format!("{} INTO {}.{} ({}) VALUES ", op, ident(schema), ident(table), cols);
        let dry = dry.join(",");
        let parsed = nadb_sql::parse_in(&format!("{}({})", insert, dry), &db)?;
        if parsed.len() != 1 || !matches!(parsed[0].stmt, nadb_sql::ast::Stmt::Insert(_)) {
            return Err(Error::Sql(1064, "42000", "Invalid LOAD DATA SET clause".into()));
        }
        // Before sending 0xfb, even for an empty file. Each insert will be
        // checked again, including the row policy, where it runs.
        if !self.open_login {
            let acl = self.read_accounts(&mut Vec::new()).map_err(|e| Error::Sql(1105, "HY000", e))?;
            self.still(&acl).map_err(|(c, m)| Error::Sql(c, "28000", m))?;
            let me = self.my_access(&acl);
            if !file.local && !me.allows(nadb_sql::acl::FILE, "*", None) {
                return Err(Error::Sql(1045, "28000", format!("Access denied for user '{}'@'{}' (using password: YES)", me.who.0, me.who.1)));
            }
            nadb_sql::access::check(&parsed[0].stmt, &cat, &acl, &self.session(), &self.my_access(&acl))
                .map_err(|e| Error::Sql(e.code, "42000", e.text))?;
        }
        let t = def.ok_or_else(|| match cat.missing(&full) {
            e if e.starts_with("Unknown database '") => Error::Sql(1049, "42000", e),
            _ => Error::Sql(1146, "42S02", format!("Table '{}' doesn't exist", full)),
        })?;
        // A view's columns are those of a table: its defaults count, and its
        // names are in the warnings.
        let base = if self.temps.has(&full) { None } else { cat.views.get(&full).and_then(|_| nadb_sql::views::insert_target(&full, &cat, &self.session())) };
        let base = base.and_then(|(table, cols)| Some((cat.get(&table)?, table, cols)));
        let under = |name: &str| {
            let i = t.column(name)?;
            match &base {
                Some((b, _, cols)) => Some(cols.get(i)?.as_ref().and_then(|n| b.column(n)).map_or(&t.columns[i], |i| &b.columns[i])),
                None => Some(&t.columns[i]),
            }
        };
        let fires = cat.triggers.get(base.as_ref().map_or(&full, |b| &b.1)).is_some_and(|l| l.iter().any(|t| t.made.before && t.made.event == nadb_sql::parser::trigger::Event::Insert));
        let mut seen = std::collections::HashSet::new();
        for name in names {
            let i = t.column(name).ok_or_else(|| Error::Sql(1054, "42S22", format!("Unknown column '{}' in 'field list'", name)))?;
            if !seen.insert(i) {
                return Err(Error::Sql(1110, "42000", format!("Column '{}' specified twice", name)));
            }
        }
        self.wrote_accounts |= schema.eq_ignore_ascii_case(crate::auth::SYSTEM_DB);
        let fixed = file.field.is_empty() && file.enclosure.is_none();
        let mut widths = Vec::new();
        let mut targets = Vec::with_capacity(file.columns.len());
        for name in &file.columns {
            if name.starts_with('@') {
                if fixed {
                    return Err(Error::Sql(1409, "HY000", "Can't load value from file with fixed size rows to variable".into()));
                }
                targets.push(Target::Variable);
            } else {
                let c = under(name).ok_or_else(|| Error::Sql(1054, "42S22", format!("Unknown column '{}' in 'field list'", name)))?;
                targets.push(target(c, fixed, fires));
                if fixed {
                    widths.push(width(&c.kind)?);
                }
            }
        }
        let checked = !t.checks.is_empty() || base.as_ref().is_some_and(|b| !b.0.checks.is_empty()) || cat.views.contains_key(&full);
        let columns = base.as_ref().map_or(t.columns.len(), |b| b.0.columns.len()) + 2;
        let rows = if checked { (nadb_sql::warn::SHOWN / 2 / columns).clamp(1, 512) as u64 } else { 512 };
        let set = file.set.iter().filter_map(|(n, _)| under(n)).map(|c| c.name.clone()).collect();
        // (Last: only who may do all the rest hears of a file.)
        let from = match folder {
            Some(folder) if !file.local => Some(open_below(folder, &file.path)?),
            _ => None,
        };
        Ok(Plan { file, from, strict, at, db, insert, values, targets, set, rows, widths })
    }

    /// Write a page of rows, after `before` others of the file: what the
    /// server says of them.
    fn file_page(&mut self, plan: &Plan, sql: &str, before: u64, counts: &mut Counts) -> Result<Warned> {
        crate::look::begin();
        self.sql.typed_at = Some(plan.at);
        self.sql.who = self.of_me(false);
        let ans = self.run_checked(&plan.db, sql, None);
        self.sql.who.clear();
        self.sql.typed_at = None;
        let Some(j) = parse_json(&ans).filter(|j| j.get("ok") == Some(&J::Bool(true))) else {
            self.lost_tx(&ans);
            if crate::field(&ans, "error") == Some(crate::server::MOVED) {
                return Err(Error::Sql(1205, "HY000", "Table definitions changed during LOAD DATA; try again".into()));
            }
            return Err(Error::Answer(renumber(&ans, before, "\"")));
        };
        let old = std::mem::take(&mut self.warned);
        self.hear_json(&j);
        let mut told = std::mem::replace(&mut self.warned, old);
        for w in &mut told.list {
            w.text = renumber(&w.text, before, "");
        }
        if let Some(bytes) = j.get("transaction_bytes") {
            return Err(Error::Answer(crate::server::entry_too_large(bytes.u64() as usize)));
        }
        counts.affected += j.get("affected").map_or(0, J::u64);
        if counts.id == 0 {
            counts.id = j.get("last_insert_id").map_or(0, J::u64);
            if counts.id != 0 {
                self.insert_id_used();
            }
        }
        Ok(told)
    }

    /// Write the rows at hand, if any.
    fn file_flush(&mut self, plan: &Plan, page: &mut Page, counts: &mut Counts) -> Result<()> {
        if page.rows == 0 {
            return Ok(());
        }
        let Warned { n, errors, list } = self.file_page(plan, &page.sql, page.before, counts)?;
        let whole = n == list.len() as u64;
        // (The numbers in the messages pass over rows a CHECK kept out.)
        let (mut out, mut taken, mut left) = (0, 0, Vec::with_capacity(list.len()));
        for mut w in list {
            if kept_out(&w) {
                out += 1;
            } else if let Some((i, row)) = plan.place(&w.text) {
                let at = (row - page.before.min(row) + out, i);
                if page.resets.contains(&at) {
                    // The value MySQL puts there itself: nobody gave it.
                    page.noisy.insert(i, true);
                    taken += 1;
                    continue;
                }
                if let Some(text) = page.led.get(&at) {
                    show_whole(&mut w, text);
                }
            }
            left.push(w);
        }
        // (Of warnings that were only counted, what such values had before.)
        let noise = if whole { taken } else { page.resets.iter().filter(|r| page.noisy.get(&r.1) == Some(&true)).count() as u64 };
        self.warned.append(Warned { n: n.saturating_sub(noise), errors, list: left });
        page.before += page.rows - out.min(page.rows);
        page.rows = 0;
        page.resets.clear();
        page.led.clear();
        // Avoid holding an unusually large page while waiting for the next
        // packet, after the row has been charged as writes.
        if page.sql.capacity() > 512 * 1024 {
            page.sql = plan.insert.clone();
        } else {
            page.sql.truncate(plan.insert.len());
        }
        Ok(())
    }

    /// Write a row the reader has something to say of, alone in its page.
    /// MySQL tells first of the values, then of missing fields, of SET, of
    /// NULLs, of the whole row and of what is left of the line.
    fn file_row(&mut self, plan: &Plan, page: &mut Page, r: &Remarks, strict: bool, counts: &mut Counts) -> Result<()> {
        let row = page.before + 1;
        let name = |i: &usize| match &plan.targets[*i] {
            Target::Column { name, .. } => name.as_str(),
            _ => "",
        };
        let bad = r.bad.as_ref().map_or(usize::MAX, |b| b.0);
        let refused = if !strict {
            None
        } else if let Some((i, bytes)) = &r.bad {
            Some(Error::Sql(1366, "HY000", format!("Incorrect string value: '{}' for column '{}' at row {}", bytes, name(i), row)))
        } else if r.missing > 0 {
            Some(Error::Sql(1261, "01000", Remarks::missing(row)))
        } else {
            r.nulls.first().map(|i| Error::Sql(1263, "22004", Remarks::null(name(i), row)))
        };
        let told = match (self.file_page(plan, &page.sql, page.before, counts), refused) {
            // (A value it cannot take comes first.)
            (Err(Error::Answer(a)), Some(e)) if self.sql.tx.is_some() => {
                let of_value = parse_json(&a).is_some_and(|j| j.get("detail").and_then(|d| d.str())
                    .and_then(|d| named(d).map(|n| plan.targets.iter().position(|t| matches!(t, Target::Column { name, .. } if name.eq_ignore_ascii_case(n))).unwrap_or(0)))
                    .is_some_and(|i| i < bad));
                return Err(if of_value { Error::Answer(a) } else { e });
            }
            (Ok(_), Some(e)) => return Err(e),
            (told, _) => told?,
        };
        let out = told.list.iter().any(kept_out);
        page.before += !out as u64;
        page.rows = 0;
        page.sql.truncate(plan.insert.len());
        let Warned { mut n, errors, list } = told;
        let mut parts: [Vec<Warning>; 3] = Default::default();
        for mut w in list {
            if let Some((_, whole)) = r.led.iter().find(|l| named(&w.text) == Some(name(&l.0))) {
                show_whole(&mut w, whole);
            }
            let col = named(&w.text);
            if let Some(i) = r.resets.iter().find(|i| col == Some(name(i))) {
                // The value MySQL puts there itself: nobody gave it.
                page.noisy.insert(*i, true);
                n -= 1;
                continue;
            }
            let is = |x: &str| col.is_some_and(|c| c.eq_ignore_ascii_case(x));
            let set = plan.set.iter().any(|x| is(x));
            let field = plan.targets.iter().any(|t| matches!(t, Target::Column { name, .. } if is(name)));
            parts[if set { 1 } else if field { 0 } else { 2 }].push(w);
        }
        for i in &r.resets {
            page.noisy.entry(*i).or_insert(false);
        }
        let shown = parts.iter().map(Vec::len).sum::<usize>() as u64;
        let [values, set, rest] = parts.map(|list| Warned { n: list.len() as u64, errors: 0, list });
        self.warned.append(values);
        for _ in 0..r.missing {
            self.warned.add(Level::Warning, 1261, Remarks::missing(row));
        }
        for i in r.nulls.iter().filter(|i| plan.set.iter().any(|x| x.eq_ignore_ascii_case(name(i)))) {
            self.warned.add(Level::Warning, 1048, format!("Column '{}' cannot be null", name(i)));
        }
        self.warned.append(set);
        for i in &r.nulls {
            self.warned.add(Level::Warning, 1263, Remarks::null(name(i), row));
        }
        self.warned.append(rest);
        self.warned.append(Warned { n: n.saturating_sub(shown), errors, list: Vec::new() });
        // (MySQL goes on at once after a row a CHECK keeps out.)
        if r.cut && !out {
            if strict {
                return Err(Error::Sql(1262, "01000", Remarks::cut(row)));
            }
            self.warned.add(Level::Warning, 1262, Remarks::cut(row));
        }
        Ok(())
    }

    fn read_file(&mut self, plan: &Plan, input: &mut input::Input) -> Result<Counts> {
        let f = &plan.file;
        if f.local {
            self.io.put(&[&[0xfb], f.path.as_bytes()].concat());
            self.io.flush()?;
        }
        input.skip(&mut self.io, f)?;
        let strict = plan.strict;
        let mut counts = Counts::default();
        let mut page = Page { sql: plan.insert.clone(), ..Page::default() };
        let mut vars = HashMap::new();
        while let Some(row) = input.row(&mut self.io, f, &plan.widths)? {
            let mut r = Remarks { cut: row.cut, ..Remarks::default() };
            let mut fields = Vec::with_capacity(f.columns.len());
            for (i, target) in plan.targets.iter().enumerate() {
                let value = match (row.fields.get(i), target) {
                    (None, Target::Variable) => "NULL".into(),
                    (None, Target::Generated) => {
                        r.missing += 1;
                        "DEFAULT".into()
                    }
                    (None, Target::Column { missing, any, .. }) => {
                        r.missing += 1;
                        r.resets.push(i);
                        // (Strictly the row is refused, but not for this.)
                        (if strict { any } else { missing }).to_string()
                    }
                    (Some(_), Target::Generated) => "DEFAULT".into(),
                    (Some(None), Target::Column { reset: Some(reset), .. }) => {
                        // (A TIMESTAMP is the time of day then, and nothing is said.)
                        if *reset != "CURRENT_TIMESTAMP" {
                            r.resets.push(i);
                            r.nulls.push(i);
                        }
                        "NULL".into()
                    }
                    (Some(None), _) => "NULL".into(),
                    (Some(Some(bytes)), target) => {
                        let takes = if let Target::Column { takes, .. } = target { *takes } else { Takes::Text };
                        // (An ENUM's number 0, its '', which INSERT warns of.)
                        if !strict && takes == Takes::Member && (1..6).contains(&bytes.len()) && bytes.iter().all(|b| *b == b'0') {
                            r.resets.push(i);
                            fields.push("''".into());
                            continue;
                        }
                        let lead = match takes {
                            Takes::Whole if strict && f.charset != "binary" => None,
                            Takes::Number if strict => None,
                            Takes::Whole | Takes::Number => leading(bytes, takes == Takes::Whole && f.charset == "binary"),
                            _ => None,
                        };
                        if let (true, Takes::Text, Target::Column { letters, .. }, None, true, Err(e)) = (strict, takes, target, &r.bad, f.charset != "latin1", std::str::from_utf8(bytes)) {
                            // (One too long is told of first, 1406.)
                            let good = String::from_utf8_lossy(&bytes[..e.valid_up_to()]);
                            if letters.is_some_and(|n| good.chars().count() >= n) {
                                fields.push(quote(format!("{}x", good).as_bytes()));
                                continue;
                            }
                            r.bad = Some((i, nadb_sql::value::printable(&bytes[e.valid_up_to()..])));
                            fields.push("''".into());
                            continue;
                        }
                        if lead.is_some() {
                            r.led.push((i, nadb_sql::warn::shown(&String::from_utf8_lossy(bytes))));
                        }
                        match literal(lead.as_deref().unwrap_or(bytes), &f.charset, takes) {
                            Ok(v) => v,
                            Err(e) => {
                                // What the rows before it say comes first.
                                self.file_flush(plan, &mut page, &mut counts)?;
                                return Err(e);
                            }
                        }
                    }
                };
                fields.push(value);
            }
            drop(row);
            // A row with a remark goes alone, for the order of its warnings.
            // Each adds one, and only so many are kept: the rest is a number.
            // (A value of our own is tried once, whether it warns.)
            let alone = r.any() && (strict || self.warned.list.len() < nadb_sql::warn::SHOWN || r.resets.iter().any(|i| !page.noisy.contains_key(i)));
            if alone {
                input.check()?;
                self.file_flush(plan, &mut page, &mut counts)?;
            }
            let sql = &mut page.sql;
            if sql.len() != plan.insert.len() {
                sql.push(',');
            }
            sql.push('(');
            for (i, from) in plan.values.iter().enumerate() {
                if i != 0 {
                    sql.push(',');
                }
                match from {
                    Source::Field(j) => sql.push_str(match &plan.targets[*j] {
                        Target::Column { reset: Some(reset), any, .. } if fields[*j] == "NULL" => if strict { any } else { reset },
                        _ => &fields[*j],
                    }),
                    Source::Set(parts) => {
                        for part in parts {
                            let text = match part {
                                Part::Text(s) => s,
                                Part::Field(j) => &fields[*j],
                            };
                            if sql.len() + text.len() > crate::answer::budget() {
                                return Err(Error::memory());
                            }
                            sql.push_str(text);
                        }
                    }
                }
            }
            for (name, value) in f.columns.iter().zip(fields) {
                if name.starts_with('@') {
                    vars.insert(name.to_ascii_lowercase(), value);
                }
            }
            sql.push(')');
            page.rows += 1;
            let held = vars.values().map(String::capacity).sum::<usize>();
            // Work units only. No commit between pages.
            if alone {
                input.keep(held + page.sql.capacity())?;
                self.file_row(plan, &mut page, &r, strict, &mut counts)?;
            } else {
                for _ in 0..r.missing {
                    self.warned.add(Level::Warning, 1261, "");
                }
                for _ in 0..r.nulls.len() + r.cut as usize {
                    self.warned.add(Level::Warning, 1262, "");
                }
                page.resets.extend(r.resets.iter().map(|i| (page.rows, *i)));
                page.led.extend(r.led.into_iter().map(|(i, text)| ((page.rows, i), text)));
                if page.sql.len() >= 256 * 1024 || page.rows >= plan.rows {
                    input.check()?;
                    input.keep(held + page.sql.capacity())?;
                    self.file_flush(plan, &mut page, &mut counts)?;
                }
            }
            input.keep(held + page.sql.capacity())?;
        }
        input.check()?;
        self.file_flush(plan, &mut page, &mut counts)?;
        counts.records = page.before;
        input.check()?;
        if !vars.is_empty() {
            let old = self.vars.clone();
            self.vars.extend(vars);
            if let Err(msg) = self.hold_vars() {
                self.vars = old;
                let _ = self.hold_vars();
                return Err(Error::Sql(1105, "HY000", msg));
            }
        }
        Ok(counts)
    }

    fn file_control(&mut self, db: &str, text: &str) -> Result<()> {
        crate::look::begin();
        let ans = self.sql.run(db, text);
        if !ans.starts_with("{\"ok\":true") {
            self.lost_tx(&ans);
            return Err(Error::Answer(ans));
        }
        Ok(())
    }

    fn import_file(&mut self, sql: &str) -> Result<()> {
        let mut plan = self.plan_file(sql)?;
        let own = self.autocommit && self.sql.tx.is_none();
        if self.sql.tx.is_none() {
            self.begin_tx(false, false, false);
        }
        let mark = format!("nadb_load_{:016x}", new_tx_id(self.id));
        if !own {
            self.file_control(&plan.db, &format!("SAVEPOINT {}", mark))?;
        }
        let mut input = match plan.from.take() {
            Some(file) => input::Input::of_file(self.process.stopper(), file),
            None => input::Input::new(self.process.stopper()),
        };
        // One statement has one time, however long the file takes.
        let stamp = self.set.stamp;
        if stamp == 0 {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
            self.set.stamp = now.as_micros() as u64;
            self.sql.opts = self.set.frame();
        }
        let mut result = self.read_file(&plan, &mut input);
        if stamp == 0 {
            self.set.stamp = 0;
            self.sql.opts = self.set.frame();
        }
        input.release();
        crate::look::begin();
        // A KILL of the upload must not cancel its rollback. Keep any
        // transaction error here until the last packet sets the reply number.
        let key = self.sql.key.take();
        let cleanup = if self.sql.tx.is_none() {
            // file_page already returned the loss of the transaction.
            Ok(())
        } else if own {
            self.finish_tx(if result.is_ok() { "COMMIT" } else { "ROLLBACK" }).map_err(Error::Answer)
        } else {
            let undo = if result.is_err() { self.file_control(&plan.db, &format!("ROLLBACK TO SAVEPOINT {}", mark)) } else { Ok(()) };
            undo.and_then(|_| self.file_control(&plan.db, &format!("RELEASE SAVEPOINT {}", mark))).map_err(|_| {
                // Even a successful fallback rollback discards the caller's
                // earlier writes. Report the loss now, before a later COMMIT
                // can succeed with no transaction open.
                if self.sql.tx.is_some() {
                    let _ = self.finish_tx("ROLLBACK");
                }
                Error::Sql(1213, "40001", "LOAD DATA could not restore its savepoint. The whole transaction was abandoned. Retry the transaction".into())
            })
        };
        self.sql.key = key;
        if let Err(e) = cleanup {
            if !matches!(result, Err(Error::Broken)) {
                result = Err(e);
            }
        }
        // Drop the buffers and release the writes before draining a rejected
        // upload. If framing is lost, do not interpret any bytes as commands.
        if matches!(result, Err(Error::Broken)) {
            return Err(Error::Broken);
        }
        input.drain(&mut self.io)?;
        let c = result?;
        if c.id > 0 {
            self.last_insert_id = c.id;
        }
        let info = format!("Records: {}  Deleted: {}  Skipped: {}  Warnings: {}", c.records, c.affected.saturating_sub(c.records), c.records.saturating_sub(c.affected), self.warned.n);
        // MySQL 9.7.4 updates LAST_INSERT_ID(), but sends zero in
        // the LOAD DATA OK packet even for an auto-increment column.
        self.ok(c.affected, 0, false, &info);
        Ok(())
    }

    pub(super) fn local_file(&mut self, sql: &str) {
        if !self.still_in(true, true) {
            return;
        }
        self.error_state = None;
        self.warned_before = (self.warned.n, self.warned.errors);
        self.warned = Warned::default();
        self.sql.due = None;
        self.sql.stream = false;
        let (text, token) = match crate::rowsec::take_hint(sql) {
            Ok(x) => x,
            Err(e) => return self.err(1064, "42000", &e),
        };
        self.process.runs("Query", &self.db, &text);
        if token.is_some() && self.open_login {
            return self.err(1227, "42000", NO_ACCOUNT);
        }
        let old = std::mem::replace(&mut self.token_here, token);
        // Only the file transfer has a read timeout. A silent client
        // between packets must not keep an open transaction indefinitely.
        let timeout = Duration::from_secs(nadb_sql::query::NET_READ_TIMEOUT);
        let result = match self.io.w.sock().set_read_timeout(Some(timeout)) {
            Ok(()) => self.import_file(&text),
            Err(_) => Err(Error::Broken),
        };
        self.closing |= self.io.w.sock().set_read_timeout(None).is_err();
        self.token_here = old;
        match result {
            Ok(()) => (),
            Err(Error::Broken) => self.closing = true,
            Err(Error::Sql(code, state, msg)) => self.err(code, state, &msg),
            Err(Error::Answer(ans)) => {
                self.answer(&ans, false, false, false);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_files_below_the_folder_are_opened() {
        let top = std::env::temp_dir().join(format!("nadb-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&top);
        let (folder, data, other) = (top.join("in"), top.join("data"), top.join("in-other"));
        for d in [&folder.join("sub"), &data, &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        let link = |to: &Path, at: &str| std::os::unix::fs::symlink(to, folder.join(at)).unwrap();
        std::fs::write(folder.join("ok"), "1").unwrap();
        std::fs::write(folder.join("sub/ok"), "1").unwrap();
        std::fs::write(other.join("secret"), "1").unwrap();
        link(&other.join("secret"), "out");
        link(&other, "away");
        link(&other.join("none"), "dangling");
        link(&folder.join("sub/ok"), "within");
        let real = good_folder(&folder, &data, &[]).unwrap();
        let code = |p: &Path| match open_below(&real, p.to_str().unwrap()) {
            Ok(_) => 0,
            Err(Error::Sql(code, ..)) => code,
            Err(_) => 1,
        };
        for (p, want) in [("ok", 0), ("sub/ok", 0), ("sub/../ok", 0), ("within", 0), ("none", 13), ("sub", 1085), ("", 1085), ("out", 1290), ("away/secret", 1290), ("away/none", 1290), ("dangling", 1290), ("../in-other/secret", 1290), ("../in-other/none", 1290), ("none/../../in-other/secret", 1290), ("../data", 1290)] {
            assert_eq!(code(&folder.join(p)), want, "{}", p);
        }
        for p in ["ok", "", "/etc/passwd", "/proc/self/environ", "/dev/stdin"] {
            assert_eq!(code(Path::new(p)), 1290, "{}", p);
        }
        // Not the folder of the node's data, none around it and none in it.
        for bad in [&top, &data, Path::new("/"), &folder.join("none"), &folder.join("ok"), Path::new("."), &data.join("x")] {
            assert!(good_folder(bad, &data, &[]).is_err(), "{}", bad.display());
        }
        // Nor one with a key in it, by any name.
        let key = |p: &str| [folder.join(p).to_str().unwrap().to_string()];
        for k in ["ok", "sub/../ok", "sub/ok", "within", "away/../in/ok"] {
            assert!(good_folder(&folder, &data, &key(k)).is_err(), "{}", k);
        }
        assert!(good_folder(&folder, &data, &key("../in-other/secret")).is_ok());
        std::fs::remove_dir_all(&top).unwrap();
    }
}
