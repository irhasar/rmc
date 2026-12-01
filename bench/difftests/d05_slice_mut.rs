fn fill(s:&mut [u64], seed:u64){ let mut a=seed; for x in s.iter_mut(){ a=a.wrapping_mul(6364136223846793005).wrapping_add(1); *x=a; } }
fn main(){ let mut buf=[0u64;256]; fill(&mut buf[..128],7); fill(&mut buf[128..],9); let mut h=0u64; for &x in buf.iter(){ h=h.wrapping_mul(131).wrapping_add(x);} println!("{} {}",h,buf[100]); }
