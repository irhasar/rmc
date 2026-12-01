//! Vectorize one canonical map loop to a 4-lane `I32X4` body.
//!
//! This runs **after the egraph** (see `context.rs`), where the loop is in SSA
//! form with a block-parameter induction. The earlier `cranelift-opt` pipeline runs
//! before the egraph, where the induction is still a stack slot, so this must
//! live in the backend.
//!
//! Target: header `H(i: i64)` brifs on a trip `i < n` (constant or a
//! loop-invariant runtime bound); single-block
//! body `B` computes `c[i] = (a[i] OP b[i]) [* K]`, `c[i] = a[i] OP K`, or
//! `c[i] = a[i] OP s` (loop-invariant scalar) for
//! loop-invariant base
//! pointers, `addr = base + (i << 2)` (u32 lanes), then `i += 1` and jumps `H`.
//!
//! The transform never edits `H`/`B`. It inserts a runtime disjointness guard
//! plus a vector loop:
//!   P -> G (guard) -> { H(0) [overlap: scalar] | VH(0) [disjoint] }
//!   VH(i): `i+4 <= n` ? VB(i) : H(i)          (original `H` is the scalar tail)
//!   VB(i): 16-byte load A/B, xor, `imul.i32x4` by `splat(K)`, 16-byte store C,
//!          `i += 4`, jump VH(i)
//!
//! The guard proves the stored buffer is disjoint from both loaded buffers over
//! the whole loop (`|dst - src| >= n*4` unsigned); distinct base pointers are
//! *not* enough (`dst = src + 1` overlaps). `H`/`B` are reused as the scalar
//! tail and overlap fallback, so there is no scalar-loop duplication and no SSA
//! value is deleted.

use alloc::vec::Vec;

use crate::cursor::{Cursor, FuncCursor};
use crate::ir::condcodes::IntCC;
use crate::ir::immediates::{Ieee32, Ieee64, Offset32};
use crate::ir::{
    self, Block, DataFlowGraph, Function, Inst, InstBuilder, Layout, MemFlagsData, Opcode,
    StackSlotData, StackSlotKind, Value, ValueDef, types,
};

/// Whether the pass is enabled at runtime (`CLIF_NO_VECTORIZE` disables it).
pub fn enabled() -> bool {
    #[cfg(feature = "std")]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| std::env::var_os("CLIF_NO_VECTORIZE").is_none())
    }
    #[cfg(not(feature = "std"))]
    {
        true
    }
}

/// Whether to trace match decisions (`CLIF_VEC_DEBUG`).
fn debug_enabled() -> bool {
    #[cfg(feature = "std")]
    {
        static DBG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *DBG.get_or_init(|| std::env::var_os("CLIF_VEC_DEBUG").is_some())
    }
    #[cfg(not(feature = "std"))]
    {
        false
    }
}

macro_rules! vdbg {
    ($($t:tt)*) => {
        if debug_enabled() {
            std::eprintln!("[vec] {}", format_args!($($t)*));
        }
    };
}

/// Whether to run the CLIF verifier after vectorizing (`CLIF_VEC_VERIFY`).
pub fn verify_enabled() -> bool {
    #[cfg(feature = "std")]
    {
        static VERIFY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *VERIFY.get_or_init(|| std::env::var_os("CLIF_VEC_VERIFY").is_some())
    }
    #[cfg(not(feature = "std"))]
    {
        false
    }
}

/// Vectorize every canonical loop in `func`. Returns whether the CFG changed
/// (the caller must recompute cfg/domtree when it did).
///
/// We iterate a snapshot of the original blocks: `apply` only *adds* blocks and
/// keeps the scalar header/body (as the tail), so each original header is
/// matched at most once and the freshly created vector blocks are never
/// revisited. This matters because the inliner/unroller can duplicate the same
/// loop many times into one function (e.g. a constant-trip outer loop unrolled
/// 20x); vectorizing only the first copy leaves the rest scalar.
pub fn do_vectorize(func: &mut Function) -> bool {
    let headers: Vec<Block> = func.layout.blocks().collect();
    let mut changed = false;
    for h in headers {
        if !func.layout.is_block_inserted(h) {
            continue;
        }
        if let Some(plan) = match_header(func, h) {
            apply(func, plan);
            changed = true;
        } else if let Some(rp) = match_reduction(func, h) {
            apply_reduction(func, rp);
            changed = true;
        } else if let Some(rp) = match_reduction_rot(func, h) {
            apply_reduction_rot(func, rp);
            changed = true;
        }
    }
    changed
}

/// Trip bound: a literal is rematerialized in the generated blocks (so it need
/// not be defined outside the loop — the egraph may rematerialize constants in
/// the header); a runtime value must be loop-invariant.
#[derive(Clone, Copy)]
enum Bound {
    Const(i64),
    Runtime(Value),
}

/// Element/lane kind. `per_vec` is the number of elements in a 128-bit vector.
#[derive(Clone, Copy, PartialEq)]
enum Lanes {
    U8,
    U16,
    U32,
    I64,
    F32,
    F64,
}

impl Lanes {
    fn from_scalar(t: ir::Type) -> Option<Lanes> {
        if t == types::I8 {
            Some(Lanes::U8)
        } else if t == types::I16 {
            Some(Lanes::U16)
        } else if t == types::I32 {
            Some(Lanes::U32)
        } else if t == types::I64 {
            Some(Lanes::I64)
        } else if t == types::F32 {
            Some(Lanes::F32)
        } else if t == types::F64 {
            Some(Lanes::F64)
        } else {
            None
        }
    }
    fn vec(self) -> ir::Type {
        match self {
            Lanes::U32 => types::I32X4,
            Lanes::I64 => types::I64X2,
            Lanes::F32 => types::F32X4,
            Lanes::F64 => types::F64X2,
            Lanes::U8 => types::I8X16,
            Lanes::U16 => types::I16X8,
        }
    }
    fn scalar(self) -> ir::Type {
        match self {
            Lanes::U32 => types::I32,
            Lanes::I64 => types::I64,
            Lanes::F32 => types::F32,
            Lanes::F64 => types::F64,
            Lanes::U8 => types::I8,
            Lanes::U16 => types::I16,
        }
    }
    fn shift(self) -> i64 {
        match self {
            Lanes::U8 => 0,
            Lanes::U16 => 1,
            Lanes::U32 | Lanes::F32 => 2,
            Lanes::I64 | Lanes::F64 => 3,
        }
    }
    fn size(self) -> u64 {
        match self {
            Lanes::U8 => 1,
            Lanes::U16 => 2,
            Lanes::U32 | Lanes::F32 => 4,
            Lanes::I64 | Lanes::F64 => 8,
        }
    }
    fn per_vec(self) -> i64 {
        match self {
            Lanes::U8 => 16,
            Lanes::U16 => 8,
            Lanes::U32 | Lanes::F32 => 4,
            Lanes::I64 | Lanes::F64 => 2,
        }
    }
}

/// Second operand of the vector body: a second stream (two-source) or a
/// broadcast constant (single-source).
#[derive(Clone, Copy)]
enum Rhs {
    Mem(Value),
    IntConst(i64),
    FConst { bits: u64, is_f32: bool },
    /// A loop-invariant scalar broadcast to every lane (`c[i] = a[i] OP s`).
    Scalar(Value),
    /// `x + x`: the egraph's form of `x * 2` for a single-source map.
    Double,
}

struct Plan {
    h: Block,
    preheader: Block,
    n: Bound,
    lens: Vec<Value>,
    /// Header parameters beyond the induction variable. They are loop-invariant
    /// (cranelift threads live locals through block parameters), the body may read
    /// them, and every edge back to the header must pass them unchanged.
    extra: Vec<Value>,
    base_a: Value,
    base_c: Value,
    init: Value,
    lanes: Lanes,
    /// Lane kind the loads produce. Differs from `lanes` when the body
    /// reinterprets a buffer (`f32::to_bits`): the vector body then bitcasts
    /// the loaded vector to the store's lane kind.
    load_lanes: Lanes,
    op: Opcode,
    k: Option<i64>,
    rhs: Rhs,
}

