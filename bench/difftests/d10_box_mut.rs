struct Acc{v:u64,n:u64}
fn main(){ let mut b=Box::new(Acc{v:0,n:0}); for i in 0..4000u64 { b.v=b.v.wrapping_add(i.wrapping_mul(i)); b.n+=1; if b.v%11==0 { let a=&mut *b; a.v^=a.n; } } let mut h=b.v; for _ in 0..100 { h=h.wrapping_mul(2654435761)^b.n; } println!("{} {} {}",b.v,b.n,h); }
