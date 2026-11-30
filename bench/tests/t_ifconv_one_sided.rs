//! `if cond { x = f(..) }` with no `else`, inside a loop. Converting it to a
//! `select` is what lets the body become straight-line code, which in turn lets
//! the clone unroller overlap the independent `sqrt`s.
fn main() {
    const N: u64 = 2_000_000;
    let mut acc: u64 = 0;
    let mut f: f64 = 0.0;
    for i in 0..N {
        f = (i as f64).sqrt() * 0.5;
        acc = acc.wrapping_mul(6364136223846793005).wrapping_add(i | 1);
        if acc % 7 == 0 {
            acc ^= f as u64;
        }
    }
    println!("one-sided {} {}", acc, f);
}
