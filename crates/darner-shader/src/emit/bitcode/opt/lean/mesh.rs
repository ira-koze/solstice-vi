//! Mesh programs in groups of one host wave: `32 * passes` threads become 32 that go `passes` times round the program
//! (NVIDIA Wave32, ported from Hustler's `fold_mesh_wave32`; GPL-3.0-or-later, `NOTICE.md`), or `64 * 2 = 128` threads
//! become 64 that go 2 times round the program on AMD RDNA 2 (`DARNER_AMD_FOLD_MESH=64`), supporting both constant
//! block-0 counts and dynamic `meshexact` counts behind a uniform prefix DAG.

use std::collections::HashSet;

use super::super::super::map_operands;
use super::{Attr, Bin, Effect, Module, Op, Term, Ty, V, for_each_operand, pred, successors};

impl Module {
    /// The thread's number in its group is then its lane's and 32 for each round. Only where no thread can tell: no group memory, barrier,
    /// store or atomic; of the wave operations the read of the first lane alone, which is of 32 lanes either way; one
    /// `setMeshOutputCounts`, in the entry block and with constants; every other write one of the mesh's outputs. Whether it was done;
    /// where not, nothing is changed.
    pub(crate) fn lean_fold_mesh(&mut self, passes: u32, i32t: Ty) -> bool {
        self.lean_fold_mesh_with(passes, 5, false, i32t)
    }

