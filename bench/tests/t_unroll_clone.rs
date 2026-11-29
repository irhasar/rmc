//! A pure-compute loop the frontend splits across two MIR blocks. Fusing them
//! and copying the body is what lets the backend overlap independent `sqrt`s,
//! so the binary must hold several `sqrtsd` in one loop.
fn main() {
    const N: u64 = 200_000;
    let mut f = 0.0f64;
    for i in 0..N {
        f += (i as f64).sqrt() * 0.5;
    }
    println!("clone {}", f);
}
