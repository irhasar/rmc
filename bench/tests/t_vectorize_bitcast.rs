//! `f32::to_bits` kernel: the loads are `f32` lanes while the op and the store
//! are `u32` lanes, so the vector body has to bitcast. The loop also carries a
//! live `f32` accumulator (`s`) as a loop-invariant extra block parameter, which
//! is what rakit's block-parameter threading produces whenever a local is live
//! across the loop. Both used to keep the loop scalar.
fn ck(v: &[u32]) -> u64 {
    let mut h = 1469598103934665603u64;
    for &x in v {
        h = (h ^ x as u64).wrapping_mul(1099511628211);
    }
    h
}

fn run(n: usize) -> (u64, u32) {
    let a: Vec<f32> = (0..n).map(|i| i as f32 * 0.5).collect();
    let b: Vec<f32> = (0..n).map(|i| (i as f32).sqrt()).collect();
    let mut s = 0f32;
    for i in 0..n {
        s += a[i] * b[i];
    }
    let mut c = vec![0u32; n];
    for i in 0..n {
        c[i] = (a[i].to_bits() ^ b[i].to_bits()).wrapping_mul(2654435761);
    }
    (ck(&c), s.to_bits())
}

fn main() {
    for &n in &[1000usize, 999, 5, 2, 1, 0] {
        let (h, s) = run(n);
        println!("n={} bits={} s={}", n, h, s);
    }
}
