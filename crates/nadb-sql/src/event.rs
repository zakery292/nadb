//! Reading CREATE EVENT and ALTER EVENT (docs/22-events.md). The body is read
//! as a procedure's: what a procedure may not do, an event may not.

use super::procedure::CreateProcedure;
use super::trigger::told;
use super::{Parser, R};
use crate::ast::Expr;

/// ON SCHEDULE, as written: the values are worked out once, when it is made.
#[derive(Clone, Debug, PartialEq)]
pub enum When {
    At(Expr),
    Every { n: Expr, unit: String, starts: Option<Expr>, ends: Option<Expr> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Enabled,
    Disabled,
    /// DISABLE ON REPLICA.
    OnReplica,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EventStmt {
    /// ALTER: what is None stays as it is.
    pub alter: bool,
    /// As written: with its database, if that is.
    pub name: String,
    pub if_not_exists: bool,
    /// As `CreateView::definer`.
    pub definer: Option<Option<String>>,
    pub when: Option<When>,
    /// ON COMPLETION PRESERVE.
    pub preserve: Option<bool>,
    pub rename: Option<String>,
    pub status: Option<Status>,
    pub comment: Option<String>,
    pub body: Option<Box<CreateProcedure>>,
}

const UNITS: [&str; 15] = ["SECOND", "MINUTE", "HOUR", "DAY", "WEEK", "MONTH", "QUARTER", "YEAR", "YEAR_MONTH", "MINUTE_SECOND", "HOUR_SECOND", "HOUR_MINUTE", "DAY_SECOND", "DAY_MINUTE", "DAY_HOUR"];

impl Parser<'_> {
    #[cold]
    #[inline(never)]
    pub(super) fn event(&mut self) -> R<EventStmt> {
        let alter = self.eat_kw("ALTER");
        if !alter {
            self.expect_kw("CREATE")?;
        }
        let mut definer = None;
        if self.eat_kw("DEFINER") {
            self.expect_sym("=")?;
            definer = Some(self.definer()?);
        }
        self.expect_kw("EVENT")?;
        let if_not_exists = !alter && self.eat_kw("IF");
        if if_not_exists {
            self.expect_kw("NOT")?;
            self.expect_kw("EXISTS")?;
        }
        let name = self.event_name()?;
        let mut e = EventStmt { alter, name, if_not_exists, definer, when: None, preserve: None, rename: None, status: None, comment: None, body: None };
        let first = self.p;
        if self.is_kw("ON") && self.is_kw_at(1, "SCHEDULE") {
            self.bump();
            self.bump();
            e.when = Some(self.schedule()?);
        } else if !alter {
            return self.err("expected ON SCHEDULE");
        }
        if self.is_kw("ON") && self.is_kw_at(1, "COMPLETION") {
            self.bump();
            self.bump();
            e.preserve = Some(!self.eat_kw("NOT"));
            self.expect_kw("PRESERVE")?;
        }
        if alter && self.eat_kw("RENAME") {
            self.expect_kw("TO")?;
            e.rename = Some(self.event_name()?);
        }
        if self.eat_kw("ENABLE") {
            e.status = Some(Status::Enabled);
        } else if self.eat_kw("DISABLE") {
            e.status = Some(Status::Disabled);
            if self.eat_kw("ON") {
                if !self.eat_kw("SLAVE") {
                    self.expect_kw("REPLICA")?;
                }
                e.status = Some(Status::OnReplica);
            }
        }
        if self.eat_kw("COMMENT") {
            e.comment = Some(self.string()?);
        }
        if self.eat_kw("DO") {
            let own = e.name.split_once('.').map(|(d, _)| d.to_string());
            let outer = own.map(|d| self.db.replace(d));
            let body = self.routine_body(&e.name);
            if let Some(outer) = outer {
                self.db = outer;
            }
            e.body = Some(Box::new(body?));
        } else if !alter {
            return self.err("expected DO");
        }
        if self.p == first {
            return self.err("expected what to alter");
        }
        Ok(e)
    }

    fn event_name(&mut self) -> R<String> {
        let name = self.table_name()?;
        let short = name.rsplit('.').next().unwrap_or(&name);
        if short.chars().count() > 64 {
            return told(format!("Identifier name '{}' is too long", short));
        }
        Ok(name)
    }

    fn schedule(&mut self) -> R<When> {
        if self.eat_kw("AT") {
            return Ok(When::At(self.expr()?));
        }
        self.expect_kw("EVERY")?;
        let n = self.expr()?;
        let unit = self.ident()?.to_ascii_uppercase();
        if unit.ends_with("MICROSECOND") {
            return told("This version of nadb doesn't yet support 'MICROSECOND'");
        }
        if !UNITS.contains(&unit.as_str()) {
            return self.err("expected a unit of time");
        }
        let starts = if self.eat_kw("STARTS") { Some(self.expr()?) } else { None };
        let ends = if self.eat_kw("ENDS") { Some(self.expr()?) } else { None };
        Ok(When::Every { n, unit, starts, ends })
    }
}
