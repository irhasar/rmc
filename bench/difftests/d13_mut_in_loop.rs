// A local read in the loop *header* and &mut-borrowed in the *body*: this is the
// shape where switching an SSA local to a stack slot at the borrow site goes
// stale (the header was already emitted reading the old register).
fn main(){ let mut acc:u64=1; let mut it=0u64; while acc < 1_000_000_000 { let r=&mut acc; *r=(*r).wrapping_mul(3).wrapping_add(7); it+=1; } println!("{} {}",acc,it); }
