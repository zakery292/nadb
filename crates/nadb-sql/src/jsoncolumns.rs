//! JSON_TABLE(document, path COLUMNS (...)) [AS] name, as it is read.

use super::*;
use crate::catalog::{ColDef, TableDef};
use crate::value::Kind;

fn nowhere<T>(msg: impl Into<String>) -> R<T> {
    Err(ParseError { pos: NOWHERE, msg: msg.into() })
}

impl Parser<'_> {
    pub(super) fn json_table(&mut self) -> R<TableRef> {
        self.bump();
        self.expect_sym("(")?;
        let doc = self.expr()?;
        let (mut asks, mut over) = (false, false);
        crate::query::walk(&doc, &mut |x| match x {
            Expr::Subquery(_) | Expr::Exists(_) => asks = true,
            Expr::Func(n, _) => over |= n == crate::query::window::OVER,
            _ => {}
        });
        if rows::unread(&doc) != 0 {
            return nowhere("Operand should contain 1 column(s)");
        }
        if asks {
            return nowhere("Incorrect arguments to JSON_TABLE");
        }
        if over {
            return nowhere("You cannot use the window function in JSON_TABLE's first argument");
        }
        if crate::query::has_agg(&doc) {
            return nowhere("Invalid use of group function");
        }
        self.expect_sym(",")?;
        let table = self.json_columns()?;
        self.expect_sym(")")?;
        self.eat_kw("AS");
        let name = match self.peek() {
            Tok::Quoted(_) => self.table()?,
            Tok::Word(a) if !is_clause_word(a) => self.table()?,
            _ => return nowhere("Every table function must have an alias"),
        };
        let mut items = Vec::new();
        let mut doc = Some(doc);
        for (i, c) in table.defs().into_iter().enumerate() {
            let args = std::iter::once(Expr::Lit(Lit::Num(i.to_string()))).chain(doc.take()).collect();
            items.push(SelItem::Expr(Expr::Func(JSON_COLUMN.into(), args), Some(c.name.clone())));
        }
        let sub = Select { items, table: Some(std::sync::Arc::new(table)), ..Select::nothing() };
        Ok(TableRef { db: None, name: name.clone(), alias: Some(name), sub: Some(Box::new(sub)), cols: None, shared: None, lateral: true, hints: Vec::new() })
    }

    /// `'path' COLUMNS (column, ...)`.
    fn json_columns(&mut self) -> R<JsonTable> {
        let path = self.json_path()?;
        self.expect_kw("COLUMNS")?;
        self.expect_sym("(")?;
        let mut columns = Vec::new();
        loop {
            columns.push(if self.is_kw("NESTED") && self.is_kw_at(1, "PATH") {
                self.bump();
                self.bump();
                JsonColumn::Nested(self.nested(Self::json_columns)?)
            } else {
                self.json_column()?
            });
            if !self.eat_sym(",") {
                break;
            }
        }
        self.expect_sym(")")?;
        Ok(JsonTable { path, columns })
    }

    fn json_path(&mut self) -> R<String> {
        let p = self.string()?;
        crate::jsonfn::table::check_path(&p).or_else(nowhere)?;
        Ok(p)
    }

    fn json_column(&mut self) -> R<JsonColumn> {
        if self.is_kw_at(1, "FOR") && self.is_kw_at(2, "ORDINALITY") {
            let name = self.ident()?;
            self.bump();
            self.bump();
            let def = ColDef { name, kind: Kind::Int { bits: 64, unsigned: false }, shown: crate::recast::Shown::default(), stamp: false, nullable: true, default: None, generated: None, on_update_now: false, auto_increment: false };
            return Ok(JsonColumn::Own { def: Box::new(def), plain: false, part: JsonPart::Ordinality });
        }
        let (def, plain) = self.json_type()?;
        let exists = self.eat_kw("EXISTS");
        self.expect_kw("PATH")?;
        let path = self.json_path()?;
        let (mut empty, mut error) = (None, None);
        while !exists || (self.is_kw("NULL") || self.is_kw("ERROR") || self.is_kw("DEFAULT")) {
            let what = if self.eat_kw("NULL") {
                JsonMissing::Null
            } else if self.eat_kw("ERROR") {
                JsonMissing::Error
            } else if self.eat_kw("DEFAULT") {
                if !matches!(self.peek(), Tok::Str(_)) {
                    return self.err("DEFAULT of a column of JSON_TABLE takes a text in quotes with JSON in it: DEFAULT '0', DEFAULT '\"none\"'");
                }
                JsonMissing::Default(self.string()?)
            } else {
                break;
            };
            self.expect_kw("ON")?;
            let slot = if self.eat_kw("EMPTY") {
                &mut empty
            } else {
                self.expect_kw("ERROR")?;
                &mut error
            };
            if slot.replace(what).is_some() {
                self.p -= 1;
                return self.err("ON EMPTY and ON ERROR stand once each");
            }
        }
        if exists && !matches!(def.kind, Kind::Int { .. } | Kind::Dec { .. } | Kind::Float { .. } | Kind::Text { members: None, .. }) {
            return nowhere(format!("the column '{}' of JSON_TABLE: EXISTS of this type is not supported yet, give it as INT", def.name));
        }
        let part = JsonPart::Value { path, exists, empty: empty.unwrap_or(JsonMissing::Null), error: error.unwrap_or(JsonMissing::Null) };
        Ok(JsonColumn::Own { def, plain, part })
    }

    /// A column as one of a table would be, but for what only a table has.
    fn json_type(&mut self) -> R<(Box<ColDef>, bool)> {
        let mut checks = Vec::new();
        let c = self.column(&mut checks)?;
        let plain = c.null.is_none() && c.default.is_none() && c.generated.is_none() && c.on_update.is_none() && c.comment.is_none() && c.not_yet.is_none();
        if !plain || c.auto_increment || c.inline_primary || c.inline_unique || !checks.is_empty() {
            return self.err("a column of JSON_TABLE has a type, and behind it only a character set and a collation");
        }
        let name = c.name.clone();
        let (p, d) = (c.ty.args.first().copied().unwrap_or(0), c.ty.args.get(1).copied().unwrap_or(0));
        if c.ty.base == Base::Decimal && p > 65 {
            return nowhere(format!("Too-big precision {} specified for '{}'. Maximum is 65.", p, name));
        }
        if c.ty.base == Base::Decimal && d > 30 {
            return nowhere(format!("Too big scale {} specified for column '{}'. Maximum is 30.", d, name));
        }
        if c.ty.zerofill {
            return nowhere(format!("the column '{}' of JSON_TABLE: ZEROFILL is not supported yet there", name));
        }
        crate::value::charset_pair(c.charset.as_deref(), c.collate.as_deref()).or_else(nowhere)?;
        let plain = c.charset.is_none() && c.collate.is_none() && matches!(c.ty.base, Base::Char | Base::Varchar | Base::TinyText | Base::Text | Base::MediumText | Base::LongText | Base::Enum | Base::Set);
        let mut ct = CreateTable::empty("json_table".into());
        ct.columns.push(c);
        let mut made = TableDef::new(&ct, 0, "json_table").or_else(nowhere)?;
        let mut def = made.columns.swap_remove(0);
        // (A TIMESTAMP is what it says, as MySQL's: it is not stored.)
        def.stamp = false;
        Ok((Box::new(def), plain))
    }
}
