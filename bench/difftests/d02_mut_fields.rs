struct P{x:u64,y:u64,z:[u64;3]}
fn bump(p:&mut P){ p.x=p.x.wrapping_mul(3).wrapping_add(1); p.y^=p.x; p.z[1]=p.z[1].wrapping_add(p.x); }
fn main(){ let mut p=P{x:1,y:2,z:[3,4,5]}; for i in 0..500 { bump(&mut p); if i%7==0 { let a=&mut p.x; let b=&mut p.y; *a=(*a).wrapping_add(*b); } } println!("{} {} {:?}",p.x,p.y,p.z); }
