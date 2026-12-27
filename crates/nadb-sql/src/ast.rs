//! Syntax tree for the MySQL subset nadb accepts (doc 08 §6).
//! Attributes are kept as written so `SHOW CREATE TABLE` round-trips.

#[derive(Clone, Debug, PartialEq)]
pub enum Lit {
    Null,
    Bool(bool),
    /// Number exactly as written.
    Num(String),
    Str(String),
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
    pub enforced: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum OptVal {
    Word(String),
    Str(String),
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
}

impl CreateTable {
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
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    CreateTable(CreateTable),
    Insert(Insert),
    DropTable { names: Vec<String>, if_exists: bool },
    Select(Select),
    Update(Update),
    Delete(Delete),
    Show(Show),
    /// BEGIN / START TRANSACTION.
    Begin,
    Commit,
    Rollback,
    Use(String),
    /// A statement nadb reads but does not act on yet (SET, LOCK TABLES, ...):
    /// its first word, upper case.
    Other(String),
}

/// A table named in a query: optional database, name, optional alias.
#[derive(Clone, Debug, PartialEq)]
pub struct TableRef {
    pub db: Option<String>,
    pub name: String,
    pub alias: Option<String>,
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
}

#[derive(Clone, Debug, PartialEq)]
pub enum SelItem {
    /// Expression and its alias.
    Expr(Expr, Option<String>),
    /// `*` or `t.*`.
    Wild(Option<String>),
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
}

#[derive(Clone, Debug, PartialEq)]
pub struct Update {
    pub table: TableRef,
    pub sets: Vec<(String, Expr)>,
    pub filter: Option<Expr>,
    pub order_by: Vec<(Expr, bool)>,
    pub limit: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Delete {
    pub table: TableRef,
    pub filter: Option<Expr>,
    pub order_by: Vec<(Expr, bool)>,
    pub limit: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Show {
    Databases,
    /// FROM database, LIKE pattern, FULL.
    Tables { db: Option<String>, like: Option<String>, full: bool },
    Columns { table: TableRef, full: bool },
    CreateTable(TableRef),
    Index(TableRef),
    Variables { like: Option<String> },
    /// SHOW WARNINGS / STATUS / ENGINES / ...: answered with an empty set.
    Other(String),
}
