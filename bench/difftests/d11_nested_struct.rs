struct Inner{a:u64,b:[u64;2]}
struct Outer{in1:Inner,in2:Inner,c:u64}
fn mix(o:&mut Outer){ o.in1.a=o.in1.a.wrapping_add(o.c); o.in2.b[1]^=o.in1.a; o.c=o.c.wrapping_mul(3).wrapping_add(o.in2.b[0]); o.in1.b[0]=o.in2.b[1].wrapping_add(o.c); }
fn main(){ let mut o=Outer{in1:Inner{a:1,b:[2,3]},in2:Inner{a:4,b:[5,6]},c:7}; for i in 0..3000 { if i%2==0 {mix(&mut o);} else {o.c^=i as u64;} } println!("{} {} {} {} {}",o.in1.a,o.in1.b[0],o.in2.b[1],o.c,o.in2.a); }
