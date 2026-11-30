//! Block-local redundant-load elimination and store-to-load forwarding keyed on
//! `(address value, byte offset, type)`.
//!
//! The egraph alias analysis tracks the last store **per alias region (per base
//! address)**, so a store to `p+0` resets the region's `last_store` and a later
//! `load p+16` cannot be matched against an earlier `load p+16` even though the
//! intervening stores touch disjoint bytes. That leaves every `self.vN = self.vN
//! op self.vM` round (SipHash's `Hasher::write`, `slice::sort`'s partition)
//! reloading its state from memory after each store.
//!
//! This pass is strictly finer for the block-local case: within one block, an
//! access to `(A, off, ty)` is forwarded to the most recent access with the
//! exact same `(A, off, ty)` when no intervening store can alias it. It is
//! conservative — a store through a *different* address value, an opaque store,
//! a call or a fence clears every fact — so it only ever removes a load whose
//! value is provably still in memory. Blocks are independent, so no dominator or
//! PHI machinery is needed; within a block the source definition always
//! dominates the load.

use rakit_codegen::ir::{self, InstructionData, Opcode};

use crate::pass::{Pass, PassCtx};

pub struct BlockMemForwardPass;

impl Pass for BlockMemForwardPass {
    fn name(&self) -> &'static str {
        "block_mem_forward"
    }

    fn run(&mut self, pctx: &mut PassCtx<'_>) -> bool {
        let func = &mut pctx.ctx.func;
        let blocks: Vec<ir::Block> = func.layout.blocks().collect();
        let mut changed = false;
        for block in blocks {
            changed |= forward_block(func, block);
        }
        changed
    }
}

/// A known value at an exact location: `(address value, byte offset, type)`.
type Loc = (ir::Value, i64, ir::Type);

fn forward_block(func: &mut ir::Function, block: ir::Block) -> bool {
    let mut known: Vec<(Loc, ir::Value)> = Vec::new();
    let insts: Vec<ir::Inst> = func.layout.block_insts(block).collect();
    let mut changed = false;

    for inst in insts {
        let opcode = func.dfg.insts[inst].opcode();

        // Loads and stores are handled explicitly; everything else that can
        // write memory (or is opaque) invalidates every fact.
        let is_load = matches!(
            func.dfg.insts[inst],
            InstructionData::Load { .. } | InstructionData::LoadNoOffset { .. }
        );
        let is_store = matches!(
            func.dfg.insts[inst],
            InstructionData::Store { .. } | InstructionData::StoreNoOffset { .. }
        );

        if !is_load && !is_store {
            if clobbers_memory(opcode) {
                known.clear();
            }
            continue;
        }

        let Some((addr, off, ty)) = addr_off_ty(func, inst) else {
            // A memory access with an address we cannot model: a store may write
            // anywhere, a load cannot be forwarded. A store invalidates all.
            if is_store {
                known.clear();
            }
            continue;
        };
        let addr = func.dfg.resolve_aliases(addr);
        let (addr, off) = canon_addr(func, addr, off);

        if is_load {
            // A volatile read (`volatile_load` emits a trapping load) must not be
            // replaced with a cached value.
            if !load_is_notrap(func, inst) {
                continue;
            }
            if let Some(&(_, v)) = known.iter().find(|(loc, _)| *loc == (addr, off, ty)) {
                let results = func.dfg.inst_results(inst);
                if results.len() == 1 {
                    let result = results[0];
                    func.dfg.detach_inst_results(inst);
                    func.dfg.change_to_alias(result, v);
                    func.layout.remove_inst(inst);
                    changed = true;
                }
                continue;
            }
            if let Some(&result) = func.dfg.inst_results(inst).first() {
                known.push(((addr, off, ty), result));
            }
        } else {
            // Only a non-volatile store is a sound forward source.
            if !store_is_notrap(func, inst) {
                known.clear();
                continue;
            }
            let Some(&stored) = func.dfg.insts[inst].arguments(&func.dfg.value_lists).first() else {
                known.clear();
                continue;
            };
            let size = i64::from(ty.bytes());
            // Any store through a different address value could alias this one, so
            // it drops every fact for other addresses; for the same address only
            // overlapping byte ranges are invalidated.
            known.retain(|((a, o, t), _)| {
                *a == addr && !ranges_overlap(*o, i64::from(t.bytes()), off, size)
            });
            known.push(((addr, off, ty), stored));
        }
    }

    changed
}

