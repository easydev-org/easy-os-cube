//! Monotonic time and sleep through coreland's `timer` service (`IF_TIMER`).
//!
//! The old `easyrt::clock_ns()` / `easyrt::sleep()` extension calls are gone.
//! `cube_rs` obtains the granted timer endpoint at startup and uses the typed
//! `easy_svc::timer::TimerClient`; when the timer was not granted (host unit
//! tests) time reads 0 and sleep is a plain yield.

use easy_svc::timer::TimerClient;
use easyrt as e;
use easyrt::safe::Endpoint;

static mut TIMER_EP: u64 = 0;

pub fn init(ep: u64) {
    unsafe { TIMER_EP = ep; }
}

fn client() -> Option<TimerClient> {
    let ep = unsafe { TIMER_EP };
    if ep == 0 { return None; }
    Endpoint::borrow_slot(ep).ok().map(TimerClient::new)
}

/// Monotonic time in nanoseconds (0 when no timer service was granted).
pub fn now_ns() -> u64 {
    client().and_then(|t| t.now_ns().ok()).unwrap_or(0)
}

/// Sleep `ms` milliseconds via the timer service (busy-yield fallback).
pub fn sleep_ms(ms: u32) {
    if let Some(t) = client() {
        if t.sleep_ms(ms).is_ok() { return; }
    }
    let start = now_ns();
    let target = start.saturating_add(ms as u64 * 1_000_000);
    let mut spins = 0u64;
    loop {
        if now_ns() >= target && start != 0 { return; }
        easyrt::safe::yield_now();
        spins += 1;
        if start == 0 || spins > 1_000_000 { return; }
    }
}

pub fn yield_now() { easyrt::safe::yield_now(); }

/// Read a NUL-terminated string from the start of `b`.
pub fn cstr(b: &[u8]) -> &[u8] {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    &b[..n]
}