fn match_header(func: &Function, h: Block) -> Option<Plan> {
    let dfg = &func.dfg;
    let params = dfg.block_params(h);
    if params.is_empty() || dfg.value_type(params[0]) != types::I64 {
        vdbg!("skip {:?}: not an i64 induction variable", h);
        return None;
    }
    let i = params[0];
    let term = func.layout.last_inst(h)?;
    let ir::InstructionData::Brif { arg: cond, blocks, .. } = dfg.insts[term] else {
        return None;
    };
    let Some((cc, cx, cy)) = icmp_parts(dfg, cond) else {
        vdbg!("skip {:?}: header brif is not a compare", h);
        return None;
    };
    // Accept `i < n` (`ult i, n`) and the commuted `n > i` (`ugt n, i`): the
    // frontend picks either orientation depending on context (a standalone
    // dynamic loop lowers to `ugt`), and both mean "run while i < n".
    let n_side = match cc {
        IntCC::UnsignedLessThan if dfg.resolve_aliases(cx) == i => cy,
        IntCC::UnsignedGreaterThan if dfg.resolve_aliases(cy) == i => cx,
        _ => {
            vdbg!("skip {:?}: {:?} does not test the induction variable", h, cc);
            return None;
        }
    };
    let s0 = blocks[0].block(&dfg.value_lists);
    let s1 = blocks[1].block(&dfg.value_lists);
    // The body must be the *true* edge of `i < n` (the loop runs while i < n).
    // A body on the false edge means the loop runs while `i >= n`, which the
    // vector gate would invert. The body may span several straight-line blocks
    // (`min`/`max` split the loads from the op+store), so follow the chain from
    // the true edge back to `h`.
    let (chain, lens) = match body_chain_checked(func, s0, h) {
        Some(v) => v,
        None => return None,
    };
    vdbg!("h={:?} chain={:?} lens={}", h, chain, lens.len());
    if body_chain_checked(func, s1, h).is_some() {
        return None; // ambiguous: the false edge also returns to the header
    }
    let b = chain[0];
    let last = *chain.last().unwrap();
    // Trip bound: a literal is rematerialized in the guard, so it does not need
    // a dominating definition (the egraph rematerializes cheap constants at use
    // sites, which can put the constant inside the loop header — e.g. with
    // CLIF_NO_LICM=1). A runtime bound must be loop-invariant (defined outside
    // H/B) and of type i64. The `i+4 <= n` gate and `|dst-src| >= n*4` guard
    // work for any runtime n; n == 0 falls through to the scalar tail.
    let nv = dfg.resolve_aliases(n_side);
    let n = if let Some(c) = iconst_i64(dfg, nv) {
        // n*4 must not overflow the span computation (see the guard's n<2^62 check).
        if c <= 0 || c >= (1i64 << 62) {
            return None;
        }
        Bound::Const(c)
    } else {
        if nv == i || dfg.value_type(nv) != types::I64
            || !defined_outside_chain(dfg, &func.layout, nv, h, &chain)
        {
            return None;
        }
        Bound::Runtime(nv)
    };
    if !header_is_pure(func, h, term) {
        return None;
    }
    if !dfg.block_params(b).is_empty() {
        return None;
    }
    let pb = preds(func, b);
    if pb.len() != 1 || pb[0] != h {
        return None;
    }
    let ph = preds(func, h);
    if ph.len() != 2 || !ph.contains(&last) {
        return None;
    }
    let preheader = *ph.iter().find(|x| **x != last)?;
    let pterm = func.layout.last_inst(preheader)?;
    let ir::InstructionData::Jump { destination, .. } = dfg.insts[pterm] else {
        return None;
    };
    if destination.block(&dfg.value_lists) != h {
        return None;
    }
    let pargs: Vec<_> = destination.args(&dfg.value_lists).collect();
    if pargs.len() != params.len() {
        return None;
    }
    let init = pargs[0].as_value()?;
    let bterm = func.layout.last_inst(last)?;
    let ir::InstructionData::Jump { destination: bnext, .. } = dfg.insts[bterm] else {
        return None;
    };
    if bnext.block(&dfg.value_lists) != h {
        return None;
    }
    let bargs: Vec<_> = bnext.args(&dfg.value_lists).collect();
    if bargs.len() != params.len() {
        return None;
    }
    let nextv = bargs[0].as_value()?;
    // Every other header parameter must be carried unchanged through the loop:
    // the preheader supplies its value, the latch forwards the parameter
    // itself. The vector body reproduces those iterations without touching
    // them, so it passes the preheader's value straight back to the header.
    let mut extra: Vec<Value> = Vec::new();
    for (param, (pa, ba)) in params[1..]
        .iter()
        .zip(pargs[1..].iter().zip(bargs[1..].iter()))
    {
        let pv = pa.as_value()?;
        let bv = ba.as_value()?;
        if dfg.resolve_aliases(bv) != dfg.resolve_aliases(*param)
            || dfg.value_type(pv) != dfg.value_type(*param)
        {
            return None;
        }
        extra.push(pv);
    }
    let (nop, na, nb) = binary(dfg, nextv)?;
    if nop != Opcode::Iadd
        || !((dfg.resolve_aliases(na) == i && iconst_i64(dfg, nb) == Some(1))
            || (dfg.resolve_aliases(nb) == i && iconst_i64(dfg, na) == Some(1)))
    {
        return None; // require exactly `i + 1` (reject strided / other updates)
    }

    let mut loads = Vec::new();
    let mut stores = Vec::new();
    for &blk in &chain {
        for inst in func.layout.block_insts(blk) {
            if inst == bterm {
                continue;
            }
            let op = dfg.insts[inst].opcode();
            if op.is_call() || op.other_side_effects() {
                return None;
            }
            // `bitcast` shares the `LoadNoOffset` instruction format, so it
            // reports `can_load`; it reinterprets a register, it does not
            // access memory.
            if op == Opcode::Bitcast {
                continue;
            }
            if op.can_store() {
                stores.push(inst);
                continue;
            }
            if op.can_load() {
                loads.push(inst);
                continue;
            }
            if op.can_trap() {
                return None; // e.g. trapnz / division: the vector body would skip it
            }
        }
    }
    if loads.is_empty() || loads.len() > 2 || stores.len() != 1 {
        vdbg!("loads={} stores={}", loads.len(), stores.len());
        return None;
    }
    // Element type comes from the loads (both must agree) and fixes the lane
    // kind: u32 (xor/add/sub [*K]), i64 (xor/add/sub), f32 (add/sub/mul/div).
    // The loads fix the lane width; the store fixes the lane kind. They differ
    // when the body reinterprets a buffer (`f32::to_bits`, checksum and hash
    // kernels), which the vector body handles with a bitcast.
    let load_ty = dfg.value_type(dfg.first_result(loads[0]));
    let load_lanes = Lanes::from_scalar(load_ty)?;
    let (shift, size) = (load_lanes.shift(), load_lanes.size() as i64);
    let mut off: Option<Value> = None;
    let mut load_bases = Vec::new();
    for &inst in &loads {
        let ir::InstructionData::Load { offset, flags, .. } = dfg.insts[inst] else {
            return None;
        };
        if dfg.insts[inst].opcode() != Opcode::Load {
            return None; // reject uload8/sload8/… (narrow accesses)
        }
        let fl = &func.dfg.mem_flags[flags];
        if !fl.notrap() || fl.explicit_endianness().is_some() {
            return None; // would lose trap or byte-order semantics
        }
        if i32::from(offset) != 0 || dfg.value_type(dfg.first_result(inst)) != load_ty {
            return None;
        }
        let addr = dfg.insts[inst].arguments(&dfg.value_lists).first().copied()?;
        let (base, hoff) = base_and_off(dfg, addr, i, shift, size)?;
        match off {
            Some(prev) if dfg.resolve_aliases(prev) != dfg.resolve_aliases(hoff) => return None,
            None => off = Some(hoff),
            _ => {}
        }
        load_bases.push(base);
    }
    let s = stores[0];
    let ir::InstructionData::Store { offset, flags, .. } = dfg.insts[s] else {
        return None;
    };
    if dfg.insts[s].opcode() != Opcode::Store {
        return None; // reject istore8/istore16 (narrow accesses)
    }
    let fl = &func.dfg.mem_flags[flags];
    if !fl.notrap() || fl.explicit_endianness().is_some() {
        return None;
    }
    if i32::from(offset) != 0 {
        return None;
    }
    let sargs = dfg.insts[s].arguments(&dfg.value_lists);
    if sargs.len() < 2 {
        return None;
    }
    let elem_ty = dfg.value_type(dfg.resolve_aliases(sargs[0]));
    let lanes = Lanes::from_scalar(elem_ty)?;
    // A reinterpretation is only lane-for-lane when the widths agree, and the
    // lane kinds are then exactly (u32, f32) or (i64, f64).
    if lanes.size() != load_lanes.size() {
        return None;
    }
    let bitcast_loads = lanes != load_lanes;
    vdbg!("load size={} store size={} bitcast={}", load_lanes.size(), lanes.size(), bitcast_loads);
    let (store_base, coff) = base_and_off(dfg, sargs[1], i, shift, size)?;
    if dfg.resolve_aliases(coff) != dfg.resolve_aliases(off?) {
        return None;
    }

    // Two shapes:
    //   two sources: `combine(loadA, loadB)` [* K]   (K: u32 lanes only)
    //   one source : `combine(loadA, const)` (commutative ops accept `const` on
    //                either side; `-`/`/` require the load on the left).
    let (top, tx, ty) = binary(dfg, sargs[0])?;
    let (op, lhs, rhs, k) = if loads.len() == 2 && top == Opcode::Imul && lanes == Lanes::U32 {
        // `(a OP b) * K` where K is a constant, or a plain two-source
        // multiply `a * b` when neither operand is a constant.
        let const_side = if iconst_i64(dfg, ty).is_some() {
            Some((tx, ty))
        } else if iconst_i64(dfg, tx).is_some() {
            Some((ty, tx))
        } else {
            None
        };
        match const_side {
            Some((bx, kv)) => {
                let k = iconst_i64(dfg, kv)?;
                let (xop, xa, xb) = binary(dfg, bx)?;
                (xop, xa, xb, Some(k))
            }
            None => (Opcode::Imul, tx, ty, None),
        }
    } else {
        (top, tx, ty, None)
    };
    let ok = match lanes {
        Lanes::U32 => matches!(
            op,
            Opcode::Bxor
                | Opcode::Band
                | Opcode::Bor
                | Opcode::Iadd
                | Opcode::Isub
                | Opcode::Imul
                | Opcode::Ishl
                | Opcode::Ushr
                | Opcode::Sshr
        ),
        Lanes::I64 => matches!(
            op,
            Opcode::Bxor
                | Opcode::Band
                | Opcode::Bor
                | Opcode::Iadd
                | Opcode::Isub
                | Opcode::Ishl
                | Opcode::Ushr
        ),
        // u8: exact arith + unsigned min/max (pminub/pmaxub are SSE2; signed
        // byte min/max need SSE4.1, so smin/smax on I8 stay out).
        Lanes::U8 => matches!(
            op,
            Opcode::Bxor
                | Opcode::Band
                | Opcode::Bor
                | Opcode::Iadd
                | Opcode::Isub
                | Opcode::Umin
                | Opcode::Umax
        ),
        // u16: exact arith + signed min/max (pminsw/pmaxsw are SSE2; unsigned
        // word min/max need SSE4.1, so umin/umax on I16 stay out).
        Lanes::U16 => matches!(
            op,
            Opcode::Bxor
                | Opcode::Band
                | Opcode::Bor
                | Opcode::Iadd
                | Opcode::Isub
                | Opcode::Smin
                | Opcode::Smax
        ),
        Lanes::F32 | Lanes::F64 => {
            matches!(op, Opcode::Fadd | Opcode::Fsub | Opcode::Fmul | Opcode::Fdiv)
        }
    };
    if !ok {
        return None;
    }

    // `c[i] = a[i].to_bits() ^ b[i].to_bits()`: the op reads the bitcast of a
    // load, so look through one bitcast of the load's own type.
    let peel = |v: Value| -> Value {
        let v = dfg.resolve_aliases(v);
        if !bitcast_loads {
            return v;
        }
        if let ir::ValueDef::Result(inst, 0) = dfg.value_def(v) {
            if let ir::InstructionData::LoadNoOffset {
                opcode: Opcode::Bitcast,
                arg,
                ..
            } = dfg.insts[inst]
            {
                let a = dfg.resolve_aliases(arg);
                if dfg.value_type(a) == load_ty {
                    return a;
                }
            }
        }
        v
    };
    let (base_a, rhs_val) = if loads.len() == 2 {
        let (la, lb) = (peel(lhs), peel(rhs));
        let r0 = dfg.resolve_aliases(dfg.first_result(loads[0]));
        let r1 = dfg.resolve_aliases(dfg.first_result(loads[1]));
        // Keep operand order so `sub` (non-commutative) stays `lhs - rhs`.
        let (base_lhs, base_rhs) = if la == r0 && lb == r1 {
            (load_bases[0], load_bases[1])
        } else if la == r1 && lb == r0 {
            (load_bases[1], load_bases[0])
        } else {
            return None;
        };
        (base_lhs, Rhs::Mem(base_rhs))
    } else {
        let r0 = dfg.resolve_aliases(dfg.first_result(loads[0]));
        let (load_on_left, c) = if peel(lhs) == r0 {
            (true, rhs)
        } else if peel(rhs) == r0 {
            (false, lhs)
        } else {
            return None;
        };
        if !load_on_left && !is_commutative(op) {
            return None; // reject `K - a` / `K / a`
        }
        let cval = if peel(lhs) == r0 && peel(rhs) == r0 {
            if op != Opcode::Iadd {
                return None;
            }
            Rhs::Double
        } else if let Some(ci) = iconst_i64(dfg, c) {
            Rhs::IntConst(ci)
        } else if let Some((bits, is_f32)) = fconst_bits(dfg, c) {
            Rhs::FConst { bits, is_f32 }
        } else if dfg.value_type(c) == elem_ty
            && defined_outside_chain(dfg, &func.layout, c, h, &chain)
        {
            Rhs::Scalar(c) // loop-invariant scalar broadcast
        } else {
            return None;
        };
        match (&cval, lanes) {
            (Rhs::IntConst(_), Lanes::U32 | Lanes::I64 | Lanes::U8 | Lanes::U16) => {}
            (Rhs::FConst { is_f32, .. }, Lanes::F32) if *is_f32 => {}
            (Rhs::FConst { is_f32, .. }, Lanes::F64) if !*is_f32 => {}
            (Rhs::Scalar(_), _) => {} // already checked == elem_ty
            (Rhs::Double, Lanes::U32 | Lanes::I64 | Lanes::U8 | Lanes::U16) => {}
            _ => return None,
        }
        (load_bases[0], cval)
    };

    // Constant shifts only, with the amount in range (avoids masking differences
    // between scalar and packed shift semantics).
    if matches!(op, Opcode::Ishl | Opcode::Ushr | Opcode::Sshr) {
        let width = match lanes {
            Lanes::U32 => 32,
            Lanes::I64 => 64,
            _ => return None,
        };
        match rhs_val {
            Rhs::IntConst(c) if c >= 0 && c < width => {}
            // Uniform runtime amount: a loop-invariant scalar splatted to all
            // lanes; the x64 lowering masks it like the scalar path.
            Rhs::Scalar(_) => {}
            _ => return None,
        }
    }
    // Bounds-check lengths must be loop-invariant (a constant may be
    // rematerialized inside the loop by the egraph).
    let mut lens_v: Vec<Value> = Vec::new();
    for &l in &lens {
        let lv = dfg.resolve_aliases(l);
        if dfg.value_type(lv) != types::I64 {
            return None;
        }
        if iconst_i64(dfg, lv).is_none() && !defined_outside_chain(dfg, &func.layout, lv, h, &chain) {
            return None;
        }
        if !lens_v.contains(&lv) {
            lens_v.push(lv);
        }
    }
    for &base in &[base_a, store_base] {
        if !defined_outside_chain(dfg, &func.layout, base, h, &chain) {
            return None;
        }
    }
    if let Rhs::Mem(bb) = rhs_val {
        if !defined_outside_chain(dfg, &func.layout, bb, h, &chain) {
            return None;
        }
    }

    vdbg!("MATCHED h={:?}", h);
    Some(Plan {
        h,
        preheader,
        n,
        lens: lens_v,
        extra,
        base_a: dfg.resolve_aliases(base_a),
        base_c: dfg.resolve_aliases(store_base),
        init,
        lanes,
        load_lanes,
        op,
        k,
        rhs: rhs_val,
    })
}

