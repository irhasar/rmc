#[derive(Clone)]enum E{A(u64),B(u64,u64),C}
fn step(e:&mut E, i:u64){ match e { E::A(a)=>{*a=a.wrapping_add(i); if *a%5==0 {*e=E::B(*a,i);}} E::B(a,b)=>{*b^=*a; if *b%7==0 {*e=E::C;}} E::C=>{*e=E::A(i);} } }
fn main(){ let mut e=E::A(0); let mut h=0u64; for i in 0..5000 { step(&mut e,i); h=h.wrapping_mul(17).wrapping_add(i);} match e {E::A(a)=>println!("A {} {}",a,h),E::B(a,b)=>println!("B {} {} {}",a,b,h),E::C=>println!("C {}",h)} }
