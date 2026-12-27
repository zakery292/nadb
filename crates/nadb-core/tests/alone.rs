//! A group of one node comes back after a restart: it has no peer to ask
//! what it may have forgotten.

use nadb_core::*;

#[test]
fn a_lone_node_leads_again_after_a_restart() {
    let mut n = Node::restore(0, vec![(0, NodeKind::Data)], Config::default(), 0, 7, HardState::default(), (0, 0), Vec::new());
    assert!(n.is_recovering());
    let mut now = 0;
    while n.role() != Role::Leader && now < 5_000_000 {
        now += 1_000;
        n.step(now, Input::Tick);
    }
    assert_eq!(n.role(), Role::Leader);
    assert!(!n.is_recovering());
}