struct RPlan {
    h: Block,
    preheader: Block,
    n: Bound,
    base: Value,
    start: Value,
    init: Value,
    lanes: Lanes,
    op: Opcode,
}

/// True if any instruction result defined inside `region` (other than those in
/// `allowed`) is read in a block outside `region` — as a regular operand or a
/// successor block argument. The vector-only reduction path does not define such
/// values, so a read of one outside the loop would be undefined SSA.
fn loop_value_escapes(func: &Function, region: &[Block], allowed: &[Value]) -> bool {
    let dfg = &func.dfg;
    let mut defs: Vec<Value> = Vec::new();
    for &blk in region {
        for inst in func.layout.block_insts(blk) {
            for &r in dfg.inst_results(inst) {
                let r = dfg.resolve_aliases(r);
                if !allowed.contains(&r) {
                    defs.push(r);
                }
            }
        }
    }
    if defs.is_empty() {
        return false;
    }
    for blk in func.layout.blocks() {
        if region.contains(&blk) {
            continue;
        }
        for inst in func.layout.block_insts(blk) {
            for v in dfg.inst_values(inst) {
                if defs.contains(&dfg.resolve_aliases(v)) {
                    vdbg!("reduction: loop value {:?} escapes the loop", v);
                    return true;
                }
            }
        }
    }
    false
}

