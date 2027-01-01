//! A statement from this node's MySQL port to this node, when it is the
//! Peacekeeper: handed to the loop as it is, not over a connection to our
//! own client port. That cost two more threads and their switches for each
//! statement, a third of all the CPU that short ones used.

use crate::server::{Asked, Asker, Home, NOT_LEADER};
use crate::tls::Stream;
use std::sync::OnceLock;
use std::time::Duration;

/// This node: its client address, as the others know it.
pub static HOME: OnceLock<(String, Home)> = OnceLock::new();

pub struct Direct {
    pub stream: Option<crate::stream::Input>,
    asker: Asker,
    /// A statement was given up on: it may still run.
    left: bool,
}

/// How often a connection that waits for an answer looks at its client.
const LOOK: Duration = Duration::from_secs(1);

impl Direct {
    /// Some if `addr` is this node.
    pub fn to(addr: &str) -> Option<Direct> {
        let (_, home) = HOME.get().filter(|h| h.0 == addr)?;
        Some(Direct { stream: None, asker: Asker::new(home.clone()), left: false })
    }

    /// Are the named locks of this connection gone?
    pub fn lost(&self) -> bool {
        self.asker.lost()
    }

    /// The same, from another thread.
    pub fn lost_check(&self) -> Box<dyn Fn() -> bool + Send> {
        self.asker.lost_check()
    }

    /// A line of the client port and the text that goes with it (`given`: the
    /// text's statement, if it was parsed already), answered.
    pub fn ask(&mut self, line: &str, text: &str, given: Option<nadb_sql::ast::Stmt>, client: Option<&Stream>) -> std::io::Result<String> {
        let (reply, answer) = crate::answer::local_channel();
        let stop = nadb_store::cpu::Stop::default();
        let (ev, wait) = match self.asker.ask(line, &mut |_| Some(text.to_string()), given, &reply, &stop) {
            Asked::This(ev, wait) => (ev, wait),
            Asked::Ended => return Ok(NOT_LEADER.into()),
            Asked::Else | Asked::Broken => return Err(std::io::Error::other("not a request")),
        };
        drop(reply);
        self.asker.runs(&stop);
        if ev.and_then(|ev| self.asker.own(ev)).is_some_and(|ev| !self.asker.give(ev)) {
            return Err(std::io::Error::other("the node is closing"));
        }
        let mut a = loop {
            let Some(mut a) = wait.receive(&answer, &stop, LOOK, || {
                (!client.is_some_and(|c| c.gone())).then(|| self.asker.term())
            }) else {
                self.left = true;
                return Err(std::io::Error::other("the client is gone"));
            };
            // A short read, which this thread does itself (quick.rs). What it
            // does not get done is in the line then, and waited for.
            let Some(run) = a.run.take() else { break a };
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
        };
        self.stream = a.stream.take();
        Ok(a.into_string())
    }
}

impl Drop for Direct {
    fn drop(&mut self) {
        if self.left {
            self.asker.stop();
        }
    }
}
