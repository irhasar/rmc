fn run<const N: u64>(c: u64, init: u64) -> (u64, u64) {
    let mut a = init;
    let mut mn = u64::MAX;
    let mut i = 0u64;
    while i < N {
        a = a.wrapping_mul(c).wrapping_add(i | 1);
        mn = if a < mn { a } else { mn };
        i += 1;
    }
    (a, mn)
}
fn main() {
    let mut acc = 0u64;
    acc ^= run::<12>(3, 1).0 ^ run::<12>(3, 1).1;
    acc ^= run::<18>(6364136223846793005, 7).0 ^ run::<18>(6364136223846793005, 7).1;
    acc ^= run::<24>(3, 5).0 ^ run::<24>(3, 5).1;
    acc ^= run::<30>(1103515245, 9).0 ^ run::<30>(1103515245, 9).1;
    acc ^= run::<36>(3, 0).0 ^ run::<36>(3, 0).1;
    acc ^= run::<100>(3, 11).0 ^ run::<100>(3, 11).1;
    acc ^= run::<102>(5, 13).0 ^ run::<102>(5, 13).1;
    acc ^= run::<1>(3, 21).0 ^ run::<2>(3, 22).0 ^ run::<5>(3, 23).0;
    println!("{}", acc);
}