/// Matches `acc = init; for i in 0..n { acc = acc + a[i] }` for integer lanes
/// (u32/i64). Float sums are excluded: the vector order would change rounding.
fn match_reduction(func: &Function, h: Block) -> Option<RPlan> {
    let dfg = &func.dfg;
    let hparams = dfg.block_params(h);
    if hparams.len() != 2 {
        return None;
    }
    let i = hparams[0];
    let acc = hparams[1];
    if dfg.value_type(i) != types::I64 {
        return None;
    }
    let elem_ty = dfg.value_type(acc);
    let lanes = Lanes::from_scalar(elem_ty)?;
    if !matches!(lanes, Lanes::U32 | Lanes::I64) {
        return None;
    }
    let (shift, size) = (lanes.shift(), lanes.size() as i64);

    let hterm = func.layout.last_inst(h)?;
    if !header_is_pure(func, h, hterm) {
        return None;
    }
    let ir::InstructionData::Brif { arg, blocks, .. } = dfg.insts[hterm] else {
        return None;
    };
    let cond = arg;
    let s0 = blocks[0].block(&dfg.value_lists);
    let s1 = blocks[1].block(&dfg.value_lists);
    if s0 == s1 {
        return None;
    }
    // The body may be split by bounds checks (`for i in 0..n { acc ^= v[i] }`):
    // follow the chain from the true edge back to the header, as the map path
    // does, and treat its last block as the latch.
    let (chain, lens) = body_chain_checked(func, s0, h)?;
    // A reduction whose body is split by bounds checks reads `v[i]` under
    // `i < v.len()`, but the vector prefix is bounded by the trip count `n` and
    // could read past `v.len()` when `n > len`. Until the bound is capped at
    // `min(n, len..)`, keep such reductions scalar rather than risk an
    // out-of-bounds vector load.
    if !lens.is_empty() {
        return None;
    }
    let b = *chain.last()?;
    let (cc, cx, cy) = icmp_parts(dfg, cond)?;
    let n_side = match cc {
        IntCC::UnsignedLessThan if dfg.resolve_aliases(cx) == i => cy,
        IntCC::UnsignedGreaterThan if dfg.resolve_aliases(cy) == i => cx,
        // `iter()`/`fold` loops test `i != end`. The vector loop's `nxt <= n`
        // guard keeps it from overrunning, and the remainder loop keeps the
        // original test, so the exit state is unchanged.
        IntCC::NotEqual if dfg.resolve_aliases(cx) == i => cy,
        _ => return None,
    };
    if dfg.value_type(n_side) != types::I64 {
        return None;
    }

    // The chain walk already proved every block has one predecessor and no
    // params; the latch is the block that closes on the header.
    if !dfg.block_params(b).is_empty() || preds(func, b).len() != 1 {
        return None;
    }
    if body_chain_checked(func, s1, h).is_some() {
        return None; // ambiguous: the false edge also closes on the header
    }
    let ph = preds(func, h);
    if ph.len() != 2 || !ph.contains(&b) {
        return None;
    }
    let preheader = *ph.iter().find(|x| **x != b)?;

    let pterm = func.layout.last_inst(preheader)?;
    let ir::InstructionData::Jump { destination, .. } = dfg.insts[pterm] else {
        return None;
    };
    if destination.block(&dfg.value_lists) != h {
        return None;
    }
    let pargs: Vec<_> = destination.args(&dfg.value_lists).collect();
    if pargs.len() != 2 {
        return None;
    }
    let start = pargs[0].as_value()?;
    let init = pargs[1].as_value()?;

    let bterm = func.layout.last_inst(b)?;
    let ir::InstructionData::Jump { destination: bnext, .. } = dfg.insts[bterm] else {
        return None;
    };
    if bnext.block(&dfg.value_lists) != h {
        return None;
    }
    let bargs: Vec<_> = bnext.args(&dfg.value_lists).collect();
    if bargs.len() != 2 {
        return None;
    }
    let i2 = bargs[0].as_value()?;
    let acc2 = bargs[1].as_value()?;
    let (nop, na, nb) = binary(dfg, i2)?;
    if nop != Opcode::Iadd
        || !((dfg.resolve_aliases(na) == i && iconst_i64(dfg, nb) == Some(1))
            || (dfg.resolve_aliases(nb) == i && iconst_i64(dfg, na) == Some(1)))
    {
        return None;
    }
    let (aop, ax, ay) = binary(dfg, acc2)?;
    // Integer reductions only: `iadd` and the bitwise ops are associative and
    // exact, so lane-wise accumulation plus a horizontal fold gives the same
    // value the scalar chain would. `band` is excluded because its identity is
    // all-ones while the vector accumulator starts at zero.
    if !matches!(aop, Opcode::Iadd | Opcode::Bxor | Opcode::Bor) {
        return None;
    }

    let mut loads = Vec::new();
    for blk in chain.iter().copied() {
        for inst in func.layout.block_insts(blk) {
            if inst == bterm {
                continue;
            }
            let op = dfg.insts[inst].opcode();
            if op.is_call() || op.other_side_effects() || op.can_store() {
                return None;
            }
            if op.can_load() {
                loads.push(inst);
                continue;
            }
            if op.can_trap() {
                return None;
            }
        }
    }
    if loads.len() != 1 {
        return None;
    }
    let l = loads[0];
    let ir::InstructionData::Load { offset, flags, .. } = dfg.insts[l] else {
        return None;
    };
    if dfg.insts[l].opcode() != Opcode::Load {
        return None;
    }
    let fl = &func.dfg.mem_flags[flags];
    if !fl.notrap() || fl.explicit_endianness().is_some() {
        return None;
    }
    if i32::from(offset) != 0 || dfg.value_type(dfg.first_result(l)) != elem_ty {
        return None;
    }
    let lres = dfg.resolve_aliases(dfg.first_result(l));
    let accr = dfg.resolve_aliases(acc);
    let (oa, ob) = (dfg.resolve_aliases(ax), dfg.resolve_aliases(ay));
    if !((oa == accr && ob == lres) || (oa == lres && ob == accr)) {
        return None;
    }

    let addr = dfg.insts[l].arguments(&dfg.value_lists).first().copied()?;
    let (base, _hoff) = base_and_off(dfg, addr, i, shift, size)?;
    if !defined_outside(dfg, &func.layout, base, h, b)
        || !defined_outside(dfg, &func.layout, n_side, h, b)
    {
        return None;
    }

    // `acc` and the load result must be used only by `acc2`, and `acc2` only as
    // the back-edge argument, so the vector body reproduces exactly this update.
    let acc2r = dfg.resolve_aliases(acc2);
    let (mut acc_uses, mut l_uses, mut acc2_uses) = (0, 0, 0);
    for blk in chain.iter().copied() {
        for inst in func.layout.block_insts(blk) {
            if inst == bterm {
                continue;
            }
            for &a in dfg.insts[inst].arguments(&dfg.value_lists) {
                let r = dfg.resolve_aliases(a);
                if r == accr {
                    acc_uses += 1;
                }
                if r == lres {
                    l_uses += 1;
                }
                if r == acc2r {
                    acc2_uses += 1;
                }
            }
        }
    }
    if acc_uses != 1 || l_uses != 1 || acc2_uses != 0 {
        return None;
    }
    // The vector path re-enters `h` with (i, total) only; body results (`i2`,
    // `acc2`, the load, ...) are undefined outside the loop on that path, so
    // reject if any is read outside `{h} ∪ chain`.
    let mut loop_region: Vec<Block> = Vec::with_capacity(chain.len() + 1);
    loop_region.push(h);
    loop_region.extend(chain.iter().copied());
    if loop_value_escapes(func, &loop_region, &[]) {
        return None;
    }

    let n = match iconst_i64(dfg, n_side) {
        Some(c) if c > 0 && (c as u64) < u64::MAX / lanes.size() => Bound::Const(c),
        Some(_) => return None,
        None => Bound::Runtime(n_side),
    };

    Some(RPlan { h, preheader, n, base: dfg.resolve_aliases(base), start, init, lanes, op: aop })
}

/// Emit the reduction's combining operation on two same-typed values.
fn emit_reduce(cur: &mut FuncCursor<'_>, op: Opcode, a: Value, b: Value) -> Value {
    match op {
        Opcode::Bxor => cur.ins().bxor(a, b),
        Opcode::Bor => cur.ins().bor(a, b),
        _ => cur.ins().iadd(a, b),
    }
}

fn apply_reduction(func: &mut Function, p: RPlan) {
    let h = p.h;
    let vh = func.dfg.make_block();
    let vb = func.dfg.make_block();
    let red = func.dfg.make_block();
    func.layout.append_block(vh);
    func.layout.append_block(vb);
    func.layout.append_block(red);
    let vt = p.lanes.vec();
    let vh_i = func.dfg.append_block_param(vh, types::I64);
    let vh_a = func.dfg.append_block_param(vh, vt);
    let vb_i = func.dfg.append_block_param(vb, types::I64);
    let vb_a = func.dfg.append_block_param(vb, vt);
    let red_i = func.dfg.append_block_param(red, types::I64);
    let red_a = func.dfg.append_block_param(red, vt);

    let pterm = func.layout.last_inst(p.preheader).unwrap();
    func.layout.remove_inst(pterm);
    {
        let mut cur = FuncCursor::new(func).at_bottom(p.preheader);
        let zero = cur.ins().iconst(p.lanes.scalar(), 0);
        let zv = cur.ins().splat(vt, zero);
        cur.ins().jump(vh, &[p.start.into(), zv.into()]);
    }
    {
        let mut cur = FuncCursor::new(func).at_bottom(vh);
        let step = cur.ins().iconst(types::I64, p.lanes.per_vec());
        let nxt = cur.ins().iadd(vh_i, step);
        let n = match p.n {
            Bound::Const(c) => cur.ins().iconst(types::I64, c),
            Bound::Runtime(v) => v,
        };
        let no_wrap = cur.ins().icmp(IntCC::UnsignedGreaterThan, nxt, vh_i);
        let fits = cur.ins().icmp(IntCC::UnsignedLessThanOrEqual, nxt, n);
        let cond = cur.ins().band(no_wrap, fits);
        cur.ins().brif(cond, vb, &[vh_i.into(), vh_a.into()], red, &[vh_i.into(), vh_a.into()]);
    }
    {
        let mut cur = FuncCursor::new(func).at_bottom(vb);
        let shift = cur.ins().iconst(types::I64, p.lanes.shift());
        let off = cur.ins().ishl(vb_i, shift);
        let flags = MemFlagsData::new().with_notrap();
        let addr = cur.ins().iadd(p.base, off);
        let v = cur.ins().load(vt, flags, addr, Offset32::new(0));
        let acc2 = emit_reduce(&mut cur, p.op, vb_a, v);
        let step = cur.ins().iconst(types::I64, p.lanes.per_vec());
        let nxt = cur.ins().iadd(vb_i, step);
        cur.ins().jump(vh, &[nxt.into(), acc2.into()]);
    }
    {
        let slot =
            func.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 16, 4));
        let mut cur = FuncCursor::new(func).at_bottom(red);
        let flags = MemFlagsData::new().with_notrap();
        let addr = cur.ins().stack_addr(types::I64, slot, 0);
        cur.ins().store(flags, red_a, addr, Offset32::new(0));
        let scalar = p.lanes.scalar();
        let size = p.lanes.size() as i32;
        let mut sum = cur.ins().load(scalar, flags, addr, Offset32::new(0));
        for k in 1..p.lanes.per_vec() as i32 {
            let v = cur.ins().load(scalar, flags, addr, Offset32::new(k * size));
            sum = emit_reduce(&mut cur, p.op, sum, v);
        }
        // The vector accumulator started at the operation's identity (0), so
        // fold `init` in once here: `n < per_vec` (no vector iterations) then
        // yields exactly `init`, and the combine must use the same op as the
        // reduction (xor/or with a non-zero `init` differ from `+`).
        let total = emit_reduce(&mut cur, p.op, p.init, sum);
        cur.ins().jump(h, &[red_i.into(), total.into()]);
    }
}

/// A reduction lowered as a *bottom-tested* (rotated) loop, which is the shape
/// `Iterator::fold`/`sum` reach the backend in:
///
/// ```text
/// h(i, acc): <addr = base + i*size; load> ; jump b
/// b:         i2 = i + 1
///            acc2 = acc OP load
///            brif (i2 == n), exit(acc2), h(i2, acc2)
/// ```
///
/// Unlike [`match_reduction`] the header is not the test block, so the vector
/// prefix cannot reuse it as the scalar tail's entry point: it runs `per_vec`
/// lanes at a time, then either jumps `h` with the remaining tail (`i < n`) or
/// the exit block directly. The original loop is left untouched.
struct RPlanRot {
    h: Block,
    preheader: Block,
    exit: Block,
    n: Bound,
    base: Value,
    start: Value,
    init: Value,
    lanes: Lanes,
    op: Opcode,
}

