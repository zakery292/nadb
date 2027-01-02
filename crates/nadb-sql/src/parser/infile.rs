//! Parse the file request separately from executable SQL. Only the connection
//! handling the original text packet can turn it into a request for bytes.
use super::{Parser, R, Tok};

#[derive(Debug)]
pub struct Infile {
    /// LOCAL: of the client's machine.
    pub local: bool,
    pub path: String,
    pub ignore: bool,
    pub replace: bool,
    pub table: String,
    pub charset: String,
    pub field: Vec<u8>,
    pub enclosure: Option<u8>,
    pub escape: Option<u8>,
    pub prefix: Vec<u8>,
    pub line: Vec<u8>,
    pub skip: u64,
    pub columns: Vec<String>,
    pub set: Vec<(String, String)>,
}

impl Parser<'_> {
    fn file_byte(&mut self) -> R<Option<u8>> {
        match self.string()?.as_bytes() {
            [] => Ok(None),
            [b] => Ok(Some(*b)),
            _ => self.err("Field separator argument is not what is expected"),
        }
    }

    /// It only reads the statement: no file is opened here.
    pub fn infile(mut self) -> R<Infile> {
        self.expect_kw("LOAD")?;
        self.expect_kw("DATA")?;
        if !self.eat_kw("LOW_PRIORITY") {
            self.eat_kw("CONCURRENT");
        }
        let local = self.eat_kw("LOCAL");
        self.expect_kw("INFILE")?;
        let path = self.string()?;
        if path.is_empty() && local || path.contains('\0') {
            return self.err("expected a file name without a zero byte");
        }
        let replace = self.eat_kw("REPLACE");
        let ignore = !replace && self.eat_kw("IGNORE");
        self.expect_kw("INTO")?;
        self.expect_kw("TABLE")?;
        let table = self.table_name()?;
        let charset = if self.eat_kw("CHARACTER") {
            self.expect_kw("SET")?;
            let cs = if matches!(self.peek(), Tok::Str(_)) { self.string()? } else { self.ident()? };
            cs.to_ascii_lowercase()
        } else {
            "utf8mb4".into()
        };
        let mut f = Infile {
            local, path, ignore, replace, table, charset,
            field: vec![b'\t'], enclosure: None, escape: Some(b'\\'),
            prefix: Vec::new(), line: vec![b'\n'], skip: 0,
            columns: Vec::new(), set: Vec::new(),
        };
        if self.eat_kw("FIELDS") || self.eat_kw("COLUMNS") {
            let start = self.p;
            loop {
                if self.eat_kw("TERMINATED") {
                    self.expect_kw("BY")?;
                    f.field = self.string()?.into_bytes();
                } else if self.eat_kw("ESCAPED") {
                    self.expect_kw("BY")?;
                    f.escape = self.file_byte()?;
                } else if self.is_kw("ENCLOSED") || self.eat_kw("OPTIONALLY") {
                    self.expect_kw("ENCLOSED")?;
                    self.expect_kw("BY")?;
                    f.enclosure = self.file_byte()?;
                } else {
                    break;
                }
            }
            if start == self.p {
                return self.err("expected a FIELDS option");
            }
        }
        if self.eat_kw("LINES") {
            let start = self.p;
            loop {
                if self.eat_kw("STARTING") {
                    self.expect_kw("BY")?;
                    f.prefix = self.string()?.into_bytes();
                } else if self.eat_kw("TERMINATED") {
                    self.expect_kw("BY")?;
                    f.line = self.string()?.into_bytes();
                } else {
                    break;
                }
            }
            if start == self.p {
                return self.err("expected a LINES option");
            }
        }
        if self.eat_kw("IGNORE") {
            f.skip = match self.bump() {
                Tok::Num(n) => n.parse().or_else(|_| self.err("expected a line count"))?,
                _ => return self.err("expected a line count"),
            };
            if !self.eat_kw("ROWS") {
                self.expect_kw("LINES")?;
            }
        }
        if self.eat_sym("(") && !self.eat_sym(")") {
            loop {
                let name = self.ident()?;
                if name.starts_with("@@") || name == "@" {
                    return self.err("expected a column or user variable");
                }
                f.columns.push(name);
                if !self.eat_sym(",") {
                    break;
                }
            }
            self.expect_sym(")")?;
        }
        if self.eat_kw("SET") {
            loop {
                let name = self.ident()?;
                self.expect_sym("=")?;
                let start = self.pos();
                self.expr()?;
                f.set.push((name, self.src[start..self.toks[self.p - 1].end].to_string()));
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        self.eat_sym(";");
        if !matches!(self.peek(), Tok::End) {
            return self.err("unexpected text after LOAD DATA");
        }
        Ok(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infile_requires_one_local_statement_and_a_literal_name() {
        let read = |sql: &str| Parser::new(sql)?.infile();
        let f = read("LOAD DATA INFILE 'server' INTO TABLE t").unwrap();
        assert!(!f.local && !f.ignore && !f.replace);
        assert!(read("LOAD DATA INFILE 'server' IGNORE INTO TABLE t").unwrap().ignore);
        for sql in [
            "LOAD DATA LOCAL INFILE @path INTO TABLE t",
            "LOAD DATA LOCAL INFILE CONCAT('f', 'ile') INTO TABLE t",
            "LOAD DATA LOCAL INFILE 'x\\0y' INTO TABLE t",
            "LOAD DATA LOCAL INFILE 'file' INTO TABLE t; SELECT 1",
            "LOAD DATA LOCAL INFILE 'file' INTO TABLE t FIELDS ESCAPED BY 'xy'",
            "LOAD DATA LOCAL INFILE 'file' INTO TABLE t SET a=",
        ] {
            assert!(read(sql).is_err(), "{}", sql);
        }
        let f = read("/* client */ LOAD DATA LOCAL INFILE 'a''b' IGNORE INTO TABLE db.t COLUMNS TERMINATED BY '||' IGNORE 3 ROWS (a,@b) SET c=UPPER(@b)").unwrap();
        assert_eq!(f.path, "a'b");
        assert_eq!(f.table, "db.t");
        assert_eq!(f.field, b"||");
        assert_eq!(f.skip, 3);
        assert_eq!(f.columns, ["a", "@b"]);
        assert_eq!(f.set, [("c".into(), "UPPER(@b)".into())]);
    }
}
