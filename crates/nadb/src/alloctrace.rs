//! Dev tool (feature alloc-trace): print a backtrace for every allocation
//! of 4 MiB or more, to find where large values are copied.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

pub struct Trace;

thread_local! {
    static IN: Cell<bool> = const { Cell::new(false) };
}

fn report(size: usize) {
    if size < 4 << 20 {
        return;
    }
    let _ = IN.try_with(|g| {
        if g.get() {
            return;
        }
        g.set(true);
        let bt = std::backtrace::Backtrace::force_capture().to_string();
        let frames: Vec<&str> = bt.lines().filter(|l| l.contains("nadb")).take(14).collect();
        eprintln!("ALLOC {} MiB on {:?}\n{}", size >> 20, std::thread::current().name().unwrap_or("?"), frames.join("\n"));
        g.set(false);
    });
}

unsafe impl GlobalAlloc for Trace {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        report(l.size());
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        report(n);
        unsafe { System.realloc(p, l, n) }
    }
}