fn match_reduction_rot(func: &Function, h: Block) -> Option<RPlanRot> {
    let dfg = &func.dfg;
    let hparams = dfg.block_params(h);
    if hparams.len() != 2 {
        return None;
    }
    let i = hparams[0];
    let acc = hparams[1];
    if dfg.value_type(i) != types::I64 {
        return None;
    }
    let elem_ty = dfg.value_type(acc);
    let lanes = Lanes::from_scalar(elem_ty)?;
    if !matches!(lanes, Lanes::U32 | Lanes::I64) {
        return None;
    }
    let (shift, size) = (lanes.shift(), lanes.size() as i64);

    // h must fall straight through to its latch.
    let hterm = func.layout.last_inst(h)?;
    let ir::InstructionData::Jump { destination: hd, .. } = dfg.insts[hterm] else {
        vdbg!("rot {:?}: header terminator is not a jump", h);
        return None;
    };
    let b = hd.block(&dfg.value_lists);
    if b == h || hd.args(&dfg.value_lists).count() != 0 {
        vdbg!("rot {:?}: header jump has args or self-target", h);
        return None;
    }
    if !dfg.block_params(b).is_empty() || preds(func, b) != [h] {
        vdbg!("rot {:?}: latch {:?} has params or extra preds {:?}", h, b, preds(func, b));
        return None;
    }
    // Latch: `brif (i2 == n), exit(acc2), h(i2, acc2)` (or the mirrored form).
    let bterm = func.layout.last_inst(b)?;
    let ir::InstructionData::Brif { arg: cond, blocks, .. } = dfg.insts[bterm] else {
        vdbg!("rot {:?}: latch terminator is not a brif", h);
        return None;
    };
    let b0 = blocks[0].block(&dfg.value_lists);
    let b1 = blocks[1].block(&dfg.value_lists);
    let (back, exit, back_is_true) = if b1 == h {
        (1usize, b0, false)
    } else if b0 == h {
        (0usize, b1, true)
    } else {
        return None;
    };
    let (cc, cx, cy) = icmp_parts(dfg, cond)?;
    // The loop runs while `i2 != n`: exit on `eq` (false-edge back edge) or
    // continue on `ne` (true-edge back edge). `<`/`>=` on `i2` would process a
    // different range, so they are rejected.
    match (cc, back_is_true) {
        (IntCC::Equal, false) | (IntCC::NotEqual, true) => {}
        _ => {
            vdbg!("rot {:?}: condition {:?} back_is_true={}", h, cc, back_is_true);
            return None;
        }
    }
    let back_args: Vec<_> = blocks[back].args(&dfg.value_lists).collect();
    if back_args.len() != 2 {
        return None;
    }
    let i2 = back_args[0].as_value()?;
    let acc2 = back_args[1].as_value()?;
    let i2r = dfg.resolve_aliases(i2);
    let n_side = if dfg.resolve_aliases(cx) == i2r {
        cy
    } else if dfg.resolve_aliases(cy) == i2r {
        cx
    } else {
        return None;
    };
    if dfg.value_type(n_side) != types::I64 {
        return None;
    }
    // `i2 = i + 1`
    let (nop, na, nb) = binary(dfg, i2)?;
    if nop != Opcode::Iadd
        || !((dfg.resolve_aliases(na) == i && iconst_i64(dfg, nb) == Some(1))
            || (dfg.resolve_aliases(nb) == i && iconst_i64(dfg, na) == Some(1)))
    {
        return None;
    }
    // `acc2 = acc OP load`
    let (aop, ax, ay) = binary(dfg, acc2)?;
    if !matches!(aop, Opcode::Iadd | Opcode::Bxor | Opcode::Bor) {
        return None;
    }
    // The exit arm carries exactly the accumulator, and the exit block takes
    // exactly that one parameter.
    let exit_args: Vec<_> = blocks[1 - back].args(&dfg.value_lists).collect();
    if exit_args.len() != 1 || dfg.block_params(exit).len() != 1 {
        return None;
    }
    if dfg.resolve_aliases(exit_args[0].as_value()?) != dfg.resolve_aliases(acc2) {
        return None;
    }
    // Scan h and b: exactly one load (the reduction operand), no side effects.
    let mut loads = Vec::new();
    for blk in [h, b] {
        for inst in func.layout.block_insts(blk) {
            if inst == bterm {
                continue;
            }
            let op = dfg.insts[inst].opcode();
            if op.is_call() || op.other_side_effects() || op.can_store() {
                return None;
            }
            if op.can_load() {
                loads.push(inst);
                continue;
            }
            if op.can_trap() {
                return None;
            }
        }
    }
    if loads.len() != 1 {
        return None;
    }
    let l = loads[0];
    let ir::InstructionData::Load { offset, flags, .. } = dfg.insts[l] else {
        return None;
    };
    if dfg.insts[l].opcode() != Opcode::Load {
        return None;
    }
    let fl = &func.dfg.mem_flags[flags];
    if !fl.notrap() || fl.explicit_endianness().is_some() {
        return None;
    }
    if i32::from(offset) != 0 || dfg.value_type(dfg.first_result(l)) != elem_ty {
        return None;
    }
    let lres = dfg.resolve_aliases(dfg.first_result(l));
    let accr = dfg.resolve_aliases(acc);
    let (oa, ob) = (dfg.resolve_aliases(ax), dfg.resolve_aliases(ay));
    if !((oa == accr && ob == lres) || (oa == lres && ob == accr)) {
        return None;
    }
    let addr = dfg.insts[l].arguments(&dfg.value_lists).first().copied()?;
    let (base, _hoff) = base_and_off(dfg, addr, i, shift, size)?;
    if !defined_outside(dfg, &func.layout, base, h, b)
        || !defined_outside(dfg, &func.layout, n_side, h, b)
    {
        return None;
    }
    // `acc` and the load result are used only by `acc2`; `acc2` is used only by
    // the two branch arguments.
    let acc2r = dfg.resolve_aliases(acc2);
    let (mut acc_uses, mut l_uses, mut acc2_uses) = (0, 0, 0);
    for blk in [h, b] {
        for inst in func.layout.block_insts(blk) {
            if inst == bterm {
                continue;
            }
            for &a in dfg.insts[inst].arguments(&dfg.value_lists) {
                let r = dfg.resolve_aliases(a);
                if r == accr {
                    acc_uses += 1;
                }
                if r == lres {
                    l_uses += 1;
                }
                if r == acc2r {
                    acc2_uses += 1;
                }
            }
        }
    }
    if acc_uses != 1 || l_uses != 1 || acc2_uses != 0 {
        vdbg!("rot {:?}: uses acc={} load={} acc2={}", h, acc_uses, l_uses, acc2_uses);
        return None;
    }
    // No loop-defined value may be read outside the loop — not even `acc2`.
    // The latch's exit argument is already inside the region, so forwarding
    // `acc2` from the latch to the exit parameter stays legal; only a direct
    // read of `acc2` (or any other body result) outside `{h, b}` is undefined
    // on the vector-only path.
    if loop_value_escapes(func, &[h, b], &[]) {
        return None;
    }
    // Preheader and its entry values.
    let ph = preds(func, h);
    if ph.len() != 2 || !ph.contains(&b) {
        return None;
    }
    let preheader = *ph.iter().find(|x| **x != b)?;
    let pterm = func.layout.last_inst(preheader)?;
    let ir::InstructionData::Jump { destination, .. } = dfg.insts[pterm] else {
        return None;
    };
    if destination.block(&dfg.value_lists) != h {
        return None;
    }
    let pargs: Vec<_> = destination.args(&dfg.value_lists).collect();
    if pargs.len() != 2 {
        return None;
    }
    let start = pargs[0].as_value()?;
    let init = pargs[1].as_value()?;

    let n = match iconst_i64(dfg, n_side) {
        Some(c) if c >= 0 && (c as u64) < u64::MAX / lanes.size() => Bound::Const(c),
        Some(_) => return None,
        None => Bound::Runtime(n_side),
    };
    vdbg!("rot MATCH {:?} latch={:?} exit={:?} op={:?}", h, b, exit, aop);
    Some(RPlanRot {
        h,
        preheader,
        exit,
        n,
        base: dfg.resolve_aliases(base),
        start,
        init,
        lanes,
        op: aop,
    })
}

