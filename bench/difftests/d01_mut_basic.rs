fn main(){ let mut x:u64=5; { let r=&mut x; *r=10; *r+=3; } let mut s=0u64; for _ in 0..1000 { s=s.wrapping_add(x); x^=1; } println!("{} {}",x,s); }
