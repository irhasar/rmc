// Bounds-checked slice reductions: the body is split by `i < s.len()` checks,
// so the reduction vectorizer must NOT read past the slice (it stays scalar
// until the vector bound is capped at min(n, len)). Covers n == len, n < len,
// n == 1 and n == 0.
fn main() {
    let v: Vec<u32> = (0..1000u32).map(|x| x.wrapping_mul(3)).collect();
    let s = &v[..];
    let mut a = 0u32;
    for i in 0..s.len() {
        a = a.wrapping_add(s[i]);
    }
    let mut b = 0u32;
    for i in 0..500usize {
        b = b.wrapping_add(s[i]);
    }
    let mut c = 0u32;
    for i in 0..1usize {
        c = c.wrapping_add(s[i]);
    }
    let mut d = 0u32;
    for i in 0..0usize {
        d = d.wrapping_add(s[i]);
    }
    println!("{} {} {} {}", a, b, c, d);
}