fn apply_reduction_rot(func: &mut Function, p: RPlanRot) {
    let h = p.h;
    let vh = func.dfg.make_block();
    let vb = func.dfg.make_block();
    let red = func.dfg.make_block();
    func.layout.append_block(vh);
    func.layout.append_block(vb);
    func.layout.append_block(red);
    let vt = p.lanes.vec();
    let vh_i = func.dfg.append_block_param(vh, types::I64);
    let vh_a = func.dfg.append_block_param(vh, vt);
    let vb_i = func.dfg.append_block_param(vb, types::I64);
    let vb_a = func.dfg.append_block_param(vb, vt);
    let red_i = func.dfg.append_block_param(red, types::I64);
    let red_a = func.dfg.append_block_param(red, vt);

    let pterm = func.layout.last_inst(p.preheader).unwrap();
    func.layout.remove_inst(pterm);
    {
        let mut cur = FuncCursor::new(func).at_bottom(p.preheader);
        let zero = cur.ins().iconst(p.lanes.scalar(), 0);
        let zv = cur.ins().splat(vt, zero);
        let n = match p.n {
            Bound::Const(c) => cur.ins().iconst(types::I64, c),
            Bound::Runtime(v) => v,
        };
        // A bottom-tested loop runs its body even when `start >= n` (a
        // "negative" start that wraps to a huge unsigned value, or an
        // already-past-the-end start). The vector path would skip that
        // iteration, so route any such start to the original scalar header,
        // which reproduces the loop exactly.
        let mut skip = cur.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, p.start, n);
        if let Bound::Runtime(v) = p.n {
            // A runtime bound near `u64::MAX` would also wrap the vector
            // increment, so take the scalar path there too.
            let lim = (u64::MAX - p.lanes.per_vec() as u64) as i64;
            let limv = cur.ins().iconst(types::I64, lim);
            let big = cur.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, v, limv);
            skip = cur.ins().bor(skip, big);
        }
        cur.ins().brif(
            skip,
            h,
            &[p.start.into(), p.init.into()],
            vh,
            &[p.start.into(), zv.into()],
        );
    }
    {
        let mut cur = FuncCursor::new(func).at_bottom(vh);
        let step = cur.ins().iconst(types::I64, p.lanes.per_vec());
        let nxt = cur.ins().iadd(vh_i, step);
        let n = match p.n {
            Bound::Const(c) => cur.ins().iconst(types::I64, c),
            Bound::Runtime(v) => v,
        };
        let fits = cur.ins().icmp(IntCC::UnsignedLessThanOrEqual, nxt, n);
        cur.ins().brif(
            fits,
            vb,
            &[vh_i.into(), vh_a.into()],
            red,
            &[vh_i.into(), vh_a.into()],
        );
    }
    {
        let mut cur = FuncCursor::new(func).at_bottom(vb);
        let shift = cur.ins().iconst(types::I64, p.lanes.shift());
        let off = cur.ins().ishl(vb_i, shift);
        let flags = MemFlagsData::new().with_notrap();
        let addr = cur.ins().iadd(p.base, off);
        let v = cur.ins().load(vt, flags, addr, Offset32::new(0));
        let acc2 = emit_reduce(&mut cur, p.op, vb_a, v);
        let step = cur.ins().iconst(types::I64, p.lanes.per_vec());
        let nxt = cur.ins().iadd(vb_i, step);
        cur.ins().jump(vh, &[nxt.into(), acc2.into()]);
    }
    {
        let slot =
            func.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 16, 4));
        let mut cur = FuncCursor::new(func).at_bottom(red);
        let flags = MemFlagsData::new().with_notrap();
        let addr = cur.ins().stack_addr(types::I64, slot, 0);
        cur.ins().store(flags, red_a, addr, Offset32::new(0));
        let scalar = p.lanes.scalar();
        let size = p.lanes.size() as i32;
        let mut sum = cur.ins().load(scalar, flags, addr, Offset32::new(0));
        for k in 1..p.lanes.per_vec() as i32 {
            let v = cur.ins().load(scalar, flags, addr, Offset32::new(k * size));
            sum = emit_reduce(&mut cur, p.op, sum, v);
        }
        let total = emit_reduce(&mut cur, p.op, p.init, sum);
        // Only the unconsumed tail continues the scalar loop; a fully consumed
        // trip count exits directly (the loop is do-while, so it must not be
        // re-entered with `i == n`).
        let n = match p.n {
            Bound::Const(c) => cur.ins().iconst(types::I64, c),
            Bound::Runtime(v) => v,
        };
        let more = cur.ins().icmp(IntCC::UnsignedLessThan, red_i, n);
        cur.ins().brif(
            more,
            h,
            &[red_i.into(), total.into()],
            p.exit,
            &[total.into()],
        );
    }
}

/// Arguments for an edge back to the header: the induction variable, then the
/// invariant parameters it must forward unchanged.
fn header_args(p: &Plan, i: Value) -> Vec<ir::BlockArg> {
    let mut args: Vec<ir::BlockArg> = Vec::with_capacity(1 + p.extra.len());
    args.push(i.into());
    args.extend(p.extra.iter().map(|&e| ir::BlockArg::Value(e)));
    args
}

fn apply(func: &mut Function, p: Plan) {
    let h = p.h;
    let g = func.dfg.make_block();
    let vh = func.dfg.make_block();
    let vb = func.dfg.make_block();
    func.layout.append_block(g);
    func.layout.append_block(vh);
    func.layout.append_block(vb);
    let vh_i = func.dfg.append_block_param(vh, types::I64);
    let vb_i = func.dfg.append_block_param(vb, types::I64);
    let mut vbound: Option<Value> = None;
    let mut vother: Option<Value> = None;
    let vt = p.lanes.vec();
    let is_shift = matches!(p.op, Opcode::Ishl | Opcode::Ushr | Opcode::Sshr);

    let pterm = func.layout.last_inst(p.preheader).unwrap();
    func.layout.remove_inst(pterm);
    {
        let mut cur = FuncCursor::new(func).at_bottom(p.preheader);
        cur.ins().jump(g, &[]);
    }

    // An in-place update (`dst` base == a source base) touches the same address
    // for each index, so it needs no overlap guard.
    let pc_res = p.base_c;
    let mut srcs: Vec<Value> = Vec::new();
    if p.base_a != pc_res {
        srcs.push(p.base_a);
    }
    if let Rhs::Mem(bb) = p.rhs {
        if func.dfg.resolve_aliases(bb) != pc_res {
            srcs.push(bb);
        }
    }
    let lens_vals: Vec<(Value, Option<i64>)> = p
        .lens
        .iter()
        .map(|&l| {
            let lv = func.dfg.resolve_aliases(l);
            (lv, iconst_i64(&func.dfg, lv))
        })
        .collect();
    {
        let mut cur = FuncCursor::new(func).at_bottom(g);
        // Broadcast a constant/scalar operand once here, not once per chunk.
        vother = match p.rhs {
            Rhs::IntConst(c) if !is_shift => {
                let kc = cur.ins().iconst(p.lanes.scalar(), c);
                Some(cur.ins().splat(vt, kc))
            }
            Rhs::FConst { bits, is_f32 } if !is_shift => {
                let fc = if is_f32 {
                    cur.ins().f32const(Ieee32::with_bits(bits as u32))
                } else {
                    cur.ins().f64const(Ieee64::with_bits(bits))
                };
                Some(cur.ins().splat(vt, fc))
            }
            Rhs::Scalar(v) if !is_shift => Some(cur.ins().splat(vt, v)),
            _ => None,
        };
        // Bounds checks are hoisted out of the vector body by clamping the
        // vector loop to `min(n, len...)`; the checked scalar loop keeps the
        // original panic behaviour for the tail.
        let mut sb = match p.n {
            Bound::Const(c) => cur.ins().iconst(types::I64, c),
            Bound::Runtime(v) => v,
        };
        for &(lv, c) in &lens_vals {
            let l = match c {
                Some(c) => cur.ins().iconst(types::I64, c),
                None => lv,
            };
            sb = cur.ins().umin(sb, l);
        }
        vbound = Some(sb);
        if srcs.is_empty() {
            // In-place: no other buffer can overlap this one.
            cur.ins().jump(vh, &[p.init.into()]);
        } else {
            let size = cur.ins().iconst(types::I64, p.lanes.size() as i64);
            // Only [start, bound) is touched; using the whole range would bail
            // out when just the untouched prefix overlaps another buffer.
            let span = cur.ins().isub(sb, p.init);
            let lbytes = cur.ins().imul(span, size);
            let pc = p.base_c;
            let mut ov = None;
            for src in srcs {
                let d1 = cur.ins().isub(pc, src);
                let o1 = cur.ins().icmp(IntCC::UnsignedLessThan, d1, lbytes);
                let d2 = cur.ins().isub(src, pc);
                let o2 = cur.ins().icmp(IntCC::UnsignedLessThan, d2, lbytes);
                let o = cur.ins().bor(o1, o2);
                ov = Some(match ov {
                    Some(prev) => cur.ins().bor(prev, o),
                    None => o,
                });
            }
            let ov = ov.unwrap();
            // `n*size` is only a faithful span when n < u64::MAX/size; for a
            // larger runtime n the multiply wraps, so fall back to scalar.
            let lim = cur.ins().iconst(types::I64, (u64::MAX / p.lanes.size()) as i64);
            let big = cur.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, span, lim);
            let ov = cur.ins().bor(ov, big);
            let back = header_args(&p, p.init);
            cur.ins().brif(ov, h, &back, vh, &[p.init.into()]);
        }
    }

    {
        let mut cur = FuncCursor::new(func).at_bottom(vh);
        let step = cur.ins().iconst(types::I64, p.lanes.per_vec());
        let nxt = cur.ins().iadd(vh_i, step);
        let n = vbound.unwrap();
        // `nxt` wraps for a start near u64::MAX (e.g. `usize::MAX` with a small
        // n), which would falsely satisfy `nxt <= n`; require a non-wrapping
        // increment as well as a complete vector.
        let no_wrap = cur.ins().icmp(IntCC::UnsignedGreaterThan, nxt, vh_i);
        let fits = cur.ins().icmp(IntCC::UnsignedLessThanOrEqual, nxt, n);
        let cond = cur.ins().band(no_wrap, fits);
        let back = header_args(&p, vh_i);
        cur.ins().brif(cond, vb, &[vh_i.into()], h, &back);
    }

    {
        let mut cur = FuncCursor::new(func).at_bottom(vb);
        let shift = cur.ins().iconst(types::I64, p.lanes.shift());
        let off = cur.ins().ishl(vb_i, shift);
        let vt = p.lanes.vec();
        let vload = p.load_lanes.vec();
        let flags = MemFlagsData::new().with_notrap();
        let addr_a = cur.ins().iadd(p.base_a, off);
        let raw_a = cur.ins().load(vload, flags, addr_a, Offset32::new(0));
        let va = if p.load_lanes == p.lanes {
            raw_a
        } else {
            cur.ins().bitcast(vt, MemFlagsData::new(), raw_a)
        };
        let other = if matches!(p.op, Opcode::Ishl | Opcode::Ushr | Opcode::Sshr) {
            // Shift counts are scalar-only (`iB` operand); the x64 lowering
            // masks them exactly like the scalar path.
            match p.rhs {
                Rhs::IntConst(c) => cur.ins().iconst(p.lanes.scalar(), c),
                Rhs::Scalar(v) => v,
                _ => unreachable!("matcher restricts shift counts"),
            }
        } else {
            match p.rhs {
                Rhs::Mem(bb) => {
                    let addr_b = cur.ins().iadd(bb, off);
                    let raw_b = cur.ins().load(vload, flags, addr_b, Offset32::new(0));
                    if p.load_lanes == p.lanes {
                        raw_b
                    } else {
                        cur.ins().bitcast(vt, MemFlagsData::new(), raw_b)
                    }
                }
                Rhs::Double => va,
                // Constant/scalar operands are broadcast once in the guard.
                _ => vother.expect("broadcast operand hoisted in the guard"),
            }
        };
        let combined = match p.op {
            Opcode::Bxor => cur.ins().bxor(va, other),
            Opcode::Band => cur.ins().band(va, other),
            Opcode::Bor => cur.ins().bor(va, other),
            Opcode::Iadd => cur.ins().iadd(va, other),
            Opcode::Isub => cur.ins().isub(va, other),
            Opcode::Ishl => cur.ins().ishl(va, other),
            Opcode::Ushr => cur.ins().ushr(va, other),
            Opcode::Sshr => cur.ins().sshr(va, other),
            Opcode::Imul => cur.ins().imul(va, other),
            Opcode::Umin => cur.ins().umin(va, other),
            Opcode::Umax => cur.ins().umax(va, other),
            Opcode::Smin => cur.ins().smin(va, other),
            Opcode::Smax => cur.ins().smax(va, other),
            Opcode::Fadd => cur.ins().fadd(va, other),
            Opcode::Fsub => cur.ins().fsub(va, other),
            Opcode::Fmul => cur.ins().fmul(va, other),
            Opcode::Fdiv => cur.ins().fdiv(va, other),
            _ => unreachable!(),
        };
        let val = match p.k {
            Some(k) => {
                let kc = cur.ins().iconst(types::I32, k);
                let kv = cur.ins().splat(types::I32X4, kc);
                cur.ins().imul(combined, kv)
            }
            None => combined,
        };
        let addr_c = cur.ins().iadd(p.base_c, off);
        cur.ins().store(flags, val, addr_c, Offset32::new(0));
        let step = cur.ins().iconst(types::I64, p.lanes.per_vec());
        let nxt = cur.ins().iadd(vb_i, step);
        cur.ins().jump(vh, &[nxt.into()]);
    }
}

