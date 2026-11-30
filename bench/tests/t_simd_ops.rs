// 128-bit SIMD elementwise ops must lower to one packed instruction each, not a
// per-lane scalar loop. The checksum must match LLVM exactly for every lane type
// and op; `regressions.sh` also asserts the packed mnemonics are present.
use std::arch::x86_64::*;

unsafe fn h(r: __m128i, acc: &mut u64) {
    let mut l = [0u64; 2];
    _mm_storeu_si128(l.as_mut_ptr() as *mut __m128i, r);
    *acc = acc.wrapping_mul(1000003).wrapping_add(l[0] ^ l[1].rotate_left(7));
}

fn main() {
    let mut acc: u64 = 0;
    unsafe {
        let a = _mm_set1_epi8(7);
        let b = _mm_set1_epi8(3);
        h(_mm_add_epi8(a, b), &mut acc);
        h(_mm_sub_epi8(a, b), &mut acc);
        h(_mm_and_si128(a, b), &mut acc);
        h(_mm_or_si128(a, b), &mut acc);
        h(_mm_xor_si128(a, b), &mut acc);

        let x = _mm_set1_epi16(-1234);
        let y = _mm_set1_epi16(37);
        h(_mm_add_epi16(x, y), &mut acc);
        h(_mm_sub_epi16(x, y), &mut acc);
        h(_mm_mullo_epi16(x, y), &mut acc);
        h(_mm_slli_epi16::<2>(x), &mut acc);
        h(_mm_srli_epi16::<2>(x), &mut acc);
        h(_mm_srai_epi16::<2>(x), &mut acc);

        let p = _mm_set1_epi32(-100000);
        let q = _mm_set1_epi32(7);
        h(_mm_add_epi32(p, q), &mut acc);
        h(_mm_sub_epi32(p, q), &mut acc);
        h(_mm_mullo_epi32(p, q), &mut acc);
        h(_mm_slli_epi32::<3>(p), &mut acc);
        h(_mm_srai_epi32::<3>(p), &mut acc);

        let u = _mm_set1_epi64x(-123456789);
        let v = _mm_set1_epi64x(3);
        h(_mm_add_epi64(u, v), &mut acc);
        h(_mm_sub_epi64(u, v), &mut acc);
        h(_mm_xor_si128(u, v), &mut acc);

        let f = _mm_set1_ps(-2.5);
        let g = _mm_set1_ps(1.5);
        h(_mm_castps_si128(_mm_add_ps(f, g)), &mut acc);
        h(_mm_castps_si128(_mm_sub_ps(f, g)), &mut acc);
        h(_mm_castps_si128(_mm_mul_ps(f, g)), &mut acc);
        h(_mm_castps_si128(_mm_div_ps(f, g)), &mut acc);

        let d = _mm_set1_pd(-2.5);
        let e = _mm_set1_pd(1.5);
        h(_mm_castpd_si128(_mm_add_pd(d, e)), &mut acc);
        h(_mm_castpd_si128(_mm_mul_pd(d, e)), &mut acc);
    }
    println!("{acc}");
}
