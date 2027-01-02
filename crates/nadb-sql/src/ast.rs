//! Syntax tree for the MySQL subset nadb accepts (doc 08 §6).
//! Attributes are kept as written so `SHOW CREATE TABLE` round-trips.

#[derive(Clone, Debug, PartialEq)]
pub enum Lit {
    Null,
    Bool(bool),
    /// Number exactly as written.
    Num(String),
    Str(String),
    /// The parameter of this number: only where `parser::parse_marked` was
    /// told that one stands (a text cannot say so).
    Param(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Lit(Lit),
    /// Optional qualifier (table), column name.
    Col(Option<String>, String),
    Unary(&'static str, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    Func(String, Vec<Expr>),
    /// CURRENT_TIMESTAMP / NOW-like keyword without parentheses, with optional precision.
    Keyword(String, Option<u32>),
    In { e: Box<Expr>, list: Vec<Expr>, not: bool },
    Between { e: Box<Expr>, lo: Box<Expr>, hi: Box<Expr>, not: bool },
    Like { e: Box<Expr>, pat: Box<Expr>, not: bool },
    Is { e: Box<Expr>, what: Lit, not: bool },
    Case { operand: Option<Box<Expr>>, arms: Vec<(Expr, Expr)>, otherwise: Option<Box<Expr>> },
    Cast { e: Box<Expr>, ty: String },
    /// `col -> '$.path'` (false) or `col ->> '$.path'` (true).
    Json { e: Box<Expr>, path: String, unquote: bool },
    Star,
    /// `(SELECT ...)` as a value: one column, at most one row (NULL if none).
    /// As the only item of an IN list, `x IN (SELECT ...)`: the rows' first
    /// column. Correlated columns come from the outer row.
    Subquery(Box<Select>),
    /// `EXISTS (SELECT ...)`.
    Exists(Box<Select>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    TinyInt,
    SmallInt,
    MediumInt,
    Int,
    BigInt,
    Decimal,
    Float,
    Double,
    Bit,
    Char,
    Varchar,
    Binary,
    Varbinary,
    TinyText,
    Text,
    MediumText,
    LongText,
    TinyBlob,
    Blob,
    MediumBlob,
    LongBlob,
    Enum,
    Set,
    Json,
    Date,
    Time,
    Datetime,
    Timestamp,
    Year,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Type {
    pub base: Base,
    /// The type name as MySQL prints it (lower case).
    pub name: String,
    /// Length / precision / scale / fractional seconds, as written.
    pub args: Vec<u32>,
    /// ENUM / SET members.
    pub members: Vec<String>,
    pub unsigned: bool,
    pub zerofill: bool,
}

impl Type {
    pub fn is_integer(&self) -> bool {
        matches!(self.base, Base::TinyInt | Base::SmallInt | Base::MediumInt | Base::Int | Base::BigInt)
    }
    pub fn is_string(&self) -> bool {
        matches!(self.base, Base::Char | Base::Varchar | Base::TinyText | Base::Text | Base::MediumText | Base::LongText | Base::Enum | Base::Set)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Default {
    Value(Lit),
    /// CURRENT_TIMESTAMP[(n)] (also NOW(), LOCALTIMESTAMP...), printed as written.
    Keyword(String, Option<u32>),
    /// DEFAULT (expr)
    Expr(Expr),
    /// No default at all, not even NULL: what ALTER ... DROP DEFAULT leaves
    /// (an INSERT that omits the column is refused, MySQL's 1364). Written
    /// `/*!99999 NO DEFAULT */`, which MySQL reads past and nadb reads.
    None,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Column {
    pub name: String,
    pub ty: Type,
    pub charset: Option<String>,
    pub collate: Option<String>,
    /// (expression, stored)
    pub generated: Option<(Expr, bool)>,
    /// Some(false) = NOT NULL, Some(true) = NULL written, None = not written.
    pub null: Option<bool>,
    pub default: Option<Default>,
    pub on_update: Option<(String, Option<u32>)>,
    pub auto_increment: bool,
    pub comment: Option<String>,
    /// Inline PRIMARY KEY / UNIQUE (not used by mysqldump, which lists keys separately).
    pub inline_primary: bool,
    pub inline_unique: bool,
    /// Something of it that nadb does not have: a new table is refused.
    pub not_yet: Option<&'static str>,
}

impl Column {
    pub fn nullable(&self) -> bool {
        self.null != Some(false) && !self.inline_primary
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct IndexPart {
    /// Column name, or None for a functional part.
    pub column: Option<String>,
    pub expr: Option<Expr>,
    /// The expression as written (SHOW CREATE TABLE, an ALTER's rebuild).
    pub src: Option<String>,
    pub prefix: Option<u32>,
    pub desc: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexKind {
    Primary,
    Unique,
    Plain,
    Fulltext,
    Spatial,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Index {
    pub kind: IndexKind,
    pub name: Option<String>,
    pub parts: Vec<IndexPart>,
    pub using: Option<String>,
    pub comment: Option<String>,
    pub invisible: bool,
    /// The number its entries are stored under, where the stored CREATE TABLE
    /// says one (`alter::NUMBER`); else its place in the list.
    pub number: Option<u16>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FkAction {
    Restrict,
    Cascade,
    SetNull,
    NoAction,
    SetDefault,
}

impl FkAction {
    pub fn sql(&self) -> &'static str {
        match self {
            FkAction::Restrict => "RESTRICT",
            FkAction::Cascade => "CASCADE",
            FkAction::SetNull => "SET NULL",
            FkAction::NoAction => "NO ACTION",
            FkAction::SetDefault => "SET DEFAULT",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ForeignKey {
    pub name: Option<String>,
    pub columns: Vec<String>,
    pub ref_table: String,
    pub ref_columns: Vec<String>,
    pub on_delete: Option<FkAction>,
    pub on_update: Option<FkAction>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Check {
    pub name: Option<String>,
    pub expr: Expr,
    /// The expression as written, without its parentheses.
    pub src: String,
    pub enforced: bool,
    /// The column it is written behind.
    pub column: Option<String>,
}

#[derive(Clone, Debug, PartialEq, std::default::Default)]
pub struct DatabaseOptions {
    pub charset: Option<String>,
    pub collation: Option<String>,
    pub encryption: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum OptVal {
    Word(String),
    Str(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Duplicate {
    Error,
    Ignore,
    Replace,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateTable {
    pub name: String,
    pub if_not_exists: bool,
    pub columns: Vec<Column>,
    pub indexes: Vec<Index>,
    pub foreign_keys: Vec<ForeignKey>,
    pub checks: Vec<Check>,
    /// Table options in written order, e.g. ("ENGINE", Word("InnoDB")), ("DEFAULT CHARSET", ...).
    pub options: Vec<(String, OptVal)>,
    /// Each element of the body as written, in order (ALTER TABLE rebuilds
    /// the statement from these). A column's text leaves out its name.
    pub elements: Vec<(Elem, String)>,
    /// The table options as written (after the closing parenthesis).
    pub options_src: String,
    /// CREATE TABLE ... [AS] SELECT: the columns and rows come from this
    /// query too (exec writes the table out as a plain CREATE TABLE).
    pub select: Option<Box<Select>>,
    pub duplicate: Duplicate,
    /// CREATE TABLE t LIKE u (or (LIKE u)): u's definition, not its rows.
    pub like: Option<String>,
    /// CREATE TEMPORARY TABLE: of this connection (temporary.rs).
    pub temporary: bool,
}

/// What an element of a CREATE TABLE body is.
#[derive(Clone, Debug, PartialEq)]
pub enum Elem {
    Column(String),
    Primary,
    /// Position in `indexes`.
    Index(usize),
    /// Position in `foreign_keys`.
    ForeignKey(usize),
    /// Position in `checks`.
    Check(usize),
}

/// ALTER TABLE name action, action...
#[derive(Clone, Debug, PartialEq)]
pub struct AlterTable {
    pub name: String,
    /// Written as CREATE INDEX or DROP INDEX (another privilege).
    pub index_stmt: bool,
    pub actions: Vec<AlterAction>,
}

/// Where a column goes: FIRST, AFTER col, or (None) where it was / last.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    Keep,
    First,
    After(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum AlterAction {
    /// ADD [COLUMN] / MODIFY / CHANGE: `old` is the column replaced (None: a
    /// new one); `def` holds the column as parsed, with its text.
    Column { old: Option<String>, def: Box<CreateTable>, place: Place },
    /// ADD of an index, key, foreign key or check: parsed into `def`.
    Add(Box<CreateTable>),
    DropColumn(String),
    DropIndex(String),
    DropForeignKey(String),
    DropPrimary,
    /// DROP CONSTRAINT / DROP CHECK: a foreign key, check or unique key.
    DropConstraint(String),
    /// DROP CHECK: a check only.
    DropCheck(String),
    /// ALTER {CHECK | CONSTRAINT} name [NOT] ENFORCED.
    Enforce { check: bool, name: String, enforced: bool },
    RenameColumn { from: String, to: String },
    RenameIndex { from: String, to: String },
    /// ALTER INDEX name VISIBLE | INVISIBLE.
    ShowIndex { name: String, visible: bool },
    /// ALTER [COLUMN] c SET DEFAULT v (the value's text) / DROP DEFAULT (None).
    Default { column: String, value: Option<String> },
    /// RENAME [TO | AS] name: only alone in its statement.
    RenameTable(String),
    /// FORCE: every row and key written again.
    Force,
    /// ALGORITHM=, LOCK=: how MySQL would do it; nadb picks its own
    /// way (one entry, or chunks), so nothing to do. Some: a value MySQL
    /// does not know (1800, 1801), refused when the statement runs.
    Hint(Option<String>),
    /// ALGORITHM=COPY: the same, but the answer counts the rows.
    ByCopy,
    /// A table option: ENGINE, COMMENT, AUTO_INCREMENT, [DEFAULT] CHARSET
    /// ("DEFAULT CHARSET") or COLLATE ("COLLATE"), ROW_FORMAT, ...
    TableOption(String, OptVal),
    /// CONVERT TO CHARACTER SET cs [COLLATE c]: the table's default and
    /// every text column.
    Convert { charset: String, collate: Option<String> },
}

impl CreateTable {
    pub fn empty(name: String) -> CreateTable {
        CreateTable { name, if_not_exists: false, columns: vec![], indexes: vec![], foreign_keys: vec![], checks: vec![], options: vec![], elements: vec![], options_src: String::new(), select: None, duplicate: Duplicate::Error, like: None, temporary: false }
    }
    pub fn option(&self, key: &str) -> Option<&str> {
        self.options.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| match v {
            OptVal::Word(s) | OptVal::Str(s) => s.as_str(),
        })
    }
    pub fn primary_key(&self) -> Option<&Index> {
        self.indexes.iter().find(|i| i.kind == IndexKind::Primary)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Insert {
    pub table: String,
    pub columns: Option<Vec<String>>,
    pub rows: Vec<Vec<Expr>>,
    pub replace: bool,
    pub ignore: bool,
    pub on_duplicate: Vec<(String, Expr)>,
    /// INSERT ... SELECT: the rows come from this query (`rows` is empty).
    pub select: Option<Box<Select>>,
    /// VALUES (...) AS name [(cols)]: MySQL 8.0.19's name for the row being
    /// inserted, in ON DUPLICATE KEY UPDATE (resolved by exec, which knows
    /// the table's columns).
    pub row_alias: Option<(String, Option<Vec<String>>)>,
    /// The columns ON DUPLICATE KEY UPDATE assigns that were named with
    /// their table: [database,] table, column.
    pub named: Vec<Vec<String>>,
    /// Its values or assignments have a subquery.
    pub subqueries: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    /// The connections with these tokens are gone, their temporary tables
    /// with them (the server's own: temporary.rs).
    EndTemporary { from: u64, to: u64 },
    CreateTable(CreateTable),
    AlterTable(AlterTable),
    Insert(Insert),
    /// DROP [TEMPORARY] TABLE.
    DropTable { names: Vec<String>, if_exists: bool, temporary: bool },
    Select(Select),
    Update(Update),
    Delete(Delete),
    Show(Show),
    /// BEGIN / START TRANSACTION.
    Begin,
    Commit,
    Rollback,
    /// SAVEPOINT name / ROLLBACK TO [SAVEPOINT] name / RELEASE SAVEPOINT name.
    Savepoint(String),
    RollbackTo(String),
    ReleaseSavepoint(String),
    Use(String),
    /// TRUNCATE [TABLE] name.
    Truncate(String),
    /// RENAME TABLE a TO b [, c TO d]..., in order.
    RenameTable(Vec<(String, String)>),
    CreateDatabase { name: String, if_not_exists: bool, options: DatabaseOptions },
    AlterDatabase { name: Option<String>, options: DatabaseOptions },
    /// DROP {DATABASE | SCHEMA} [IF EXISTS] name.
    DropDatabase { name: String, if_exists: bool },
    /// Clear some rows of dropped tables (ddl.rs): from the Peacekeeper to
    /// itself, never read from a text.
    Sweep,
    /// The next piece of an ALTER TABLE that copies its table (alter::step):
    /// likewise.
    AlterStep,
    /// Which tables hold what their expressions give now (rules.rs): likewise.
    Rules(crate::rules::Step),
    /// A piece of a backup being restored (load.rs): never read from a text.
    Load(crate::load::Load),
    /// A statement nadb reads but does not act on yet (SET, LOCK TABLES, ...):
    /// its first word, upper case.
    Other(String),
    /// CREATE [OR REPLACE] VIEW, ALTER VIEW.
    CreateView(CreateView),
    DropView { names: Vec<String>, if_exists: bool },
    CreateTrigger(Box<crate::parser::trigger::CreateTrigger>),
    DropTrigger { name: String, if_exists: bool },
    CreateProcedure(Box<crate::parser::procedure::CreateProcedure>),
    /// CREATE EVENT, ALTER EVENT.
    Event(Box<crate::parser::event::EventStmt>),
    DropEvent { name: String, if_exists: bool },
    /// The Peacekeeper's own: this event runs now (events::claim). Never
    /// read from a text.
    EventDue(Box<crate::events::Claim>),
    /// (Of a procedure, or of a stored function.)
    DropProcedure { name: String, if_exists: bool, function: bool },
}

impl Stmt {
    /// Is it about temporary tables only? (Run alone, as DDL, but in no
    /// transaction's way.)
    pub fn of_temporary(&self) -> bool {
        matches!(self, Stmt::CreateTable(c) if c.temporary) || matches!(self, Stmt::DropTable { temporary: true, .. } | Stmt::EndTemporary { .. })
    }

    /// The table whose open transactions it waits for, as MySQL's metadata
    /// lock: an ALTER, or a change of its triggers.
    pub fn waits_for(&self, cat: &crate::catalog::Catalog, s: &crate::exec::Session) -> Option<String> {
        match self {
            Stmt::AlterTable(a) => Some(crate::exec::qualify(s, &a.name)),
            Stmt::CreateTrigger(t) => Some(t.table_of(s)),
            Stmt::DropTrigger { name, .. } => crate::triggers::find(name, cat, s).map(|t| t.table.clone()),
            _ => None,
        }
    }

    /// Does it change what tables or views there are?
    pub fn is_ddl(&self) -> bool {
        // (A temporary table is no DDL: of one connection, no implicit
        // commit, as MySQL.)
        if matches!(self, Stmt::CreateTable(c) if c.temporary) || matches!(self, Stmt::DropTable { temporary: true, .. }) {
            return false;
        }
        matches!(self, Stmt::CreateTable(_) | Stmt::DropTable { .. } | Stmt::AlterTable(_) | Stmt::CreateView(_) | Stmt::DropView { .. } | Stmt::CreateTrigger(_) | Stmt::DropTrigger { .. } | Stmt::CreateProcedure(_) | Stmt::DropProcedure { .. } | Stmt::Event(_) | Stmt::DropEvent { .. } | Stmt::Truncate(_) | Stmt::RenameTable(_) | Stmt::CreateDatabase { .. } | Stmt::AlterDatabase { .. } | Stmt::DropDatabase { .. }) || matches!(self, Stmt::Load(l) if l.alone())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateView {
    pub name: String,
    pub columns: Option<Vec<String>>,
    /// OR REPLACE, or ALTER.
    pub replace: bool,
    pub alter: bool,
    /// `user@host`, when it is written; Some(None): CURRENT_USER is. What
    /// ALTER VIEW does not write (None, here and below) stays as it was.
    pub definer: Option<Option<String>>,
    /// SQL SECURITY INVOKER (true) or DEFINER.
    pub invoker: Option<bool>,
    /// The SELECT as written, and parsed.
    pub text: String,
    pub select: Box<Select>,
    /// WITH [CASCADED | LOCAL] CHECK OPTION.
    pub check: CheckOption,
    /// ALGORITHM=: 0 UNDEFINED, 1 MERGE, 2 TEMPTABLE (never written through).
    pub algorithm: u8,
}

impl CreateView {
    /// The account written as its definer.
    pub fn names(&self) -> Option<&String> {
        self.definer.as_ref().and_then(|d| d.as_ref())
    }
}

/// What rows a write through a view must stay within: its own WHERE
/// (LOCAL), and those of the views under it (CASCADED).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CheckOption {
    #[default]
    None,
    Local,
    Cascaded,
}

/// A table named in a query: optional database, name, optional alias.
#[derive(Clone, Debug, PartialEq)]
pub struct TableRef {
    pub db: Option<String>,
    pub name: String,
    pub alias: Option<String>,
    /// A derived table, `(SELECT ...) AS name`: `name` is its alias.
    pub sub: Option<Box<Select>>,
    /// What the columns of `sub` are called, if not as in it (a view's).
    pub cols: Option<Vec<String>>,
    /// A WITH name's query: the same number wherever it is named, so a
    /// statement runs it once (RAND() is one value in both).
    pub shared: Option<u64>,
    /// LATERAL: `sub` may name columns of the tables before it.
    pub lateral: bool,
    /// Indexes allowed or excluded for row lookup, ordering, and grouping.
    pub hints: Vec<IndexHint>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexHintKind {
    Use,
    Force,
    Ignore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexHintScope {
    Join,
    Order,
    Group,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexHint {
    pub kind: IndexHintKind,
    /// None applies the hint to all three phases of the read.
    pub scope: Option<IndexHintScope>,
    pub names: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum JoinKind {
    Inner,
    Left,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Join {
    pub kind: JoinKind,
    pub table: TableRef,
    pub on: Option<Expr>,
    /// Bracketed joins that start at this table, outermost first.
    pub groups: Vec<JoinGroup>,
}

/// `[LEFT] JOIN (b JOIN c ON ...) ON on`: the next `len` tables, from the
/// one that holds this, join as one; LEFT makes all of them NULL when no
/// combination matches.
#[derive(Clone, Debug, PartialEq)]
pub struct JoinGroup {
    pub len: usize,
    pub left: bool,
    pub on: Option<Expr>,
}

impl Join {
    /// Every ON condition written at this table.
    pub fn ons(&self) -> impl Iterator<Item = &Expr> {
        self.on.iter().chain(self.groups.iter().filter_map(|g| g.on.as_ref()))
    }
    pub fn ons_mut(&mut self) -> impl Iterator<Item = &mut Expr> {
        self.on.iter_mut().chain(self.groups.iter_mut().filter_map(|g| g.on.as_mut()))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SelItem {
    /// Expression and its alias.
    Expr(Expr, Option<String>),
    /// `*` or `t.*`.
    Wild(Option<String>),
    /// `*` over a join with USING or NATURAL.
    Joined(Box<Joined>),
}

/// How the tables of a FROM were joined, as written: what `*` gives over
/// USING and NATURAL depends on it.
#[derive(Clone, Debug, PartialEq)]
pub enum Joined {
    Table(String),
    Pair { left: Box<Joined>, right: Box<Joined>, shared: Shared, turned: bool },
}

/// The columns two sides of a join have in common.
#[derive(Clone, Debug, PartialEq)]
pub enum Shared {
    Nothing,
    Using(Vec<String>),
    Natural,
}

impl Joined {
    pub fn pair(left: Joined, right: Joined, shared: Shared, turned: bool) -> Joined {
        Joined::Pair { left: Box::new(left), right: Box::new(right), shared, turned }
    }
    /// The tables, in written order.
    pub fn tables(&self) -> Vec<String> {
        match self {
            Joined::Table(t) => vec![t.clone()],
            Joined::Pair { left, right, .. } => left.tables().into_iter().chain(right.tables()).collect(),
        }
    }
    pub fn shares(&self) -> bool {
        matches!(self, Joined::Pair { left, right, shared, .. } if *shared != Shared::Nothing || left.shares() || right.shares())
    }
    /// (table, column) of `*`: what a join shares once and first, as the
    /// left side has it (of a RIGHT JOIN the right one), then the rest of
    /// that side, then the rest of the other. `of`: a table's columns.
    pub fn columns(&self, of: &dyn Fn(&str) -> Vec<String>) -> Vec<(String, String)> {
        let Joined::Pair { left, right, shared, turned } = self else {
            let Joined::Table(t) = self else { return Vec::new() };
            return of(t).into_iter().map(|c| (t.clone(), c)).collect();
        };
        let (mut a, mut b) = (left.columns(of), right.columns(of));
        if *turned {
            std::mem::swap(&mut a, &mut b);
        }
        let has = |l: &[(String, String)], n: &str| l.iter().any(|x| x.1.eq_ignore_ascii_case(n));
        let common = |n: &str| match shared {
            Shared::Nothing => false,
            Shared::Using(l) => l.iter().any(|x| x.eq_ignore_ascii_case(n)),
            Shared::Natural => has(&a, n) && has(&b, n),
        };
        let (first, rest): (Vec<_>, Vec<_>) = a.iter().cloned().partition(|x| common(&x.1));
        let other: Vec<_> = b.iter().filter(|x| !common(&x.1)).cloned().collect();
        first.into_iter().chain(rest).chain(other).collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Select {
    pub distinct: bool,
    pub items: Vec<SelItem>,
    pub from: Option<TableRef>,
    pub joins: Vec<Join>,
    pub filter: Option<Expr>,
    pub group_by: Vec<Expr>,
    pub having: Option<Expr>,
    /// (expression, descending)
    pub order_by: Vec<(Expr, bool)>,
    pub limit: Option<u64>,
    pub offset: u64,
    /// `UNION / EXCEPT / INTERSECT [ALL | DISTINCT]` members after this one,
    /// run left to right (INTERSECT binds tighter: the parser puts it in
    /// the member before it). A union's own ORDER BY / LIMIT wrap it as a
    /// derived table (parser).
    pub union: Vec<(SetOp, Select)>,
    /// FOR UPDATE, FOR SHARE.
    pub lock: Option<RowLock>,
    /// FOR UPDATE OF these, if named.
    pub lock_of: Vec<String>,
    /// SQL_CALC_FOUND_ROWS (of a statement's own SELECT only).
    pub calc: bool,
    /// JSON_TABLE(...), which stands in a FROM as a LATERAL query without
    /// tables (lateral.rs): each item is a column of it ([`JSON_COLUMN`]),
    /// and the first one holds the document too.
    pub table: Option<std::sync::Arc<JsonTable>>,
}

/// An item of a `Select` that is a JSON_TABLE: a function of this name (that
/// nobody can write) of the column's number, and in the first of the document.
pub const JSON_COLUMN: &str = "\0json column";

/// A path and the columns of what it finds.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonTable {
    pub path: String,
    pub columns: Vec<JsonColumn>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum JsonColumn {
    /// `plain`: a text without a character set or collation of its own, which
    /// has that of the connection.
    Own { def: Box<crate::catalog::ColDef>, plain: bool, part: JsonPart },
    /// NESTED PATH '...' COLUMNS (...).
    Nested(JsonTable),
}

#[derive(Clone, Debug, PartialEq)]
pub enum JsonPart {
    /// FOR ORDINALITY.
    Ordinality,
    /// [EXISTS] PATH '...' [... ON EMPTY] [... ON ERROR].
    Value { path: String, exists: bool, empty: JsonMissing, error: JsonMissing },
}

#[derive(Clone, Debug, PartialEq)]
pub enum JsonMissing {
    Null,
    Error,
    /// The JSON text after DEFAULT.
    Default(String),
}

impl JsonTable {
    /// Its columns as they are written, those of the nested ones in their place.
    pub fn defs(&self) -> Vec<&crate::catalog::ColDef> {
        self.columns.iter().flat_map(|c| match c {
            JsonColumn::Own { def, .. } => vec![&**def],
            JsonColumn::Nested(t) => t.defs(),
        }).collect()
    }

    /// Their types for the statement that runs on this thread.
    pub(crate) fn kinds(&self) -> Vec<crate::value::Kind> {
        self.columns.iter().flat_map(|c| match c {
            JsonColumn::Own { def, plain, .. } => {
                let mut kind = def.kind.clone();
                if let (true, crate::value::Kind::Text { mode, .. }) = (*plain, &mut kind) {
                    *mode = crate::rare::texts();
                }
                vec![kind]
            }
            JsonColumn::Nested(t) => t.kinds(),
        }).collect()
    }
}

impl Select {
    /// One that says nothing yet.
    pub fn nothing() -> Select {
        Select { distinct: false, items: Vec::new(), from: None, joins: Vec::new(), filter: None, group_by: Vec::new(), having: None, order_by: Vec::new(), limit: None, offset: 0, union: Vec::new(), lock: None, lock_of: Vec::new(), calc: false, table: None }
    }
}

/// The last GROUP BY entry of `GROUP BY ... WITH ROLLUP`: a function of
/// this name, no arguments (query.rs takes it off before grouping).
pub const ROLLUP: &str = "\u{0}rollup";

pub fn is_rollup(e: &Expr) -> bool {
    matches!(e, Expr::Func(n, a) if n == ROLLUP && a.is_empty())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SetKind {
    Union,
    Except,
    Intersect,
}

/// How a member joins what comes before it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SetOp {
    pub kind: SetKind,
    /// ALL: duplicates kept (DISTINCT, the default, removes them).
    pub all: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowLock {
    pub share: bool,
    pub nowait: bool,
    /// SKIP LOCKED.
    pub skip: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub table: TableRef,
    /// More tables (then without ORDER BY and LIMIT).
    pub joins: Vec<Join>,
    /// (table or alias, column, value)
    pub sets: Vec<(Option<String>, String, Expr)>,
    pub filter: Option<Expr>,
    pub order_by: Vec<(Expr, bool)>,
    pub limit: Option<u64>,
    pub ignore: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Delete {
    pub table: TableRef,
    /// `DELETE a, b FROM a JOIN b ...`: the tables whose rows go (database,
    /// name or alias), and the rest of the join. Empty: `table`'s.
    pub targets: Vec<(Option<String>, String)>,
    pub joins: Vec<Join>,
    pub filter: Option<Expr>,
    pub order_by: Vec<(Expr, bool)>,
    pub limit: Option<u64>,
    pub ignore: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Show {
    Databases,
    /// FROM database, LIKE pattern, FULL.
    Tables { db: Option<String>, like: Option<String>, full: bool },
    Columns { table: TableRef, full: bool },
    CreateTable(TableRef),
    CreateDatabase { name: String, if_not_exists: bool },
    /// SHOW CREATE VIEW.
    CreateView(TableRef),
    /// SHOW TRIGGERS: FROM database, LIKE pattern (of the table).
    Triggers { db: Option<String>, like: Option<String> },
    /// SHOW CREATE TRIGGER.
    CreateTrigger(String),
    /// SHOW PROCEDURE STATUS, SHOW CREATE PROCEDURE.
    Procedures { like: Option<String> },
    CreateProcedure(String),
    CreateEvent(String),
    Events { db: Option<String>, like: Option<String> },
    /// SHOW FUNCTION STATUS, SHOW CREATE FUNCTION.
    Functions { like: Option<String> },
    CreateFunction(String),
    /// What the MySQL port asks for to run a CALL (docs/20-procedures.md):
    /// SHOW PROCEDURE CODE, which a client is not answered.
    ProcedureCode(String),
    Index(TableRef),
    Variables { like: Option<String>, global: bool },
    /// SHOW [FULL] PROCESSLIST: the MySQL port answers it.
    Processlist { full: bool },
    /// EXPLAIN stmt; `refused`: a form of it that is not supported.
    Explain { stmt: Box<Stmt>, refused: Option<String> },
    /// ANALYZE | OPTIMIZE | CHECK | REPAIR TABLE t, ...
    Upkeep(Upkeep, Vec<TableRef>),
    /// SHOW WARNINGS / STATUS / ENGINES / ...: answered with an empty set.
    Other(String),
    /// Any of the above with LIKE or WHERE after it: only the rows it keeps.
    Only { show: Box<Show>, keep: Keep },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Upkeep {
    Analyze,
    Optimize,
    Check,
    Repair,
    Checksum { quick: bool },
}

impl Upkeep {
    pub fn name(self) -> &'static str {
        match self {
            Self::Analyze => "analyze",
            Self::Optimize => "optimize",
            Self::Check => "check",
            Self::Repair => "repair",
            Self::Checksum { .. } => "checksum",
        }
    }

    pub fn checksum(self) -> bool {
        matches!(self, Self::Checksum { .. })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Keep {
    /// Of the first column.
    Like(String),
    Where(Expr),
}
