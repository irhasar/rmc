//! Bottom-tested reduction vectorization.
//!
//! `iter().fold()`/`sum()` lower to a *do-while* loop whose header is not the
//! test block (`h(i,acc): load; jump b`, `b: acc ^= load; i+=1; brif i==n`).
//! The matcher vectorizes that shape directly. `xor_u32_init` uses a non-zero
//! initial accumulator, so the final fold into `init` must use xor (not add).
//! Address-taken functions called through fn pointers keep the loops intact;
//! lengths cover full vectors, remainders, sub-vector and zero-trip.
#[no_mangle]
pub unsafe extern "C" fn xor_u32(p: *const u32, n: usize) -> u32 {
    core::slice::from_raw_parts(p, n).iter().fold(0u32, |a, b| a ^ b)
}
#[no_mangle]
pub unsafe extern "C" fn xor_u32_init(p: *const u32, n: usize) -> u32 {
    core::slice::from_raw_parts(p, n).iter().fold(123_456_789u32, |a, b| a ^ b)
}
#[no_mangle]
pub unsafe extern "C" fn or_u32(p: *const u32, n: usize) -> u32 {
    core::slice::from_raw_parts(p, n).iter().fold(0u32, |a, b| a | b)
}
#[no_mangle]
pub unsafe extern "C" fn sum_u32(p: *const u32, n: usize) -> u32 {
    core::slice::from_raw_parts(p, n).iter().sum()
}
#[no_mangle]
pub unsafe extern "C" fn xor_u64(p: *const u64, n: usize) -> u64 {
    core::slice::from_raw_parts(p, n).iter().fold(0u64, |a, b| a ^ b)
}
#[no_mangle]
pub unsafe extern "C" fn sum_u64(p: *const u64, n: usize) -> u64 {
    core::slice::from_raw_parts(p, n).iter().sum()
}
fn main() {
    for &raw in &[1000usize, 999, 7, 5, 3, 1, 0] {
        let n = std::hint::black_box(raw);
        let a: Vec<u32> = (0..n).map(|i| (i as u32).wrapping_mul(2654435761) ^ 0x9e3779b9).collect();
        let q: Vec<u64> = (0..n).map(|i| (i as u64).wrapping_mul(6364136223846793005) ^ 0xdeadbeef).collect();
        let f0: unsafe extern "C" fn(*const u32, usize) -> u32 = xor_u32;
        let f1: unsafe extern "C" fn(*const u32, usize) -> u32 = xor_u32_init;
        let f2: unsafe extern "C" fn(*const u32, usize) -> u32 = or_u32;
        let f3: unsafe extern "C" fn(*const u32, usize) -> u32 = sum_u32;
        let g0: unsafe extern "C" fn(*const u64, usize) -> u64 = xor_u64;
        let g1: unsafe extern "C" fn(*const u64, usize) -> u64 = sum_u64;
        let (x0, x1, x2, x3) = unsafe {
            (f0(a.as_ptr(), n), f1(a.as_ptr(), n), f2(a.as_ptr(), n), f3(a.as_ptr(), n))
        };
        let (y0, y1) = unsafe { (g0(q.as_ptr(), n), g1(q.as_ptr(), n)) };
        println!("n={} xor={} xorinit={} or={} sum={} qxor={} qsum={}", n, x0, x1, x2, x3, y0, y1);
    }
}
