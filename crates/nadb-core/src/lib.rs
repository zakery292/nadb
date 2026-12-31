//! nadb-core: the replication state machine of nadb.
//!
//! Sans-IO by design (docs/00-testing-charter.md, rule zero): the node is driven
//! by `step(now, input)` and answers with `Output`s. The same code runs under
//! the deterministic simulator (`nadb-sim`) and, later, the real server.

pub mod node;
pub mod rng;
pub mod types;

pub use node::{still_recovers, Elections, Node, Proven, ReadProof, Role, READS_LED};
pub use rng::SmallRng;
pub use types::*;
