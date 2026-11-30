//! Dropping a `Vec<f32>`, a `String` or an array of `Vec`s. rustc's drop
//! elaboration turns each slice drop into a per-element loop even though the
//! elements need no drop, so without the `dead_loop` pass every drop walks the
//! whole buffer with an empty body. The output must not change when the loop is
//! removed; the harness additionally requires `RAKIT_NO_DEAD_LOOP=1` to produce
//! a different binary, so the fixture keeps reaching the pass.
fn hash(h: u64, x: u64) -> u64 {
    h.wrapping_mul(31).wrapping_add(x)
}

fn main() {
    let n = 300_000usize;
    let mut h: u64 = 1469598103934665603;
    for k in 0..3u64 {
        let v = vec![(k as f32) + 0.5; n];
        h = hash(h, v[(k as usize) * 3] as u64);
        h = hash(h, v[n - 1] as u64);
        // `v` is dropped here.
    }
    let mut s = String::new();
    for i in 0..2000u32 {
        s.push((b'a' + (i % 26) as u8) as char);
    }
    h = hash(h, s.len() as u64);
    let arr: [Vec<u8>; 3] = [vec![1u8; 500], vec![2u8; 500], vec![3u8; 500]];
    h = hash(h, arr.iter().map(|v| v.len() as u64).sum());
    println!("h={} s={}", h, s.len());
}
