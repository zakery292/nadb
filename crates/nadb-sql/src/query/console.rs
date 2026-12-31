//! Restrictions on a read from the SQL page. Check syntax after parsing,
//! including expressions which the planner could decide never to evaluate.

use super::*;

const ONLY_READS: &str = "Run one SELECT, SHOW, EXPLAIN SELECT or DESCRIBE without locks or waits.";

fn allowed_expr(e: &Expr) -> bool {
    let mut allowed = true;
    walk(e, &mut |x| {
        if let Expr::Func(name, _) = x {
            allowed &= !matches!(name.to_ascii_lowercase().as_str(),
                "sleep" | "benchmark" | "get_lock" | "release_lock" | "release_all_locks" | "is_free_lock" | "is_used_lock");
        }
    });
    allowed
}

fn allowed_select(sel: &Select) -> bool {
    let mut allowed = true;
    each_select_in(sel, &mut |s| {
        allowed &= s.lock.is_none() && select_exprs(s).into_iter().all(allowed_expr);
    });
    allowed
}

fn allowed_show(sh: &Show) -> bool {
    match sh {
        Show::Only { show, keep } => allowed_show(show) && match keep {
            Keep::Like(_) => true,
            Keep::Where(e) => allowed_expr(e) && !has_subquery(e),
        },
        Show::Explain { stmt, refused: None } => matches!(&**stmt, Stmt::Select(q) if allowed_select(q)),
        Show::Databases | Show::Tables { .. } | Show::Columns { .. } | Show::CreateTable(_)
        | Show::CreateDatabase { .. } | Show::CreateView(_) | Show::Triggers { .. }
        | Show::CreateTrigger(_) | Show::Index(_) | Show::Variables { .. } => true,
        // Maintenance statements are also parsed as Show. Process lists
        // belong to the MySQL connection, not to this new transaction.
        _ => false,
    }
}

pub fn check(stmt: &Stmt) -> Result<(), String> {
    match stmt {
        Stmt::Select(q) if allowed_select(q) => Ok(()),
        Stmt::Show(sh) if allowed_show(sh) => Ok(()),
        _ => Err(ONLY_READS.into()),
    }
}

/// Called on the query thread under the same catalog and permissions as
/// the SELECT, including for views used indirectly.
pub fn check_views(stmt: &Stmt, cat: &Catalog, s: &Session) -> Result<(), String> {
    let inner = match stmt {
        Stmt::Show(Show::Explain { stmt, .. }) => &**stmt,
        _ => stmt,
    };
    for name in explain::views_used(inner, cat, s) {
        if let Some(v) = crate::views::view_of(cat, &name) {
            if !allowed_select(&v.select) {
                return Err(ONLY_READS.into());
            }
        }
    }
    Ok(())
}

thread_local! {
    pub(super) static BUFFER_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}

/// Limit buffered results while they are being built. The caller also
/// limits the wire representation (escaping and field names included).
pub struct BufferLimit(usize);

pub fn limit_buffers(bytes: usize) -> BufferLimit {
    BufferLimit(BUFFER_LIMIT.replace(bytes))
}

impl Drop for BufferLimit {
    fn drop(&mut self) {
        BUFFER_LIMIT.set(self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_limit_follows_the_result_but_not_the_next_query() {
        let charge = {
            let _limit = limit_buffers(1024);
            Charge::default()
        };
        charge.add(1000).unwrap();
        assert!(charge.add(25).is_err());
        charge.add(24).unwrap();
        Charge::default().add(1025).unwrap();
    }
}