fn binary(dfg: &DataFlowGraph, v: Value) -> Option<(Opcode, Value, Value)> {
    let v = dfg.resolve_aliases(v);
    let ValueDef::Result(inst, _) = dfg.value_def(v) else { return None };
    let ir::InstructionData::Binary { opcode, args, .. } = dfg.insts[inst] else { return None };
    Some((opcode, args[0], args[1]))
}

fn icmp_parts(dfg: &DataFlowGraph, v: Value) -> Option<(IntCC, Value, Value)> {
    let v = dfg.resolve_aliases(v);
    let ValueDef::Result(inst, _) = dfg.value_def(v) else { return None };
    let ir::InstructionData::IntCompare { opcode: Opcode::Icmp, cond, args, .. } = dfg.insts[inst]
    else {
        return None;
    };
    Some((cond, args[0], args[1]))
}

fn iconst_i64(dfg: &DataFlowGraph, v: Value) -> Option<i64> {
    let v = dfg.resolve_aliases(v);
    let ValueDef::Result(inst, _) = dfg.value_def(v) else { return None };
    let ir::InstructionData::UnaryImm { opcode: Opcode::Iconst, imm, .. } = dfg.insts[inst] else {
        return None;
    };
    Some(imm.bits())
}

fn fconst_bits(dfg: &DataFlowGraph, v: Value) -> Option<(u64, bool)> {
    let v = dfg.resolve_aliases(v);
    let ValueDef::Result(inst, _) = dfg.value_def(v) else { return None };
    match dfg.insts[inst] {
        ir::InstructionData::UnaryIeee32 { imm, .. } => Some((imm.bits() as u64, true)),
        ir::InstructionData::UnaryIeee64 { imm, .. } => Some((imm.bits(), false)),
        _ => None,
    }
}

fn is_commutative(op: Opcode) -> bool {
    matches!(
        op,
        Opcode::Bxor
            | Opcode::Band
            | Opcode::Bor
            | Opcode::Iadd
            | Opcode::Imul
            | Opcode::Fadd
            | Opcode::Fmul
            | Opcode::Umin
            | Opcode::Umax
            | Opcode::Smin
            | Opcode::Smax
    )
}

fn base_and_off(
    dfg: &DataFlowGraph,
    addr: Value,
    i: Value,
    shift: i64,
    size: i64,
) -> Option<(Value, Value)> {
    let (op, x, y) = binary(dfg, addr)?;
    if op != Opcode::Iadd {
        return None;
    }
    for (base, off) in [(x, y), (y, x)] {
        if scaled_of(dfg, off, i, shift, size).is_some() {
            return Some((base, off));
        }
    }
    None
}

fn scaled_of(dfg: &DataFlowGraph, v: Value, i: Value, shift: i64, size: i64) -> Option<()> {
    // `base + i` with no scaling (byte elements, shift 0).
    if shift == 0 && dfg.resolve_aliases(v) == i {
        return Some(());
    }
    let (op, a, b) = binary(dfg, v)?;
    match op {
        // `i << shift` only: the shifted value must be `i` (reject `shift << i`).
        Opcode::Ishl if dfg.resolve_aliases(a) == i && iconst_i64(dfg, b) == Some(shift) => {
            Some(())
        }
        // `i * size` is commutative.
        Opcode::Imul
            if (dfg.resolve_aliases(a) == i && iconst_i64(dfg, b) == Some(size))
                || (dfg.resolve_aliases(b) == i && iconst_i64(dfg, a) == Some(size)) =>
        {
            Some(())
        }
        // `i + i` == `i * 2` (u16 addressing).
        Opcode::Iadd
            if size == 2 && dfg.resolve_aliases(a) == i && dfg.resolve_aliases(b) == i =>
        {
            Some(())
        }
        _ => None,
    }
}

fn jumps_to(func: &Function, from: Block, target: Block) -> bool {
    let Some(t) = func.layout.last_inst(from) else { return false };
    if let ir::InstructionData::Jump { destination, .. } = func.dfg.insts[t] {
        destination.block(&func.dfg.value_lists) == target
    } else {
        false
    }
}

fn preds(func: &Function, target: Block) -> Vec<Block> {
    let mut out = Vec::new();
    for b in func.layout.blocks() {
        if let Some(t) = func.layout.last_inst(b) {
            for d in func.dfg.insts[t]
                .branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables)
            {
                if d.block(&func.dfg.value_lists) == target {
                    out.push(b);
                }
            }
        }
    }
    out
}

/// Follow a straight-line body chain from `start` back to `h`. Every block must
/// have exactly one predecessor (the previous chain block, or `h` for the first),
/// no block parameters, and end in an argument-less `jump`; the final block jumps
/// to `h`. Returns the chain (`start` .. last, excluding `h`), or None.
/// Like [`body_chain`], but tolerates the bounds checks rustc emits for slice
/// indexing: a `brif` on `i < len` whose other edge traps. The safe edge must
/// continue the chain and the length is recorded so the vector loop can stop
/// before the first possibly out-of-bounds index.
fn body_chain_checked(
    func: &Function,
    start: Block,
    h: Block,
) -> Option<(Vec<Block>, Vec<Value>)> {
    let dfg = &func.dfg;
    let params = dfg.block_params(h);
    if params.is_empty() {
        return None;
    }
    let i = params[0];
    let mut chain: Vec<Block> = Vec::new();
    let mut lens: Vec<Value> = Vec::new();
    let mut cur = start;
    let mut expect_pred = h;
    loop {
        if chain.len() > 24 || cur == h {
            vdbg!("chain: too long or closed at {:?}", cur);
            return None;
        }
        if !dfg.block_params(cur).is_empty() {
            vdbg!("chain: {:?} has params", cur);
            return None;
        }
        let Some(t) = func.layout.last_inst(cur) else {
            vdbg!("chain: {:?} has no terminator", cur);
            return None;
        };
        if !matches!(
            dfg.insts[t],
            ir::InstructionData::Jump { .. } | ir::InstructionData::Brif { .. }
        ) {
            vdbg!("chain: {:?} terminator is {:?}", cur, dfg.insts[t].opcode());
            return None;
        }
        let q = preds(func, cur);
        if q.len() != 1 || q[0] != expect_pred {
            vdbg!("chain: {:?} preds {:?} != [{:?}]", cur, q, expect_pred);
            return None;
        }
        chain.push(cur);
        match &dfg.insts[t] {
            ir::InstructionData::Jump { destination, .. } => {
                let nxt = destination.block(&dfg.value_lists);
                if nxt == h {
                    return Some((chain, lens));
                }
                if destination.args(&dfg.value_lists).count() != 0 {
                    vdbg!("chain: {:?} jump carries args", cur);
                    return None;
                }
                expect_pred = cur;
                cur = nxt;
            }
            ir::InstructionData::Brif { arg: cond, blocks, .. } => {
                let Some((len, safe_true)) = check_len(dfg, *cond, i) else {
                    vdbg!("chain: {:?} brif is not a bounds check", cur);
                    return None;
                };
                if blocks[0].args(&dfg.value_lists).count() != 0
                    || blocks[1].args(&dfg.value_lists).count() != 0
                {
                    vdbg!("chain: {:?} brif carries args", cur);
                    return None;
                }
                let b0 = blocks[0].block(&dfg.value_lists);
                let b1 = blocks[1].block(&dfg.value_lists);
                let (safe, panic) = if safe_true { (b0, b1) } else { (b1, b0) };
                if safe == h || !is_panic_block(func, panic) {
                    vdbg!("chain: {:?} safe={:?} panic={:?} not a panic block", cur, safe, panic);
                    return None;
                }
                lens.push(len);
                expect_pred = cur;
                cur = safe;
            }
            _ => return None,
        }
    }
}

