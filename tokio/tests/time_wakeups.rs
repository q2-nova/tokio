#![warn(rust_2018_idioms)]
#![cfg(all(feature = "full", target_os = "linux", not(miri)))]

//! The time driver wakes the runtime thread once per timer expiry.
//!
//! A thread that sleeps in `epoll_wait` and is woken makes one voluntary
//! context switch (`/proc/thread-self/status`). Each case allows two
//! switches beyond one per expiry: the first park and a wake racing the end.
//! A driver that sleeps until the start of the next occupied wheel slot
//! instead of the earliest deadline in it wakes about twice per expiry for
//! timers more than 64 ms away and fails every case.
//!
//! This file holds a single test so no other test thread shares the process.

use std::future::Future;
use std::time::Duration;
use tokio::time::{interval, sleep, timeout};

fn voluntary_switches() -> u64 {
    let status = std::fs::read_to_string("/proc/thread-self/status").unwrap();
    status
        .lines()
        .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// Expiries and the runtime thread's wakeups while `work` runs.
fn wakeups<F: Future<Output = u64>>(work: impl FnOnce() -> F) -> (u64, u64) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    // Start the driver before counting.
    rt.block_on(async { sleep(Duration::from_millis(5)).await });
    let before = voluntary_switches();
    let expiries = rt.block_on(work());
    (expiries, voluntary_switches() - before)
}

#[test]
fn timers_wake_the_thread_once_per_expiry() {
    let mut cases: Vec<(&str, (u64, u64))> = Vec::new();
    cases.push((
        "sleep 250 ms",
        wakeups(|| async {
            for _ in 0..6 {
                sleep(Duration::from_millis(250)).await;
            }
            6
        }),
    ));
    cases.push((
        "sleep 1 s",
        wakeups(|| async {
            for _ in 0..4 {
                sleep(Duration::from_secs(1)).await;
            }
            4
        }),
    ));
    cases.push((
        "interval 250 ms",
        wakeups(|| async {
            let mut ticks = interval(Duration::from_millis(250));
            ticks.tick().await;
            for _ in 0..6 {
                ticks.tick().await;
            }
            6
        }),
    ));
    cases.push((
        "eight timers",
        wakeups(|| async {
            let mut tasks = Vec::new();
            for i in 0..8u64 {
                tasks.push(tokio::spawn(async move {
                    sleep(Duration::from_millis(60 * i + 1)).await;
                    for _ in 0..3 {
                        sleep(Duration::from_millis(500)).await;
                    }
                    4u64
                }));
            }
            let mut expiries = 0;
            for task in tasks {
                expiries += task.await.unwrap();
            }
            expiries
        }),
    ));
    // Each round drops an armed 300 ms timer when the 100 ms one fires;
    // then 1,000 timeouts are armed and dropped without waiting.
    cases.push((
        "cancelled",
        wakeups(|| async {
            for _ in 0..10 {
                tokio::select! {
                    _ = sleep(Duration::from_millis(100)) => {}
                    _ = sleep(Duration::from_millis(300)) => unreachable!(),
                }
            }
            for _ in 0..1000 {
                let _ = timeout(Duration::from_secs(5), tokio::task::yield_now()).await;
            }
            10
        }),
    ));

    let failed: Vec<String> = cases
        .iter()
        .filter(|(_, (expiries, wakeups))| *expiries == 0 || *wakeups > expiries + 2)
        .map(|(name, (expiries, wakeups))| format!("{name}: {wakeups} wakeups for {expiries} expiries"))
        .collect();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
