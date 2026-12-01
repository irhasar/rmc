use std::collections::HashMap;
fn main(){ let mut m:HashMap<u64,Vec<u64>>=HashMap::new(); for i in 0..2000u64 { m.entry(i%97).or_default().push(i); } let mut h=0u64; let mut ks:Vec<u64>=m.keys().copied().collect(); ks.sort(); for k in ks { let v=&m[&k]; h=h.wrapping_add(k).wrapping_add(v.len() as u64); } println!("{} {}",m.len(),h); }
