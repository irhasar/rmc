struct St{v:[u64;4],len:u64}
impl St{ fn new()->Self{St{v:[1,2,3,4],len:0}} fn round(&mut self){ let a=self.v[0];let b=self.v[1];let c=self.v[2];let d=self.v[3]; self.v[0]=a.wrapping_add(b); self.v[1]=b.rotate_left(13)^self.v[0]; self.v[2]=c.wrapping_add(d); self.v[3]=d.rotate_left(16)^self.v[2]; } fn write(&mut self,x:u64){ self.len=self.len.wrapping_add(8); self.v[0]^=x; for _ in 0..4 { self.round(); } } }
fn main(){ let mut s=St::new(); let mut h=0u64; for i in 0..3000u64 { s.write(i.wrapping_mul(0x9E3779B97F4A7C15)); h^=s.v[0]^s.v[3]; } println!("{} {} {}",s.len,h,s.v[1]); }