/// Whether a byte range `[o, o+sz)` overlaps `[off, off+size)`.
fn ranges_overlap(o: i64, sz: i64, off: i64, size: i64) -> bool {
    o < off + size && off < o + sz
}

/// Fold `iadd(base, iconst)` chains into a `(base value, byte offset)` so that
/// `load (iadd(v0, 16))` and `store (v0, offset 16)` key the same location. The
/// egraph folds these addressing modes into instruction offsets later; before it
/// runs the offset lives in the address value, so without this every access to a
/// field gets its own base and nothing matches.
fn canon_addr(func: &ir::Function, addr: ir::Value, off: i64) -> (ir::Value, i64) {
    let mut addr = func.dfg.resolve_aliases(addr);
    let mut off = off;
    for _ in 0..8 {
        let ir::ValueDef::Result(inst, 0) = func.dfg.value_def(addr) else { break };
        let InstructionData::Binary { opcode: Opcode::Iadd, .. } = &func.dfg.insts[inst] else {
            break;
        };
        let args = func.dfg.insts[inst].arguments(&func.dfg.value_lists);
        let (Some(&a), Some(&b)) = (args.first(), args.get(1)) else { break };
        if let Some(c) = const_i64(func, b) {
            addr = func.dfg.resolve_aliases(a);
            off += c;
        } else if let Some(c) = const_i64(func, a) {
            addr = func.dfg.resolve_aliases(b);
            off += c;
        } else {
            break;
        }
    }
    (addr, off)
}

fn const_i64(func: &ir::Function, v: ir::Value) -> Option<i64> {
    let v = func.dfg.resolve_aliases(v);
    let ir::ValueDef::Result(inst, 0) = func.dfg.value_def(v) else { return None };
    match &func.dfg.insts[inst] {
        InstructionData::UnaryImm { opcode: Opcode::Iconst, imm, .. } => Some(imm.bits()),
        _ => None,
    }
}

fn clobbers_memory(opcode: Opcode) -> bool {
    opcode.can_store()
        || opcode.other_side_effects()
        || matches!(
            opcode,
            Opcode::Call
                | Opcode::CallIndirect
                | Opcode::TryCall
                | Opcode::TryCallIndirect
                | Opcode::AtomicRmw
                | Opcode::AtomicCas
                | Opcode::AtomicLoad
                | Opcode::AtomicStore
                | Opcode::Fence
        )
}

/// `(address value, byte offset, access type)` for a plain `Load`/`Store`.
fn addr_off_ty(func: &ir::Function, inst: ir::Inst) -> Option<(ir::Value, i64, ir::Type)> {
    let dfg = &func.dfg;
    match &dfg.insts[inst] {
        InstructionData::Load { arg, offset, .. } => {
            let ty = dfg.value_type(*dfg.inst_results(inst).first()?);
            Some((*arg, i64::from(*offset), ty))
        }
        InstructionData::LoadNoOffset { arg, .. } => {
            let ty = dfg.value_type(*dfg.inst_results(inst).first()?);
            Some((*arg, 0, ty))
        }
        InstructionData::Store { offset, .. } => {
            let a = dfg.insts[inst].arguments(&dfg.value_lists);
            let ty = dfg.value_type(*a.first()?);
            Some((*a.get(1)?, i64::from(*offset), ty))
        }
        InstructionData::StoreNoOffset { .. } => {
            let a = dfg.insts[inst].arguments(&dfg.value_lists);
            let ty = dfg.value_type(*a.first()?);
            Some((*a.get(1)?, 0, ty))
        }
        _ => None,
    }
}

fn load_is_notrap(func: &ir::Function, inst: ir::Inst) -> bool {
    match &func.dfg.insts[inst] {
        InstructionData::Load { flags, .. } | InstructionData::LoadNoOffset { flags, .. } => {
            func.dfg.mem_flags[*flags].notrap()
        }
        _ => false,
    }
}

fn store_is_notrap(func: &ir::Function, inst: ir::Inst) -> bool {
    match &func.dfg.insts[inst] {
        InstructionData::Store { flags, .. } | InstructionData::StoreNoOffset { flags, .. } => {
            func.dfg.mem_flags[*flags].notrap()
        }
        _ => false,
    }
}