    /// Generalized wave-fold transform for mesh shaders (`passes` rounds of `1 << lane_shift` threads).
    /// - When `allow_dynamic_counts == false` (`lane_shift == 5`, NVIDIA Wave32): exact upstream
    ///   block-0 constant-counts transform.
    /// - When `allow_dynamic_counts == true` (`lane_shift == 6`, AMD RDNA 2 Wave64): also folds
    ///   `meshexact` shaders whose single `setMeshOutputCounts(nv, np)` sits in block `d` at the
    ///   exit of a group-uniform acyclic prefix DAG, keeping group-uniform prefix loads before the
    ///   2-pass loop and sinking any dominating thread-dependent ALU/reads into the loop body.
    pub(crate) fn lean_fold_mesh_with(
        &mut self,
        passes: u32,
        lane_shift: u32,
        allow_dynamic_counts: bool,
        i32t: Ty,
    ) -> bool {
        if !(2..=4).contains(&passes) || !(5..=6).contains(&lane_shift) || self.blocks.is_empty() {
            return false;
        }
        // Zero LDS / uninitialized globals.
        if self.globals.iter().any(|g| g.init.is_none()) {
            return false;
        }
        if !self.blocks[0].phis.is_empty() {
            return false;
        }
        let old_n = self.blocks.len();
        let reached = self.lean_reached();
        // Entry block 0 must have no predecessors.
        for b in (0..old_n).filter(|&b| reached[b]) {
            if successors(self.blocks[b].term).contains(&0) {
                return false;
            }
        }

        let effects = self.lean_effects();
        let mut counts: Option<(usize, u32)> = None;
        let mut tid_insts: HashSet<u32> = HashSet::new();
        let mut ret_count = 0usize;

        for b in (0..old_n).filter(|&b| reached[b]) {
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                ret_count += 1;
            }
            for &i in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                match &self.insts[i as usize].op {
                    Op::Store(..) | Op::AtomicRmw(..) | Op::CmpXchg(..) => return false,
                    Op::Call(f, args) => {
                        let name = self.funcs[*f as usize].name.as_str();
                        let short = name.strip_prefix("dx.op.").unwrap_or(name);
                        let code = self.lean_code(i);
                        // Disallow barriers, UAV stores/atomics, discard.
                        if code == Some(80)
                            || short == "barrier"
                            || short == "discard"
                            || short.starts_with("bufferStore")
                            || short.starts_with("rawBufferStore")
                            || short.starts_with("textureStore")
                            || short.starts_with("atomic")
                        {
                            return false;
                        }
                        // Disallow all quad ops and any wave op other than waveReadLaneFirst (118).
                        if short.starts_with("quad")
                            || (short.starts_with("wave") && code != Some(118))
                        {
                            return false;
                        }
                        // Strict Effect::Writes whitelist: only standard mesh output intrinsics
                        // (setMeshOutputCounts, emitIndices, storeVertexOutput*, storePrimitiveOutput*)
                        // are permitted; rejects allocateRayQuery (178), rayQuery_* (179/180/182),
                        // UAV stores/atomics, barriers, discard, or any other stateful intrinsic.
                        if self.lean_class(&effects, i) == Effect::Writes {
                            let allowed_mesh_write = code == Some(168)
                                || code == Some(169)
                                || short.starts_with("storeVertexOutput")
                                || short.starts_with("storePrimitiveOutput");
                            if !allowed_mesh_write {
                                return false;
                            }
                        }
                        // Disallow threadId (93) and non-x threadIdInGroup (95).
                        if code == Some(93) {
                            return false;
                        }
                        if code == Some(95) {
                            let comp = args.get(1).and_then(|&a| self.int_value(a));
                            if comp != Some(0) {
                                return false;
                            }
                            tid_insts.insert(i);
                        } else if code == Some(96) {
                            tid_insts.insert(i);
                        } else if code == Some(168) {
                            if counts.is_some() {
                                return false;
                            }
                            if !allow_dynamic_counts {
                                // Strict upstream path: entry block 0 with constant counts.
                                if b != 0 {
                                    return false;
                                }
                                let v_const = args.get(1).is_some_and(|a| matches!(a, V::Const(_)));
                                let p_const = args.get(2).is_some_and(|a| matches!(a, V::Const(_)));
                                if !v_const || !p_const {
                                    return false;
                                }
                            }
                            counts = Some((b, i));
                        }
                    }
                    _ => {}
                }
            }
        }

        let Some((counts_block, counts_inst)) = counts else {
            return false;
        };
        if ret_count == 0 || tid_insts.is_empty() {
            return false;
        }

        if !allow_dynamic_counts {
            // --- Upstream NVIDIA Wave32 path (100% bit-exact) ---
            return self.apply_const_block0_mesh_fold(
                old_n,
                &reached,
                &effects,
                counts_inst,
                &tid_insts,
                passes,
                lane_shift,
                i32t,
            );
        }

        // --- Dynamic prefix-DAG path (AMD RDNA 2 Wave64 `DARNER_AMD_FOLD_MESH=64`) ---
        // 1. Compute backward-reachable `prefix_blocks` from `counts_block` (`d`) over reached blocks.
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); old_n];
        for b in (0..old_n).filter(|&b| reached[b]) {
            for &s in successors(self.blocks[b].term).iter() {
                if s < old_n && reached[s] {
                    preds[s].push(b);
                }
            }
        }
        let mut in_prefix = vec![false; old_n];
        let mut work = vec![counts_block];
        in_prefix[counts_block] = true;
        while let Some(b) = work.pop() {
            for &p in &preds[b] {
                if !in_prefix[p] {
                    in_prefix[p] = true;
                    work.push(p);
                }
            }
        }
        if !in_prefix[0] {
            return false;
        }
        // Verify prefix boundary:
        // - Every block in `prefix \ {d}` stays strictly inside `prefix` and never returns.
        // - No edge from `d` re-enters `prefix`.
        // - No reached block outside `prefix` enters `prefix`.
        for b in (0..old_n).filter(|&b| reached[b]) {
            if in_prefix[b] {
                if b == counts_block {
                    if successors(self.blocks[b].term).iter().any(|&s| s < old_n && in_prefix[s]) {
                        return false;
                    }
                } else {
                    let succs = successors(self.blocks[b].term);
                    if succs.is_empty() || succs.iter().any(|&s| s >= old_n || !in_prefix[s]) {
                        return false;
                    }
                }
            } else if successors(self.blocks[b].term).iter().any(|&s| s < old_n && in_prefix[s]) {
                return false;
            }
        }
        // Verify `prefix` is a DAG reachable from 0 and compute topological RPO order.
        let mut color = vec![0u8; old_n];
        let mut postorder = Vec::new();
        let mut stack: Vec<(usize, usize)> = vec![(0, 0)];
        color[0] = 1;
        while let Some((b, idx)) = stack.last_mut() {
            let b = *b;
            let succs: Vec<usize> = if b == counts_block {
                Vec::new()
            } else {
                successors(self.blocks[b].term).to_vec()
            };
            if *idx < succs.len() {
                let s = succs[*idx];
                *idx += 1;
                if color[s] == 1 {
                    return false; // cycle inside prefix
                }
                if color[s] == 0 {
                    color[s] = 1;
                    stack.push((s, 0));
                }
            } else {
                color[b] = 2;
                postorder.push(b);
                stack.pop();
            }
        }
        let prefix_rpo: Vec<usize> = postorder.into_iter().rev().collect();
        if prefix_rpo.len() != in_prefix.iter().filter(|&&x| x).count() {
            return false;
        }

        // 2. Compute strict dominators of `counts_block` inside `prefix` (for safe sinking).
        let mut dom_d = vec![false; old_n];
        for &p in &prefix_rpo {
            if p == counts_block {
                continue;
            }
            if p == 0 {
                dom_d[0] = true;
                continue;
            }
            let mut seen = vec![false; old_n];
            let mut bfs = vec![0usize];
            seen[0] = true;
            while let Some(cur) = bfs.pop() {
                if cur == counts_block {
                    break;
                }
                for &s in successors(self.blocks[cur].term).iter() {
                    if s < old_n && in_prefix[s] && s != p && !seen[s] {
                        seen[s] = true;
                        bfs.push(s);
                    }
                }
            }
            if !seen[counts_block] {
                dom_d[p] = true;
            }
        }

        // 3. Compute thread-dependent closure (`tid_dep`) across `prefix`.
        let mut tid_dep: HashSet<u32> = tid_insts.clone();
        loop {
            let mut grew = false;
            for &b in &prefix_rpo {
                for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    if tid_dep.contains(&id) {
                        continue;
                    }
                    let mut dep = false;
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(d) = v
                            && tid_dep.contains(&d)
                        {
                            dep = true;
                        }
                    });
                    if dep {
                        tid_dep.insert(id);
                        grew = true;
                    }
                }
            }
            if !grew {
                break;
            }
        }

        // 4. Verify group-uniform prefix invariants & build partition before mutating anything.
        if tid_dep.contains(&counts_inst) {
            return false;
        }
        let is_mesh_export = |id: u32| -> bool {
            let code = self.lean_code(id);
            if code == Some(169) {
                return true;
            }
            if let Op::Call(f, _) = &self.insts[id as usize].op {
                let short = self.funcs[*f as usize].name.strip_prefix("dx.op.").unwrap_or(&self.funcs[*f as usize].name);
                return short.starts_with("storeVertexOutput") || short.starts_with("storePrimitiveOutput");
            }
            false
        };

        let mut sunk_from_prefix: Vec<u32> = Vec::new();
        let mut sunk_set: HashSet<u32> = HashSet::new();
        for &b in &prefix_rpo {
            if self.blocks[b].phis.iter().any(|id| tid_dep.contains(id)) {
                return false;
            }
            if b == counts_block {
                continue;
            }
            // Control flow in `prefix \ {d}` must be group-uniform.
            if let Some(Term::CondBr(V::Inst(c), _, _)) = self.blocks[b].term
                && tid_dep.contains(&c)
            {
                return false;
            }
            for &id in &self.blocks[b].body {
                if is_mesh_export(id) {
                    return false;
                }
                if tid_insts.contains(&id) {
                    continue;
                }
                if tid_dep.contains(&id) {
                    if !dom_d[b] {
                        return false;
                    }
                    if !matches!(self.lean_class(&effects, id), Effect::Pure | Effect::Reads) {
                        return false;
                    }
                    sunk_from_prefix.push(id);
                    sunk_set.insert(id);
                }
            }
        }

        // Partition `counts_block` (`d`) around `counts_inst`.
        let Some(counts_pos) = self.blocks[counts_block].body.iter().position(|&id| id == counts_inst) else {
            return false;
        };
        let mut prefix_d: Vec<u32> = Vec::with_capacity(counts_pos + 1);
        let mut post_d: Vec<u32> = sunk_from_prefix;
        let mut post_d_set: HashSet<u32> = sunk_set;
        for (idx, &id) in self.blocks[counts_block].body.iter().enumerate() {
            if idx < counts_pos {
                if is_mesh_export(id) {
                    return false;
                }
                if tid_insts.contains(&id) {
                    continue;
                }
                if tid_dep.contains(&id) {
                    if !matches!(self.lean_class(&effects, id), Effect::Pure | Effect::Reads) {
                        return false;
                    }
                    post_d.push(id);
                    post_d_set.insert(id);
                } else {
                    prefix_d.push(id);
                }
            } else if idx == counts_pos {
                prefix_d.push(id);
            } else {
                if tid_insts.contains(&id) {
                    continue;
                }
                let hoistable = !tid_dep.contains(&id)
                    && matches!(self.lean_class(&effects, id), Effect::Pure | Effect::Reads)
                    && {
                        let mut ok = true;
                        for_each_operand(&self.insts[id as usize].op, |v| {
                            if let V::Inst(dep) = v
                                && (tid_insts.contains(&dep) || post_d_set.contains(&dep))
                            {
                                ok = false;
                            }
                        });
                        ok
                    };
                if hoistable {
                    prefix_d.push(id);
                } else {
                    post_d.push(id);
                    post_d_set.insert(id);
                }
            }
        }
        // Final SSA dominance belt-and-suspenders check: nothing kept in `prefix_d` may reference `post_d_set` or `tid_insts`.
        for &id in &prefix_d {
            let mut bad = false;
            for_each_operand(&self.insts[id as usize].op, |v| {
                if let V::Inst(dep) = v
                    && (tid_insts.contains(&dep) || post_d_set.contains(&dep))
                {
                    bad = true;
                }
            });
            if bad {
                return false;
            }
        }

        // --- All preconditions verified. Perform exact SSA/CFG transform. ---
        let old_d_term = self.blocks[counts_block].term.take();
        let post_counts = self.new_block();

        // Remove `tid_insts` and sunk instructions from `prefix \ {d}`.
        for &b in &prefix_rpo {
            if b != counts_block {
                self.blocks[b].body.retain(|id| !tid_insts.contains(id) && !post_d_set.contains(id));
            }
        }

        // Rewrite phis outside `prefix` referencing predecessor `counts_block` -> `post_counts`
        // BEFORE inserting `loop_header`'s `iter` phi (which references `counts_block`).
        for b in (0..old_n).filter(|&b| reached[b] && !in_prefix[b]) {
            for &pid in &self.blocks[b].phis {
                if let Op::Phi(inc) = &mut self.insts[pid as usize].op {
                    for (_, from) in inc.iter_mut() {
                        if *from == counts_block {
                            *from = post_counts;
                        }
                    }
                }
            }
        }

        // Finalize `counts_block`: keep `prefix_d` (ending with or containing `counts_inst` + hoisted uniform loads),
        // read `lane` once, then branch to `loop_header`.
        self.blocks[counts_block].body = prefix_d;
        let fty = self.func_ty(i32t, vec![i32t]);
        self.ptr(fty);
        let flat_fn = self.function(
            "dx.op.flattenedThreadIdInGroup.i32",
            fty,
            Some(Attr::ReadNone),
            false,
        );
        let op96 = self.i32(96);
        let lane = self.call(counts_block, flat_fn, vec![op96]);

        self.blocks[post_counts].body = post_d;
        self.blocks[post_counts].term = old_d_term;

        let loop_header = self.new_block();
        let loop_latch = self.new_block();
        let exit_block = self.new_block();

        self.terminate(counts_block, Term::Br(loop_header));

        let iter = self.phi(loop_header, i32t);
        let shift = self.i32(lane_shift);
        let base = self.bin(loop_header, Bin::Shl, iter, shift);
        let flat = self.bin(loop_header, Bin::Add, lane, base);
        self.terminate(loop_header, Term::Br(post_counts));

        let one = self.i32(1);
        let next_iter = self.bin(loop_latch, Bin::Add, iter, one);
        let limit = self.i32(passes);
        let cont = self.cmp(loop_latch, pred::IULT, next_iter, limit);
        self.terminate(loop_latch, Term::CondBr(cont, loop_header, exit_block));

        self.terminate(exit_block, Term::Ret);

        let zero = self.i32(0);
        self.set_phi(iter, vec![(zero, counts_block), (next_iter, loop_latch)]);

        // Clean unreachable blocks and strip `tid_insts` outside `prefix`.
        for b in 1..old_n {
            if !reached[b] {
                self.blocks[b].phis.clear();
                self.blocks[b].body.clear();
                self.blocks[b].term = Some(Term::Ret);
                continue;
            }
            if !in_prefix[b] {
                self.blocks[b].body.retain(|id| !tid_insts.contains(id));
            }
        }
        // Redirect all original `Term::Ret` (outside `prefix`, plus `post_counts`) to `loop_latch`
        // and rewrite all remaining uses of `tid_insts` to `flat`.
        for b in (0..old_n)
            .filter(|&b| reached[b] && !in_prefix[b])
            .chain(std::iter::once(post_counts))
        {
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                self.blocks[b].term = Some(Term::Br(loop_latch));
            }
            if let Some(Term::CondBr(ref mut c, _, _)) = self.blocks[b].term
                && let V::Inst(id) = *c
                && tid_insts.contains(&id)
            {
                *c = flat;
            }
            let ids: Vec<u32> = self.blocks[b]
                .phis
                .iter()
                .chain(&self.blocks[b].body)
                .copied()
                .collect();
            for id in ids {
                map_operands(&mut self.insts[id as usize].op, |v| {
                    if let V::Inst(orig) = *v
                        && tid_insts.contains(&orig)
                    {
                        *v = flat;
                    }
                });
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_const_block0_mesh_fold(
        &mut self,
        old_n: usize,
        reached: &[bool],
        effects: &[Effect],
        counts_inst: u32,
        tid_insts: &HashSet<u32>,
        passes: u32,
        lane_shift: u32,
        i32t: Ty,
    ) -> bool {
        // 1. Move original block 0's body/term out and allocate `old_entry`.
        let old_body = std::mem::take(&mut self.blocks[0].body);
        let old_term = self.blocks[0].term.take();
        let old_entry = self.new_block();

        // 2. Rewrite original phis referencing predecessor block 0 to reference `old_entry`
        //    (must happen BEFORE creating `loop_header`'s `iter` phi that references block 0).
        for b in (1..old_n).filter(|&b| reached[b]) {
            for &pid in &self.blocks[b].phis {
                if let Op::Phi(inc) = &mut self.insts[pid as usize].op {
                    for (_, from) in inc.iter_mut() {
                        if *from == 0 {
                            *from = old_entry;
                        }
                    }
                }
            }
        }

        // 3. Populate block 0 (`outer_entry`): `setMeshOutputCounts`, single `lane` read,
        //    and hoisted loop-invariant pure instructions from original block 0.
        self.blocks[0].body.push(counts_inst);
        let fty = self.func_ty(i32t, vec![i32t]);
        self.ptr(fty);
        let flat_fn = self.function(
            "dx.op.flattenedThreadIdInGroup.i32",
            fty,
            Some(Attr::ReadNone),
            false,
        );
        let op96 = self.i32(96);
        let lane = self.call(0, flat_fn, vec![op96]);

        let mut hoisted: HashSet<u32> = HashSet::new();
        let mut old_entry_body: Vec<u32> = Vec::with_capacity(old_body.len());
        for inst_id in old_body {
            if inst_id == counts_inst || tid_insts.contains(&inst_id) {
                continue;
            }
            let pure = self.lean_class(effects, inst_id) == Effect::Pure;
            let mut deps_ok = pure;
            if deps_ok {
                for_each_operand(&self.insts[inst_id as usize].op, |v| {
                    if let V::Inst(dep) = v
                        && (tid_insts.contains(&dep) || !hoisted.contains(&dep))
                    {
                        deps_ok = false;
                    }
                });
            }
            if deps_ok {
                self.blocks[0].body.push(inst_id);
                hoisted.insert(inst_id);
            } else {
                old_entry_body.push(inst_id);
            }
        }
        self.blocks[old_entry].body = old_entry_body;
        self.blocks[old_entry].term = old_term;

        // 4. Create outer single-warp loop: outer_entry(0) -> loop_header -> old_entry -> ... -> loop_latch -> exit_block.
        let loop_header = self.new_block();
        let loop_latch = self.new_block();
        let exit_block = self.new_block();

        self.terminate(0, Term::Br(loop_header));

        let iter = self.phi(loop_header, i32t);
        let shift = self.i32(lane_shift);
        let base = self.bin(loop_header, Bin::Shl, iter, shift);
        let flat = self.bin(loop_header, Bin::Add, lane, base);
        self.terminate(loop_header, Term::Br(old_entry));

        let one = self.i32(1);
        let next_iter = self.bin(loop_latch, Bin::Add, iter, one);
        let limit = self.i32(passes);
        let cont = self.cmp(loop_latch, pred::IULT, next_iter, limit);
        self.terminate(loop_latch, Term::CondBr(cont, loop_header, exit_block));

        self.terminate(exit_block, Term::Ret);

        let zero = self.i32(0);
        self.set_phi(iter, vec![(zero, 0), (next_iter, loop_latch)]);

        // 5. Remove original tid calls from body blocks, rewrite all uses to `flat`,
        //    redirect all original `Term::Ret` to `Term::Br(loop_latch)`, and clean
        //    any unreachable legacy blocks.
        for b in 1..old_n {
            if !reached[b] {
                self.blocks[b].phis.clear();
                self.blocks[b].body.clear();
                self.blocks[b].term = Some(Term::Ret);
                continue;
            }
            self.blocks[b].body.retain(|id| !tid_insts.contains(id));
        }
        for b in (1..old_n)
            .filter(|&b| reached[b])
            .chain(std::iter::once(old_entry))
        {
            if matches!(self.blocks[b].term, Some(Term::Ret)) {
                self.blocks[b].term = Some(Term::Br(loop_latch));
            }
            if let Some(Term::CondBr(ref mut c, _, _)) = self.blocks[b].term
                && let V::Inst(id) = *c
                && tid_insts.contains(&id)
            {
                *c = flat;
            }
            let ids: Vec<u32> = self.blocks[b]
                .phis
                .iter()
                .chain(&self.blocks[b].body)
                .copied()
                .collect();
            for id in ids {
                map_operands(&mut self.insts[id as usize].op, |v| {
                    if let V::Inst(orig) = *v
                        && tid_insts.contains(&orig)
                    {
                        *v = flat;
                    }
                });
            }
        }
        true
    }

    /// The `dx.op` code instruction `i` calls, if it calls one.
    pub(super) fn lean_code(&self, i: u32) -> Option<i64> {
        match &self.insts[i as usize].op {
            Op::Call(f, args) if self.funcs[*f as usize].name.starts_with("dx.op.") => args.first().and_then(|&a| self.int_value(a)),
            _ => None,
        }
    }
}
