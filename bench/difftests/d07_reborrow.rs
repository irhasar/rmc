fn main(){ let mut x=1u64; { let r=&mut x; { let r2=&mut *r; *r2=*r2*2+1; } *r=*r+5; } let mut t=x; for _ in 0..100 { t=t.wrapping_mul(3)^x; x=t; } println!("{} {}",x,t); }
