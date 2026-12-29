//! The ids an INSERT makes: which one a row gets, and where the table's
//! counter stands afterwards.
//!
//! MySQL sets ids aside for a statement, as many as VALUES has rows, or 1, 2,
//! 4, ... for INSERT ... SELECT. A row that is not inserted (it updates
//! another one, or IGNORE leaves it out) gives its id back to the next row of
//! the statement, and what is left over at the end is a gap. An application
//! sees all of it in the ids of its rows, so it is the same here. (Not so
//! after a statement that failed: MySQL's counter has moved then, nadb's
//! has not.)

use crate::value::Kind;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Ids {
    /// What the next row without an id gets; 0: none was made yet.
    next: u64,
    /// Set aside: from here up to, not including, `end`.
    from: u64,
    end: u64,
    /// How often some were.
    times: u32,
    /// How many rows of the last count are still to come.
    left: u64,
}

impl Ids {
    /// An id for a row that brings none. `counter` is the table's last one,
    /// `rows` how many the statement has if it says so (VALUES). Past the
    /// column's end the first row gets the last id there is, once more (a
    /// duplicate then), and a later one of the same ids is refused.
    pub fn make(&mut self, counter: &mut u64, rows: u64, kind: &Kind) -> Result<u64, String> {
        let most = most(kind);
        if self.next == 0 || self.next >= self.end {
            let start = if self.left > 0 { self.next } else { self.next.max(counter.saturating_add(1)) };
            if self.left == 0 {
                self.left = if self.times == 0 && rows > 0 { rows } else { 1 << self.times.min(15) };
            }
            let start = start.min(most);
            (self.from, self.end) = (start, start.saturating_add(self.left));
            self.times += 1;
            *counter = (*counter).max((self.end - 1).min(most).max(start));
            self.next = start;
        }
        let id = self.next;
        if id > most || id == u64::MAX {
            return Err("Failed to read auto-increment value from storage engine".into());
        }
        self.next += 1;
        Ok(id)
    }
    /// SET insert_id: this one, and the ones after it.
    pub fn told(&mut self, id: u64) {
        (self.next, self.from, self.end) = (id.saturating_add(1), id, u64::MAX);
        self.times += 1;
    }
    /// A row came with this id.
    pub fn given(&mut self, id: u64) {
        if self.next > 0 && id >= self.next {
            self.next = id.saturating_add(1);
        }
    }
    /// A row is handed to the table, whatever becomes of it.
    pub fn tried(&mut self) {
        self.left = self.left.saturating_sub(1);
    }
    /// The row was not inserted: the next one gets its id (`made`, 0: it came
    /// with one). `before`: as it was before the row. `updates`: the
    /// statement has ON DUPLICATE KEY UPDATE; MySQL then goes on from what
    /// was set aside anew for the row, else from before it.
    pub fn back(&mut self, before: &Ids, made: u64, updates: bool) {
        self.next = if before.next > 0 && (made == 0 || !updates || before.next >= self.from) { before.next } else { made };
    }
    /// Is it one that the statement may still give to a row?
    pub fn has(&self, id: u64) -> bool {
        (self.from..self.end).contains(&id)
    }
}

fn most(kind: &Kind) -> u64 {
    match kind {
        Kind::Int { bits, unsigned } if *bits < 64 || !unsigned => (1 << (bits - u8::from(!unsigned))) - 1,
        _ => u64::MAX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_set_aside_and_given_back() {
        let (int, tiny) = (Kind::Int { bits: 32, unsigned: false }, Kind::Int { bits: 8, unsigned: false });
        // VALUES of three rows; the first updates another row.
        let (mut ids, mut counter) = (Ids::default(), 4);
        let before = ids;
        assert_eq!((ids.make(&mut counter, 3, &int), counter), (Ok(5), 7));
        ids.back(&before, 5, true);
        assert_eq!((ids.make(&mut counter, 3, &int), ids.make(&mut counter, 3, &int), counter), (Ok(5), Ok(6), 7));
        assert!(ids.has(7) && !ids.has(8));
        // INSERT ... SELECT: 1, 2, 4, ...
        let (mut ids, mut counter) = (Ids::default(), 0);
        for (id, last) in [(1, 1), (2, 3), (3, 3), (4, 7)] {
            assert_eq!((ids.make(&mut counter, 0, &int), counter), (Ok(id), last));
            ids.tried();
        }
        // After an id of a row's own.
        ids.given(20);
        assert_eq!(ids.make(&mut counter, 0, &int), Ok(21));
        // No further than the column goes.
        let (mut ids, mut counter) = (Ids::default(), 125);
        assert_eq!((ids.make(&mut counter, 9, &tiny), counter), (Ok(126), 127));
        assert!(ids.make(&mut counter, 9, &tiny).is_ok_and(|id| id == 127) && ids.make(&mut counter, 9, &tiny).is_err());
        assert_eq!(Ids::default().make(&mut counter, 1, &tiny), Ok(127));
        assert!(Ids::default().make(&mut { u64::MAX }, 1, &Kind::Int { bits: 64, unsigned: true }).is_err());
        assert_eq!(most(&Kind::Int { bits: 64, unsigned: false }), i64::MAX as u64);
    }
}
