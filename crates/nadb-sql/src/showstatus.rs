//! `SHOW TABLE STATUS`: a query on `information_schema.TABLES`, so the two
//! never differ.

use crate::ast::{Select, Stmt};
use crate::parser::ParseError;

pub struct TableStatus {
    pub db: Option<String>,
    pub like: Option<String>,
    /// The WHERE, as written: over the columns as they are titled here.
    pub cond: Option<String>,
    /// Which tables the account may know of, as a condition on
    /// TABLE_SCHEMA and TABLE_NAME (None: all).
    pub visible: Option<String>,
}

/// The title of each column, and the column of `TABLES` it is.
const COLUMNS: [(&str, &str); 18] = [
    ("Name", "TABLE_NAME COLLATE utf8mb4_bin"), ("Engine", "ENGINE"), ("Version", "VERSION"), ("Row_format", "ROW_FORMAT"), ("Rows", "TABLE_ROWS"), ("Avg_row_length", "AVG_ROW_LENGTH"),
    ("Data_length", "DATA_LENGTH"), ("Max_data_length", "MAX_DATA_LENGTH"), ("Index_length", "INDEX_LENGTH"), ("Data_free", "DATA_FREE"), ("Auto_increment", "AUTO_INCREMENT"), ("Create_time", "CREATE_TIME"),
    ("Update_time", "UPDATE_TIME"), ("Check_time", "CHECK_TIME"), ("Collation", "TABLE_COLLATION"), ("Checksum", "CHECKSUM"), ("Create_options", "CREATE_OPTIONS"), ("Comment", "TABLE_COMMENT"),
];

/// A string literal.
fn lit(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "''"))
}

impl TableStatus {
    /// Read `sql`, if that is what it is.
    pub fn of(sql: &str) -> Option<TableStatus> {
        crate::Parser::new(sql).ok()?.table_status_only()
    }

    pub fn sql(&self) -> String {
        let cols: Vec<String> = COLUMNS.iter().map(|(t, c)| format!("{} AS `{}`", c, t)).collect();
        let mut q = format!("SELECT * FROM (SELECT {} FROM information_schema.TABLES WHERE TABLE_SCHEMA = {}", cols.join(", "), self.db.as_ref().map_or("DATABASE()".into(), |d| lit(d)));
        if let Some(v) = &self.visible {
            q += &format!(" AND ({})", v);
        }
        q += ") AS `TABLES`";
        if let Some(l) = &self.like {
            q += &format!(" WHERE Name LIKE {}", lit(l));
        }
        if let Some(c) = &self.cond {
            q += &format!(" WHERE ({})", c);
        }
        q + " ORDER BY Name"
    }

    pub fn select(&self) -> Result<Select, ParseError> {
        match crate::parse_script(&self.sql())?.pop().map(|p| p.stmt) {
            Some(Stmt::Select(s)) => Ok(s),
            _ => Err(ParseError { pos: 0, msg: "SHOW TABLE STATUS: not a condition".into() }),
        }
    }
}
