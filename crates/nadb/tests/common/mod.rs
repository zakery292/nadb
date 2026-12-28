//! For tests that start nodes.

use std::net::TcpListener;
use std::sync::atomic::{AtomicU16, Ordering};

/// `n` free ports of this machine in a row. Below 32768: above, the kernel
/// gives them to outgoing connections, and one that was free a moment ago is
/// taken when the node wants it.
pub fn ports(n: u16) -> Vec<u16> {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    // (Each run and each test somewhere else.)
    let first = std::process::id() as u16 % 500 * 20;
    for _ in 0..500 {
        let at = 20_000 + (first + NEXT.fetch_add(20, Ordering::Relaxed)) % 10_000;
        if (at..at + n).all(|p| TcpListener::bind(("127.0.0.1", p)).is_ok()) {
            return (at..at + n).collect();
        }
    }
    panic!("no {} free ports in a row", n)
}