/// `cond` as an in-bounds test on `i`: the length and whether the true edge is
/// the in-bounds one. Only strict `<` forms (`i < len`, `len > i`, `i >= len`,
/// `len <= i`); `<=` would not exclude `i == len`.
fn check_len(dfg: &DataFlowGraph, cond: Value, i: Value) -> Option<(Value, bool)> {
    let (cc, a, b) = icmp_parts(dfg, cond)?;
    let a = dfg.resolve_aliases(a);
    let b = dfg.resolve_aliases(b);
    let i = dfg.resolve_aliases(i);
    if a == i {
        match cc {
            IntCC::UnsignedLessThan => Some((b, true)),
            IntCC::UnsignedGreaterThanOrEqual => Some((b, false)),
            _ => None,
        }
    } else if b == i {
        match cc {
            IntCC::UnsignedGreaterThan => Some((a, true)),
            IntCC::UnsignedLessThanOrEqual => Some((a, false)),
            _ => None,
        }
    } else {
        None
    }
}

/// The header may be re-run once per iteration in the scalar loop; the vector
/// prefix skips those executions, so the header must be effect-free.
fn header_is_pure(func: &Function, h: Block, term: Inst) -> bool {
    for inst in func.layout.block_insts(h) {
        if inst == term {
            continue;
        }
        let op = func.dfg.insts[inst].opcode();
        if op.is_call()
            || op.can_load()
            || op.can_store()
            || op.can_trap()
            || op.other_side_effects()
        {
            return false;
        }
    }
    true
}

fn is_panic_block(func: &Function, b: Block) -> bool {
    func.layout
        .block_insts(b)
        .any(|inst| func.dfg.insts[inst].opcode() == Opcode::Trap)
}

fn body_chain(func: &Function, start: Block, h: Block) -> Option<Vec<Block>> {
    let dfg = &func.dfg;
    let mut chain: Vec<Block> = Vec::new();
    let mut cur = start;
    let mut expect_pred = h;
    loop {
        if chain.len() > 16 || cur == h {
            return None;
        }
        if !dfg.block_params(cur).is_empty() {
            return None;
        }
        let p = preds(func, cur);
        if p.len() != 1 || p[0] != expect_pred {
            return None;
        }
        let t = func.layout.last_inst(cur)?;
        let ir::InstructionData::Jump { destination, .. } = dfg.insts[t] else {
            return None; // brif / return / call: not a straight-line body
        };
        let q = preds(func, cur);
        if q.len() != 1 || q[0] != expect_pred {
            return None;
        }
        chain.push(cur);
        let nxt = destination.block(&dfg.value_lists);
        if nxt == h {
            return Some(chain);
        }
        if destination.args(&dfg.value_lists).count() != 0 {
            return None;
        }
        expect_pred = cur;
        cur = nxt;
    }
}

fn defined_outside_chain(
    dfg: &DataFlowGraph,
    layout: &Layout,
    v: Value,
    h: Block,
    chain: &[Block],
) -> bool {
    let v = dfg.resolve_aliases(v);
    let inside = |blk: Block| blk == h || chain.contains(&blk);
    match dfg.value_def(v) {
        ValueDef::Result(inst, _) => match layout.inst_block(inst) {
            Some(blk) => !inside(blk),
            None => true,
        },
        ValueDef::Param(blk, _) => !inside(blk),
        _ => true,
    }
}

fn defined_outside(dfg: &DataFlowGraph, layout: &Layout, v: Value, h: Block, b: Block) -> bool {
    let v = dfg.resolve_aliases(v);
    match dfg.value_def(v) {
        ValueDef::Result(inst, _) => match layout.inst_block(inst) {
            Some(blk) => blk != h && blk != b,
            None => true,
        },
        ValueDef::Param(blk, _) => blk != h && blk != b,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build `entry -> header(i) -> body -> exit`, with `inner` defined in the
    /// body. `exit` either reads `inner` directly (escape) or not.
    fn loop_with_body_value(exit_reads_inner: bool) -> Function {
        let mut func = Function::new();
        let entry = func.dfg.make_block();
        let header = func.dfg.make_block();
        let body = func.dfg.make_block();
        let exit = func.dfg.make_block();

        let mut cur = FuncCursor::new(&mut func);
        cur.insert_block(entry);
        let zero = cur.ins().iconst(types::I64, 0);
        cur.ins().jump(header, &[zero.into()]);

        cur.insert_block(header);
        let i = cur.func.dfg.append_block_param(header, types::I64);
        let k = cur.ins().iconst(types::I64, 8);
        let c = cur.ins().icmp(IntCC::UnsignedLessThan, i, k);
        cur.ins().brif(c, body, &[], exit, &[]);

        cur.insert_block(body);
        let one = cur.ins().iconst(types::I64, 1);
        let inner = cur.ins().iadd(i, one);
        cur.ins().jump(header, &[inner.into()]);

        cur.insert_block(exit);
        if exit_reads_inner {
            cur.ins().return_(&[inner]);
        } else {
            cur.ins().return_(&[]);
        }
        drop(cur);
        func
    }

    /// A value defined inside the loop region and read from outside it must be
    /// reported: the vector-only path would not define it.
    #[test]
    fn loop_value_escapes_reports_a_direct_outside_read() {
        let func = loop_with_body_value(true);
        let blocks: Vec<Block> = func.layout.blocks().collect();
        // entry, header, body, exit in layout order.
        assert!(
            loop_value_escapes(&func, &blocks[1..3], &[]),
            "a body-defined value read outside the loop must be reported"
        );
    }

    /// The same value used only inside the region is not reported.
    #[test]
    fn loop_value_escapes_ignores_region_internal_uses() {
        let func = loop_with_body_value(false);
        let blocks: Vec<Block> = func.layout.blocks().collect();
        assert!(
            !loop_value_escapes(&func, &blocks[1..3], &[]),
            "a value used only inside the loop must not be reported"
        );
    }
}

#[cfg(test)]
mod rot_tests {
    use super::*;

    /// `entry -> h(i, acc) -> b -> brif(i2 != n) -> h / exit(x)`; the exit either
    /// returns its own parameter `x` (legal) or reads `acc2` directly (illegal on
    /// the vector-only path).
    fn rotated_sum(exit_reads_acc2: bool) -> (Function, Block) {
        let mut func = Function::new();
        let entry = func.dfg.make_block();
        let h = func.dfg.make_block();
        let b = func.dfg.make_block();
        let exit = func.dfg.make_block();
        let slot =
            func.create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 64, 0));
        let flags = MemFlagsData::new().with_notrap();

        let mut cur = FuncCursor::new(&mut func);
        cur.insert_block(entry);
        let base = cur.ins().stack_addr(types::I64, slot, 0);
        let n = cur.ins().iconst(types::I64, 8);
        let z64 = cur.ins().iconst(types::I64, 0);
        let z32 = cur.ins().iconst(types::I32, 0);
        cur.ins().jump(h, &[z64.into(), z32.into()]);

        cur.insert_block(h);
        let i = cur.func.dfg.append_block_param(h, types::I64);
        let acc = cur.func.dfg.append_block_param(h, types::I32);
        cur.ins().jump(b, &[]);

        cur.insert_block(b);
        let sh = cur.ins().iconst(types::I64, 2);
        let off = cur.ins().ishl(i, sh);
        let addr = cur.ins().iadd(base, off);
        let v = cur.ins().load(types::I32, flags, addr, crate::ir::immediates::Offset32::new(0));
        let acc2 = cur.ins().iadd(acc, v);
        let one = cur.ins().iconst(types::I64, 1);
        let i2 = cur.ins().iadd(i, one);
        let c = cur.ins().icmp(IntCC::NotEqual, i2, n);
        cur.ins().brif(c, h, &[i2.into(), acc2.into()], exit, &[acc2.into()]);

        cur.insert_block(exit);
        let x = cur.func.dfg.append_block_param(exit, types::I32);
        if exit_reads_acc2 {
            cur.ins().return_(&[acc2]);
        } else {
            cur.ins().return_(&[x]);
        }
        drop(cur);
        (func, h)
    }

    #[test]
    fn rotated_reduction_is_matched() {
        let (func, h) = rotated_sum(false);
        assert!(
            match_reduction_rot(&func, h).is_some(),
            "the baseline rotated sum should match"
        );
    }

    #[test]
    fn rotated_reduction_with_direct_acc2_read_is_rejected() {
        let (func, h) = rotated_sum(true);
        assert!(
            match_reduction_rot(&func, h).is_none(),
            "a direct read of acc2 outside the loop must be rejected"
        );
    }
}
