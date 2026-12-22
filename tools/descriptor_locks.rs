//! Standalone mapping benchmark. From the repository root run
//! `rustc --edition 2024 -O tools/descriptor_locks.rs -o descriptor_locks.exe`
//! and run the executable to print CSV. No GPU or game files are needed.
//!
//! Patterns 0 through 4 exercise sequential, random, colliding strides,
//! shared slots and mixed access. Compare median elapsed_ms and failed
//! try-lock counts across modes within each pattern. This measures CPU
//! lock contention only. Two warm-up rounds are excluded from the CSV.
// Compare the actual Velo 64-stripe map with 1024/16384 descriptor caps.
// Descriptor lock contention benchmark.
#[allow(dead_code)]
#[path = "../crates/velo-gpu/src/descriptor/host/stripes.rs"]
mod plan;
use std::thread;
use std::{
    hint::black_box,
    sync::{
        Barrier, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};
const T: usize = 8;
const N: usize = 65536;
const S: usize = 1 << 20;
fn key(pattern: usize, number: usize, this_number: usize) -> usize {
    let z = (this_number as u32)
        .wrapping_mul(0x7feb352d)
        .wrapping_add((number as u32).wrapping_mul(0x846ca68b));
    let r = ((z ^ (z >> 16)).wrapping_mul(0x45d9f3b) >> 12) as usize;
    match pattern {
        0 => number * 65536 + (this_number & 1023),
        1 => r,
        2 => number * 65536 + ((this_number & 31) * 8 + number * 64) % 512,
        3 => this_number & 7,
        4 => {
            if this_number % 5 == 0 {
                r
            } else {
                number * 65536 + ((this_number / 64) * 2048 + this_number % 64) % (65536)
            }
        }
        _ => unreachable!(),
    }
}
fn run(chosen_mode: usize, pattern: usize) -> (f64, u64) {
    let mapping = plan::Stripes::new(S, chosen_mode as u8);
    let pitch = 64 / size_of::<Mutex<()>>();
    let locks: Vec<_> = (0..mapping.len() * pitch).map(|_| Mutex::new(())).collect();
    let keys: Vec<_> = (0..S).map(|_| AtomicU64::new(0)).collect();
    let prepared = Barrier::new(T + 1);
    let begin = Barrier::new(T + 1);
    let finish = Barrier::new(T + 1);
    let (millis, collisions) = thread::scope(|scope| {
        let mut hs = vec![];
        for index in 0..T {
            let sequence: Vec<_> = (0..N).map(|this_index| key(pattern, index, this_index)).collect();
            let mapping = &mapping;
            let prepared = &prepared;
            let (begin, finish, locks, keys) = (&begin, &finish, &locks, &keys);
            hs.push(scope.spawn(move || {
                let mut misses = 0u64;
                prepared.wait();
                begin.wait();
                for item in sequence.iter().copied() {
                    let ix = mapping.at(item as u32);
                    let this_lock = &locks[ix * pitch];
                    let _guard = match this_lock.try_lock() {
                        Ok(g) => g,
                        Err(_) => {
                            misses += 1;
                            this_lock.lock().unwrap()
                        }
                    };
                    let previous = keys[item].load(Ordering::Acquire);
                    let mut x = item as u64;
                    for _ in 0..16 {
                        x = x.wrapping_mul(0x2545f4914f6cdd1d).rotate_left(17);
                    }
                    black_box(x);
                    keys[item].store(previous + 1, Ordering::Release);
                }
                finish.wait();
                misses
            }));
        }
        prepared.wait();
        let current_time = Instant::now();
        begin.wait();
        finish.wait();
        let millis = current_time.elapsed().as_secs_f64() * 1000.;
        (millis, hs.into_iter().map(|item| item.join().unwrap()).sum::<u64>())
    });
    assert_eq!(
        keys.iter().map(|this_key| this_key.load(Ordering::Relaxed)).sum::<u64>(),
        (N * T) as u64
    );
    (millis, collisions)
}
fn main() {
    println!("round,pattern,mode,elapsed_ms,contended,ops");
    for rep in 0..14 {
        for index in 0..5 {
            let p = (index + rep) % 5;
            let order = [
                [0, 1, 2],
                [2, 1, 0],
                [1, 2, 0],
                [0, 2, 1],
                [2, 0, 1],
                [1, 0, 2],
            ][rep % 6];
            for item in order {
                let (millis, n) = run(item, p);
                if rep >= 2 {
                    println!("{},{},{},{:.6},{},{}", rep, p, item, millis, n, N * T);
                }
            }
        }
    }
}
