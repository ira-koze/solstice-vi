//! Wave 25A (Nerr Pass 30, upgraded for both Wave32 and AMD RDNA 2 Wave64):
//! rewrites ray-binning waterfall histogram loops (`waveReadLaneFirst(bin)` +
//! `waveActiveBallot(true)` + representative `atomicBinOp(Add)` with unused return)
//! into O(1) uniform-control-flow SM 6.5 `dx.op.waveMatch.i32` (opcode 165) +
//! `FirstbitLo` (32) + `Countbits` (31).

use super::super::super::{Attr, Bin, Cast, Module, Op, Term, V, for_each_operand, pred, successors};
use super::super::{Effect, map_operands};

/// Matched ballot representative & count form for Wave32 (`m0` only) or Wave64 (`m0` + `m1`).
enum BallotShape {
    Wave32 {
        mask0_id: u32,
        rep_lane_id: u32,
        cnt_id: u32,
    },
    Wave64 {
        rep_lane_id: u32,
        cnt_id: u32,
        extra_allowed: [Option<u32>; 4],
    },
}

impl Module {
    fn hist_call_args(&self, v: V, name: &str) -> Option<&[V]> {
        let V::Inst(id) = v else { return None };
        let Op::Call(f, args) = &self.insts[id as usize].op else {
            return None;
        };
        (self.funcs[*f as usize].name == name).then_some(args.as_slice())
    }

    fn hist_unary_arg(&self, v: V, name: &str, op_code: i64) -> Option<V> {
        let args = self.hist_call_args(v, name)?;
        if args.len() == 2 && self.int_value(args[0]) == Some(op_code) {
            Some(args[1])
        } else {
            None
        }
    }

    fn hist_bool_not(&self, v: V) -> Option<V> {
        let V::Inst(id) = v else { return None };
        match self.insts[id as usize].op {
            Op::Bin(Bin::Xor, a, b) if self.int_k(b) == Some((1, 1)) => Some(a),
            Op::Bin(Bin::Xor, a, b) if self.int_k(a) == Some((1, 1)) => Some(b),
            _ => None,
        }
    }

    /// Rewrites ray-binning waterfall histogram loops into O(1) SM 6.5 `dx.op.waveMatch.i32`
    /// (opcode 165) + `FirstbitLo` (32) + `Countbits` (31) representative `atomicBinOp(Add)`.
    ///
    /// - When `wave32 || host_max_wave() <= 32`: matches Wave32 (`mask0 = Extract(ballot, 0)`,
    ///   `iter_bound >= 32`) and emits single-word `WaveMatch(bin).x`.
    /// - Otherwise (AMD RDNA 2 Wave64): matches 64-lane (`m0` + `m1` ballot, `iter_bound >= 64`)
    ///   and emits 64-lane `WaveMatch(bin).{x,y}` (`m0 != 0 ? FirstbitLo(m0) : 32 + FirstbitLo(m1)`
    ///   and `Countbits(m0) + Countbits(m1)`), refusing any 32-bit-only ballot on Wave64.
    pub(super) fn rewrite_wave_histogram_loops(&mut self, wave32: bool) -> bool {
        let is_wave32 = wave32 || crate::emit::lower::host_max_wave() <= 32;
        let min_bound: u64 = if is_wave32 { 32 } else { 64 };
        let n_blocks = self.blocks.len();
        if n_blocks < 6
            || !self.funcs.iter().any(|f| f.name == "dx.op.waveReadLaneFirst.i32")
            || !self.funcs.iter().any(|f| f.name == "dx.op.atomicBinOp.i32")
        {
            return false;
        }

        let effects = self.effects();
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n_blocks];
        for (b, blk) in self.blocks.iter().enumerate() {
            for &s in successors(blk.term).iter() {
                preds[s].push(b);
            }
        }
        let uses = self.use_counts();
        let mut any = false;

        for hdr in 1..n_blocks {
            if preds[hdr].len() != 2 || self.blocks[hdr].phis.len() != 2 {
                continue;
            }
            let Some(Term::CondBr(c_hdr, t_hdr, f_hdr)) = self.blocks[hdr].term else {
                continue;
            };
            if t_hdr == f_hdr {
                continue;
            }

            // Identify `(pre, latch)` among `preds[hdr]`: `pre` has `Br(hdr)`, `latch` has `CondBr(..., hdr, exit)`.
            let (pre, latch) = {
                let (p0, p1) = (preds[hdr][0], preds[hdr][1]);
                let p0_pre = matches!(self.blocks[p0].term, Some(Term::Br(t)) if t == hdr);
                let p1_pre = matches!(self.blocks[p1].term, Some(Term::Br(t)) if t == hdr);
                let p0_latch = matches!(self.blocks[p0].term, Some(Term::CondBr(_, a, b)) if a == hdr || b == hdr);
                let p1_latch = matches!(self.blocks[p1].term, Some(Term::CondBr(_, a, b)) if a == hdr || b == hdr);
                if p0_pre && p1_latch && p0 != p1 {
                    (p0, p1)
                } else if p1_pre && p0_latch && p0 != p1 {
                    (p1, p0)
                } else {
                    continue;
                }
            };

            let Some(Term::CondBr(c_latch, lt, lf)) = self.blocks[latch].term else {
                continue;
            };
            let (latch_cont_true, exit) = if lt == hdr && lf != hdr {
                (true, lf)
            } else if lf == hdr && lt != hdr {
                (false, lt)
            } else {
                continue;
            };

            // Parse `hdr`'s two phis: `iter_phi` (0 from `pre`, `iter_phi + 1` from `latch`) and
            // `pend_phi` (1 from `pre`, `pend_back` from `latch`).
            let two_arm = |phi_id: u32| -> Option<(V, V)> {
                let Op::Phi(inc) = &self.insts[phi_id as usize].op else {
                    return None;
                };
                if inc.len() != 2 {
                    return None;
                }
                if inc[0].1 == pre && inc[1].1 == latch {
                    Some((inc[0].0, inc[1].0))
                } else if inc[1].1 == pre && inc[0].1 == latch {
                    Some((inc[1].0, inc[0].0))
                } else {
                    None
                }
            };

            let mut counter: Option<(u32, u32, u32)> = None;
            let mut pending: Option<(u32, u32, u32)> = None;
            for &phi_id in &self.blocks[hdr].phis {
                let Some((pre_v, back_v)) = two_arm(phi_id) else {
                    continue;
                };
                if let Some((w, 0)) = self.int_k(pre_v)
                    && let V::Inst(next_id) = back_v
                    && let Op::Bin(Bin::Add, a, b) = self.insts[next_id as usize].op
                    && ((a == V::Inst(phi_id) && self.int_k(b) == Some((w, 1)))
                        || (b == V::Inst(phi_id) && self.int_k(a) == Some((w, 1))))
                {
                    counter = Some((phi_id, w, next_id));
                } else if let Some((w, 1)) = self.int_k(pre_v)
                    && let V::Inst(back_id) = back_v
                {
                    pending = Some((phi_id, w, back_id));
                }
            }
            let (Some((_iter_phi, cnt_w, iter_next)), Some((pend_phi, pend_w, pend_back))) =
                (counter, pending)
            else {
                continue;
            };

            // Check `hdr` branch tests `pend_phi != 0` (or `pend_phi` directly if i1, or inverted).
            let test_nonzero = |cond: V, target: V, width: u32| -> Option<bool> {
                if width == 1 {
                    if cond == target {
                        return Some(true);
                    }
                    if self.hist_bool_not(cond) == Some(target) {
                        return Some(false);
                    }
                }
                let V::Inst(cid) = cond else { return None };
                match self.insts[cid as usize].op {
                    Op::Cmp(pred::NE, a, b)
                        if (a == target && self.int_k(b) == Some((width, 0)))
                            || (b == target && self.int_k(a) == Some((width, 0))) =>
                    {
                        Some(true)
                    }
                    Op::Cmp(pred::EQ, a, b)
                        if (a == target && self.int_k(b) == Some((width, 0)))
                            || (b == target && self.int_k(a) == Some((width, 0))) =>
                    {
                        Some(false)
                    }
                    _ => {
                        if let Some(inner) = self.hist_bool_not(cond) {
                            let V::Inst(iid) = inner else { return None };
                            match self.insts[iid as usize].op {
                                Op::Cmp(pred::NE, a, b)
                                    if (a == target && self.int_k(b) == Some((width, 0)))
                                        || (b == target && self.int_k(a) == Some((width, 0))) =>
                                {
                                    Some(false)
                                }
                                Op::Cmp(pred::EQ, a, b)
                                    if (a == target && self.int_k(b) == Some((width, 0)))
                                        || (b == target && self.int_k(a) == Some((width, 0))) =>
                                {
                                    Some(true)
                                }
                                _ => None,
                            }
                        } else {
                            None
                        }
                    }
                }
            };
            let Some(hdr_active_true) = test_nonzero(c_hdr, V::Inst(pend_phi), pend_w) else {
                continue;
            };
            let (body, skip) = if hdr_active_true {
                (t_hdr, f_hdr)
            } else {
                (f_hdr, t_hdr)
            };
            if body == latch || body == hdr {
                continue;
            }
            // `skip` is either an empty trampoline `Br(latch)` or `latch` directly.
            let skip_pred = if skip == latch {
                hdr
            } else if preds[skip] == [hdr]
                && self.blocks[skip].phis.is_empty()
                && matches!(self.blocks[skip].term, Some(Term::Br(t)) if t == latch)
            {
                skip
            } else {
                continue;
            };

            // Inspect `body`: find `first = waveReadLaneFirst.i32(118, bin)`,
            // `eq = (first == bin)`, optional sentinel `bin != K`, and `CondBr`.
            if preds[body] != [hdr] || !self.blocks[body].phis.is_empty() {
                continue;
            }
            let Some(Term::CondBr(c_body, tb, fb)) = self.blocks[body].term else {
                continue;
            };
            if tb == fb {
                continue;
            }

            let mut rlf_match: Option<(u32, V)> = None;
            for &id in &self.blocks[body].body {
                if let Some(arg) = self.wave_rlf_arg(V::Inst(id))
                    && self.int_bits(self.type_of(arg)) == Some(32)
                {
                    if rlf_match.is_some() {
                        rlf_match = None;
                        break;
                    }
                    rlf_match = Some((id, arg));
                }
            }
            let Some((first_id, bin)) = rlf_match else {
                continue;
            };
            let first_v = V::Inst(first_id);

            let is_eq_bin = |v: V| -> bool {
                let V::Inst(id) = v else { return false };
                matches!(
                    self.insts[id as usize].op,
                    Op::Cmp(pred::EQ, a, b)
                        if (a == first_v && b == bin) || (a == bin && b == first_v)
                )
            };
            let sentinel_ne = |v: V| -> Option<V> {
                let V::Inst(id) = v else { return None };
                match self.insts[id as usize].op {
                    Op::Cmp(pred::NE, a, b) if (a == bin || a == first_v) && self.int_k(b).is_some() => Some(b),
                    Op::Cmp(pred::NE, a, b) if (b == bin || b == first_v) && self.int_k(a).is_some() => Some(a),
                    _ => None,
                }
            };
            let sentinel_eq = |v: V| -> Option<V> {
                let V::Inst(id) = v else { return None };
                match self.insts[id as usize].op {
                    Op::Cmp(pred::EQ, a, b) if (a == bin || a == first_v) && self.int_k(b).is_some() => Some(b),
                    Op::Cmp(pred::EQ, a, b) if (b == bin || b == first_v) && self.int_k(a).is_some() => Some(a),
                    _ => None,
                }
            };

            let match_and_eq_sent = |v: V| -> Option<(V, Option<V>)> {
                if is_eq_bin(v) {
                    return Some((v, None));
                }
                let V::Inst(id) = v else { return None };
                let Op::Bin(Bin::And, a, b) = self.insts[id as usize].op else {
                    return None;
                };
                if is_eq_bin(a)
                    && let Some(k) = sentinel_ne(b)
                {
                    return Some((a, Some(k)));
                }
                if is_eq_bin(b)
                    && let Some(k) = sentinel_ne(a)
                {
                    return Some((b, Some(k)));
                }
                None
            };

            let (eq_v, sentinel, match_blk, no_add) = if let Some((eq_v, sent)) = match_and_eq_sent(c_body) {
                (eq_v, sent, tb, fb)
            } else if let Some(inner) = self.hist_bool_not(c_body)
                && let Some((eq_v, sent)) = match_and_eq_sent(inner)
            {
                (eq_v, sent, fb, tb)
            } else if let V::Inst(cid) = c_body
                && let Op::Bin(Bin::Or, a, b) = self.insts[cid as usize].op
            {
                if let Some(na) = self.hist_bool_not(a)
                    && is_eq_bin(na)
                    && let Some(k) = sentinel_eq(b)
                {
                    (na, Some(k), fb, tb)
                } else if let Some(nb) = self.hist_bool_not(b)
                    && is_eq_bin(nb)
                    && let Some(k) = sentinel_eq(a)
                {
                    (nb, Some(k), fb, tb)
                } else {
                    continue;
                }
            } else {
                continue;
            };

            // Inspect `match_blk` for ballot representative & wave lane count.
            if preds[match_blk] != [body] || !self.blocks[match_blk].phis.is_empty() {
                continue;
            }
            let Some(Term::CondBr(c_match, tm, fm)) = self.blocks[match_blk].term else {
                continue;
            };
            if tm == fm {
                continue;
            }
            let mut ballot_id: Option<u32> = None;
            let mut lane_id: Option<u32> = None;
            let mut cnt_wave_id: Option<u32> = None;
            for &id in &self.blocks[match_blk].body {
                let v = V::Inst(id);
                if let Some(&[op, cond]) = self.hist_call_args(v, "dx.op.waveActiveBallot")
                    && self.int_value(op) == Some(116)
                    && self.int_k(cond) == Some((1, 1))
                {
                    ballot_id = Some(id);
                } else if let Some(&[op]) = self.hist_call_args(v, "dx.op.waveGetLaneIndex")
                    && self.int_value(op) == Some(111)
                {
                    lane_id = Some(id);
                } else if let Some(&[op, val, kind, flag]) = self.hist_call_args(v, "dx.op.waveActiveOp.i32")
                    && self.int_value(op) == Some(119)
                    && self.int_k(val) == Some((32, 1))
                    && self.int_value(kind) == Some(0)
                    && self.int_value(flag) == Some(1)
                {
                    cnt_wave_id = Some(id);
                }
            }
            let (Some(ballot_id), Some(lane_id)) = (ballot_id, lane_id) else {
                continue;
            };

            let mut mask0_id: Option<u32> = None;
            let mut mask1_id: Option<u32> = None;
            for &id in &self.blocks[match_blk].body {
                match self.insts[id as usize].op {
                    Op::Extract(V::Inst(agg), 0) if agg == ballot_id => mask0_id = Some(id),
                    Op::Extract(V::Inst(agg), 1) if agg == ballot_id => mask1_id = Some(id),
                    _ => {}
                }
            }
            let Some(mask0_id) = mask0_id else {
                continue;
            };

            let shape = if is_wave32 {
                let mut rep_lane_id: Option<u32> = None;
                let mut cnt_id = cnt_wave_id;
                for &id in &self.blocks[match_blk].body {
                    if self.hist_unary_arg(V::Inst(id), "dx.op.unaryBits.i32", 32) == Some(V::Inst(mask0_id)) {
                        rep_lane_id = Some(id);
                    }
                    if cnt_id.is_none()
                        && self.hist_unary_arg(V::Inst(id), "dx.op.unaryBits.i32", 31) == Some(V::Inst(mask0_id))
                    {
                        cnt_id = Some(id);
                    }
                }
                let (Some(rep_lane_id), Some(cnt_id)) = (rep_lane_id, cnt_id) else {
                    continue;
                };
                BallotShape::Wave32 { mask0_id, rep_lane_id, cnt_id }
            } else {
                // Wave64 requires BOTH words of the ballot (`m0` and `m1`) to identify the
                // representative lane (`m0 != 0 ? FirstbitLo(m0) : FirstbitLo(m1) + 32`) and count.
                let Some(mask1_id) = mask1_id else {
                    continue;
                };
                let mut fbl0: Option<u32> = None;
                let mut fbl1: Option<u32> = None;
                let mut cb0: Option<u32> = None;
                let mut cb1: Option<u32> = None;
                for &id in &self.blocks[match_blk].body {
                    if self.hist_unary_arg(V::Inst(id), "dx.op.unaryBits.i32", 32) == Some(V::Inst(mask0_id)) {
                        fbl0 = Some(id);
                    } else if self.hist_unary_arg(V::Inst(id), "dx.op.unaryBits.i32", 32) == Some(V::Inst(mask1_id)) {
                        fbl1 = Some(id);
                    } else if self.hist_unary_arg(V::Inst(id), "dx.op.unaryBits.i32", 31) == Some(V::Inst(mask0_id)) {
                        cb0 = Some(id);
                    } else if self.hist_unary_arg(V::Inst(id), "dx.op.unaryBits.i32", 31) == Some(V::Inst(mask1_id)) {
                        cb1 = Some(id);
                    }
                }
                let (Some(fbl0), Some(fbl1)) = (fbl0, fbl1) else {
                    continue;
                };
                let is_hi_lane = |v: V| -> bool {
                    let V::Inst(id) = v else { return false };
                    matches!(
                        self.insts[id as usize].op,
                        Op::Bin(Bin::Add, a, b)
                            if (a == V::Inst(fbl1) && self.int_k(b) == Some((32, 32)))
                                || (b == V::Inst(fbl1) && self.int_k(a) == Some((32, 32)))
                    )
                };
                let mut rep_lane_id: Option<u32> = None;
                let mut cnt_id = cnt_wave_id;
                for &id in &self.blocks[match_blk].body {
                    match self.insts[id as usize].op {
                        Op::Select(cond, t_v, f_v) => {
                            let nz = test_nonzero(cond, V::Inst(mask0_id), 32);
                            if (nz == Some(true) && t_v == V::Inst(fbl0) && is_hi_lane(f_v))
                                || (nz == Some(false) && is_hi_lane(t_v) && f_v == V::Inst(fbl0))
                            {
                                rep_lane_id = Some(id);
                            }
                        }
                        Op::Bin(Bin::Add, a, b) if cnt_id.is_none() => {
                            if let (Some(c0), Some(c1)) = (cb0, cb1)
                                && ((a == V::Inst(c0) && b == V::Inst(c1))
                                    || (a == V::Inst(c1) && b == V::Inst(c0)))
                            {
                                cnt_id = Some(id);
                            }
                        }
                        _ => {}
                    }
                }
                let (Some(rep_lane_id), Some(cnt_id)) = (rep_lane_id, cnt_id) else {
                    continue;
                };
                BallotShape::Wave64 {
                    rep_lane_id,
                    cnt_id,
                    extra_allowed: [Some(fbl0), Some(fbl1), cb0, cb1],
                }
            };

            let (rep_lane_id, cnt_id) = match &shape {
                BallotShape::Wave32 { rep_lane_id, cnt_id, .. }
                | BallotShape::Wave64 { rep_lane_id, cnt_id, .. } => (*rep_lane_id, *cnt_id),
            };
            let _ = match &shape {
                BallotShape::Wave32 { mask0_id, .. } => Some(*mask0_id),
                BallotShape::Wave64 { .. } => None,
            };

            let (atomic_blk, not_rep) = {
                let V::Inst(cid) = c_match else { continue };
                let (rl, ln) = (V::Inst(rep_lane_id), V::Inst(lane_id));
                match self.insts[cid as usize].op {
                    Op::Cmp(pred::EQ, a, b) if (a == rl && b == ln) || (a == ln && b == rl) => (tm, fm),
                    Op::Cmp(pred::NE, a, b) if (a == rl && b == ln) || (a == ln && b == rl) => (fm, tm),
                    _ => continue,
                }
            };

            // Inspect `atomic_blk`: only `Effect::Pure` ops + one `atomicBinOp.i32(78, handle, 0, off, undef, undef, cnt)`
            // whose return has 0 uses, then `Br(merge_body)`.
            if preds[atomic_blk] != [match_blk] || !self.blocks[atomic_blk].phis.is_empty() {
                continue;
            }
            let Some(Term::Br(merge_body)) = self.blocks[atomic_blk].term else {
                continue;
            };
            if merge_body == hdr || merge_body == latch {
                continue;
            }

            let mut atomic_info: Option<(u32, V)> = None;
            let mut atomic_blk_ok = true;
            for &id in &self.blocks[atomic_blk].body {
                let v = V::Inst(id);
                if let Some(args) = self.hist_call_args(v, "dx.op.atomicBinOp.i32") {
                    if atomic_info.is_some()
                        || args.len() != 7
                        || self.int_value(args[0]) != Some(78)
                        || self.int_value(args[2]) != Some(0)
                        || args[6] != V::Inst(cnt_id)
                        || uses[id as usize] != 0
                    {
                        atomic_blk_ok = false;
                        break;
                    }
                    atomic_info = Some((id, args[1]));
                } else if self.class(&effects, id) != Effect::Pure {
                    atomic_blk_ok = false;
                    break;
                }
            }
            let Some((atomic_id, atomic_handle)) = atomic_info else {
                continue;
            };
            if !atomic_blk_ok {
                continue;
            }

            // Validate `no_add` and `not_rep` reach `merge_body` (directly or via empty trampolines).
            let no_add_ok = no_add == merge_body
                || (preds[no_add] == [body]
                    && self.blocks[no_add].phis.is_empty()
                    && matches!(self.blocks[no_add].term, Some(Term::Br(t)) if t == merge_body));
            let not_rep_ok = not_rep == merge_body
                || (preds[not_rep] == [match_blk]
                    && self.blocks[not_rep].phis.is_empty()
                    && matches!(self.blocks[not_rep].term, Some(Term::Br(t)) if t == merge_body));
            if !no_add_ok || !not_rep_ok {
                continue;
            }

            // Inspect `merge_body` -> `Br(latch)` and `latch`'s `pend_back` phi.
            if !self.blocks[merge_body].phis.is_empty()
                || !matches!(self.blocks[merge_body].term, Some(Term::Br(t)) if t == latch)
            {
                continue;
            }
            let Op::Phi(latch_inc) = &self.insts[pend_back as usize].op else {
                continue;
            };
            if latch_inc.len() != 2 || !self.blocks[latch].phis.contains(&pend_back) {
                continue;
            }
            let next_pending = if latch_inc[0].1 == skip_pred
                && latch_inc[1].1 == merge_body
                && self.int_k(latch_inc[0].0) == Some((pend_w, 0))
            {
                latch_inc[1].0
            } else if latch_inc[1].1 == skip_pred
                && latch_inc[0].1 == merge_body
                && self.int_k(latch_inc[1].0) == Some((pend_w, 0))
            {
                latch_inc[0].0
            } else {
                continue;
            };

            // Verify `next_pending` retires `eq_v` lanes (0 when `eq_v` is true, 1 when `eq_v` is false).
            let retires_eq = |v: V| -> bool {
                let V::Inst(id) = v else { return false };
                match self.insts[id as usize].op {
                    Op::Bin(Bin::Xor, a, b) => {
                        let sel_v = if self.int_k(a) == Some((pend_w, 1)) {
                            b
                        } else if self.int_k(b) == Some((pend_w, 1)) {
                            a
                        } else {
                            return false;
                        };
                        if pend_w == 1 && sel_v == eq_v {
                            return true;
                        }
                        if let V::Inst(sid) = sel_v {
                            match self.insts[sid as usize].op {
                                Op::Select(c, t, f)
                                    if c == eq_v
                                        && self.int_k(t) == Some((pend_w, 1))
                                        && self.int_k(f) == Some((pend_w, 0)) =>
                                {
                                    true
                                }
                                Op::Cast(Cast::ZExt, inner) if inner == eq_v => true,
                                _ => false,
                            }
                        } else {
                            false
                        }
                    }
                    Op::Select(c, t, f)
                        if c == eq_v
                            && self.int_k(t) == Some((pend_w, 0))
                            && self.int_k(f) == Some((pend_w, 1)) =>
                    {
                        true
                    }
                    Op::Cast(Cast::ZExt, inner) if self.hist_bool_not(inner) == Some(eq_v) => true,
                    _ => false,
                }
            };
            if !retires_eq(next_pending) {
                continue;
            }

            // Check `latch` exit condition: `waveAnyTrue(pend_back != 0) && iter_next < bound` (`bound >= min_bound`).
            let is_wave_any_pending = |v: V| -> Option<u32> {
                let V::Inst(id) = v else { return None };
                let &[op, pred_v] = self.hist_call_args(v, "dx.op.waveAnyTrue")? else {
                    return None;
                };
                if self.int_value(op) != Some(113) {
                    return None;
                }
                if test_nonzero(pred_v, V::Inst(pend_back), pend_w) == Some(true) {
                    Some(id)
                } else {
                    None
                }
            };
            let is_iter_bound = |v: V| -> bool {
                let V::Inst(id) = v else { return false };
                let Op::Cmp(p, x, y) = self.insts[id as usize].op else {
                    return false;
                };
                let next_v = V::Inst(iter_next);
                match (p, x == next_v, y == next_v) {
                    (pred::IULT | pred::SLT, true, false) => {
                        self.int_k(y).is_some_and(|(w, k)| w == cnt_w && k >= min_bound)
                    }
                    (pred::IULE | pred::SLE, true, false) => {
                        self.int_k(y).is_some_and(|(w, k)| w == cnt_w && k >= min_bound - 1)
                    }
                    (pred::IUGT | pred::SGT, false, true) => {
                        self.int_k(x).is_some_and(|(w, k)| w == cnt_w && k >= min_bound)
                    }
                    (pred::IUGE | pred::SGE, false, true) => {
                        self.int_k(x).is_some_and(|(w, k)| w == cnt_w && k >= min_bound - 1)
                    }
                    _ => false,
                }
            };

            let latch_cond_ok = if latch_cont_true {
                let V::Inst(cid) = c_latch else { continue };
                match self.insts[cid as usize].op {
                    Op::Bin(Bin::And, a, b) => {
                        if let Some(wa) = is_wave_any_pending(a)
                            && is_iter_bound(b)
                        {
                            Some(wa)
                        } else if let Some(wb) = is_wave_any_pending(b)
                            && is_iter_bound(a)
                        {
                            Some(wb)
                        } else {
                            None
                        }
                    }
                    _ => is_wave_any_pending(c_latch),
                }
            } else if let Some(inner) = self.hist_bool_not(c_latch) {
                let V::Inst(cid) = inner else { continue };
                match self.insts[cid as usize].op {
                    Op::Bin(Bin::And, a, b) => {
                        if let Some(wa) = is_wave_any_pending(a)
                            && is_iter_bound(b)
                        {
                            Some(wa)
                        } else if let Some(wb) = is_wave_any_pending(b)
                            && is_iter_bound(a)
                        {
                            Some(wb)
                        } else {
                            None
                        }
                    }
                    _ => is_wave_any_pending(inner),
                }
            } else {
                None
            };
            let Some(wave_any_id) = latch_cond_ok else {
                continue;
            };

            // Collect all loop blocks and enforce strict isolation invariants.
            let mut loop_blocks = vec![hdr, body, match_blk, atomic_blk, merge_body, latch];
            if skip != latch {
                loop_blocks.push(skip);
            }
            if no_add != merge_body {
                loop_blocks.push(no_add);
            }
            if not_rep != merge_body {
                loop_blocks.push(not_rep);
            }
            let mut in_loop_blk = vec![false; n_blocks];
            let mut distinct_ok = true;
            for &b in &loop_blocks {
                if in_loop_blk[b] || b == pre || b == exit {
                    distinct_ok = false;
                    break;
                }
                in_loop_blk[b] = true;
            }
            if !distinct_ok {
                continue;
            }

            let preds_ok = loop_blocks.iter().all(|&b| {
                if b == hdr {
                    preds[b].iter().all(|&p| p == pre || p == latch)
                } else {
                    preds[b].iter().all(|&p| in_loop_blk[p])
                }
            });
            if !preds_ok {
                continue;
            }

            let mut in_loop_inst = vec![false; self.insts.len()];
            for &b in &loop_blocks {
                for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    in_loop_inst[id as usize] = true;
                }
            }

            let is_invariant = |v: V| !matches!(v, V::Inst(id) if in_loop_inst[id as usize]);
            if !is_invariant(bin)
                || !is_invariant(atomic_handle)
                || sentinel.is_some_and(|s| !is_invariant(s))
            {
                continue;
            }

            let mut in_atomic_blk = vec![false; self.insts.len()];
            for &id in &self.blocks[atomic_blk].body {
                in_atomic_blk[id as usize] = true;
            }
            let mut atomic_ops_ok = true;
            for &id in &self.blocks[atomic_blk].body {
                for_each_operand(&self.insts[id as usize].op, |v| {
                    if let V::Inst(u) = v
                        && in_loop_inst[u as usize]
                        && !in_atomic_blk[u as usize]
                        && u != first_id
                        && u != cnt_id
                    {
                        atomic_ops_ok = false;
                    }
                });
            }
            if !atomic_ops_ok {
                continue;
            }

            let mut ext_uses = vec![0u32; self.insts.len()];
            for &b in &loop_blocks {
                for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    ext_uses[id as usize] = uses[id as usize];
                }
            }
            for &b in &loop_blocks {
                for &id in self.blocks[b].phis.iter().chain(&self.blocks[b].body) {
                    for_each_operand(&self.insts[id as usize].op, |v| {
                        if let V::Inst(u) = v
                            && in_loop_inst[u as usize]
                        {
                            ext_uses[u as usize] -= 1;
                        }
                    });
                }
                if let Some(Term::CondBr(V::Inst(c), _, _)) = self.blocks[b].term
                    && in_loop_inst[c as usize]
                {
                    ext_uses[c as usize] -= 1;
                }
            }
            if loop_blocks
                .iter()
                .flat_map(|&b| self.blocks[b].phis.iter().chain(&self.blocks[b].body))
                .any(|&id| ext_uses[id as usize] != 0)
            {
                continue;
            }

            let mut allowed_lanes = vec![first_id, ballot_id, lane_id, cnt_id, wave_any_id];
            if let BallotShape::Wave64 { extra_allowed, .. } = &shape {
                for opt in extra_allowed.iter().flatten() {
                    allowed_lanes.push(*opt);
                }
            }
            let effects_ok = loop_blocks.iter().all(|&b| {
                self.blocks[b].body.iter().all(|&id| match self.class(&effects, id) {
                    Effect::Pure => true,
                    Effect::Writes => id == atomic_id,
                    Effect::Lanes => allowed_lanes.contains(&id),
                    Effect::Reads => false,
                })
            });
            if !effects_ok {
                continue;
            }

            // All safety invariants satisfied — rewrite `pre` -> (`atomic_blk` | `exit`).
            let i32t = self.int(32);
            let fouri32 = self.named_struct("dx.types.fouri32", vec![i32t; 4]);
            let wm = self.emit_dx_op(pre, "waveMatch.i32", Attr::NoUnwind, fouri32, 165, &[bin]);
            let m0 = self.extract(pre, wm, 0);
            let new_lane = self.emit_dx_op(pre, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
            let (first_lane, m1_opt) = if is_wave32 {
                let fl = self.emit_dx_op(pre, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[m0]);
                (fl, None)
            } else {
                let m1 = self.extract(pre, wm, 1);
                let k0 = self.i32(0);
                let k32 = self.i32(32);
                let m0_nz = self.cmp(pre, pred::NE, m0, k0);
                let lo_lane = self.emit_dx_op(pre, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[m0]);
                let hi_bit = self.emit_dx_op(pre, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[m1]);
                let hi_lane = self.bin(pre, Bin::Add, hi_bit, k32);
                let fl = self.select(pre, m0_nz, lo_lane, hi_lane);
                (fl, Some(m1))
            };
            let is_rep = self.cmp(pre, pred::EQ, first_lane, new_lane);
            let do_atomic = if let Some(sent_v) = sentinel {
                let is_valid = self.cmp(pre, pred::NE, bin, sent_v);
                self.bin(pre, Bin::And, is_valid, is_rep)
            } else {
                is_rep
            };
            self.blocks[pre].term = Some(Term::CondBr(do_atomic, atomic_blk, exit));

            // Emit count (`Countbits(m0)` for Wave32; `Countbits(m0) + Countbits(m1)` for Wave64)
            // inside `atomic_blk` right before `atomic_id`.
            let (cnt_new, hoisted_ids): (V, Vec<u32>) = if let Some(m1) = m1_opt {
                let c0 = self.emit_dx_op(atomic_blk, "unaryBits.i32", Attr::ReadNone, i32t, 31, &[m0]);
                let c1 = self.emit_dx_op(atomic_blk, "unaryBits.i32", Attr::ReadNone, i32t, 31, &[m1]);
                let sum = self.bin(atomic_blk, Bin::Add, c0, c1);
                let (V::Inst(c0i), V::Inst(c1i), V::Inst(si)) = (c0, c1, sum) else {
                    unreachable!();
                };
                (sum, vec![c0i, c1i, si])
            } else {
                let c0 = self.emit_dx_op(atomic_blk, "unaryBits.i32", Attr::ReadNone, i32t, 31, &[m0]);
                let V::Inst(c0i) = c0 else {
                    unreachable!();
                };
                (c0, vec![c0i])
            };
            if let Some(atom_pos) = self.blocks[atomic_blk].body.iter().position(|&id| id == atomic_id) {
                for &hid in &hoisted_ids {
                    if let Some(pos) = self.blocks[atomic_blk].body.iter().position(|&id| id == hid) {
                        self.blocks[atomic_blk].body.remove(pos);
                    }
                }
                let insert_at = self.blocks[atomic_blk]
                    .body
                    .iter()
                    .position(|&id| id == atomic_id)
                    .unwrap_or(atom_pos);
                for (offset, &hid) in hoisted_ids.iter().enumerate() {
                    self.blocks[atomic_blk].body.insert(insert_at + offset, hid);
                }
            }

            // Substitute `first_v -> bin` and `V::Inst(cnt_id) -> cnt_new` in `atomic_blk`.
            for &id in &self.blocks[atomic_blk].body {
                map_operands(&mut self.insts[id as usize].op, |v| {
                    if v == first_v {
                        bin
                    } else if v == V::Inst(cnt_id) {
                        cnt_new
                    } else {
                        v
                    }
                });
            }
            self.blocks[atomic_blk].term = Some(Term::Br(exit));

            // Update any `Phi` in `exit` that referenced `latch` to take the same loop-invariant
            // value from both `pre` and `atomic_blk`.
            for &phi_id in &self.blocks[exit].phis {
                if let Op::Phi(inc) = &mut self.insts[phi_id as usize].op {
                    let mut extra = Vec::new();
                    for (v, from) in inc.iter_mut() {
                        if *from == latch {
                            *from = pre;
                            extra.push((*v, atomic_blk));
                        }
                    }
                    inc.extend(extra);
                }
            }

            // Clear dead loop blocks (everything in `loop_blocks` except `atomic_blk`).
            for &b in &loop_blocks {
                if b == atomic_blk {
                    continue;
                }
                self.blocks[b].phis.clear();
                self.blocks[b].body.clear();
                self.blocks[b].term = Some(Term::Ret);
                preds[b].clear();
            }
            preds[atomic_blk].clear();
            preds[atomic_blk].push(pre);
            preds[exit].retain(|&p| p != latch);
            preds[exit].push(pre);
            preds[exit].push(atomic_blk);
            any = true;
        }

        if any {
            self.prune();
        }
        any
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::{Attr, Bin, Op, Term, V, pred};
    use crate::emit::bitcode::opt::ALL;
    use crate::emit::shader::Shader;

    fn build_histogram_shader(
        wave64: bool,
        atomic_op: u32,
        use_atomic_ret: bool,
        extra_side_effect: bool,
    ) -> (Shader, V) {
        let mut s = Shader::new(false);
        s.threads = Some([if wave64 { 64 } else { 32 }, 1, 1]);
        s.wave_size = Some(if wave64 { 64 } else { 32 });
        let pre = s.entry;
        let i1t = s.t.i1;
        let i8t = s.m.int(8);
        let i32t = s.t.i32;
        let fouri32 = s.m.named_struct("dx.types.fouri32", vec![i32t; 4]);

        let k0 = s.m.i32(0);
        let k1 = s.m.i32(1);
        let k2 = s.m.i32(2);
        let k32 = s.m.i32(32);
        let k_bound = s.m.i32(if wave64 { 64 } else { 32 });
        let k_sent = s.m.i32(65535);
        let btrue = s.m.bool(true);
        let undef_i32 = s.m.undef(i32t);
        let k0_i8 = s.m.int_const(i8t, 0);
        let k1_i8 = s.m.int_const(i8t, 1);

        let handle = s.root_uav_handle(0);
        let bin = s.op(pre, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);

        let hdr = s.m.new_block();
        let skip = s.m.new_block();
        let body = s.m.new_block();
        let match_blk = s.m.new_block();
        let no_add = s.m.new_block();
        let atomic_blk = s.m.new_block();
        let not_rep = s.m.new_block();
        let merge_body = s.m.new_block();
        let latch = s.m.new_block();
        let exit = s.m.new_block();

        s.m.terminate(pre, Term::Br(hdr));

        let iter_phi = s.m.phi(hdr, i32t);
        let pend_phi = s.m.phi(hdr, i32t);
        let is_pend = s.m.cmp(hdr, pred::NE, pend_phi, k0);
        s.m.terminate(hdr, Term::CondBr(is_pend, body, skip));

        s.m.terminate(skip, Term::Br(latch));

        let first = s.m.emit_dx_op(body, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[bin]);
        let eq = s.m.cmp(body, pred::EQ, first, bin);
        let not_sent = s.m.cmp(body, pred::NE, bin, k_sent);
        let do_match = s.m.bin(body, Bin::And, eq, not_sent);
        s.m.terminate(body, Term::CondBr(do_match, match_blk, no_add));

        s.m.terminate(no_add, Term::Br(merge_body));

        let cnt = s.m.emit_dx_op(match_blk, "waveActiveOp.i32", Attr::NoUnwind, i32t, 119, &[k1, k0_i8, k1_i8]);
        let lane = s.m.emit_dx_op(match_blk, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
        let ballot = s.m.emit_dx_op(match_blk, "waveActiveBallot", Attr::NoUnwind, fouri32, 116, &[btrue]);
        let mask0 = s.m.extract(match_blk, ballot, 0);
        let rep_lane = if wave64 {
            let mask1 = s.m.extract(match_blk, ballot, 1);
            let m0_nz = s.m.cmp(match_blk, pred::NE, mask0, k0);
            let lo = s.m.emit_dx_op(match_blk, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[mask0]);
            let hi_bit = s.m.emit_dx_op(match_blk, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[mask1]);
            let hi = s.m.bin(match_blk, Bin::Add, hi_bit, k32);
            s.m.select(match_blk, m0_nz, lo, hi)
        } else {
            s.m.emit_dx_op(match_blk, "unaryBits.i32", Attr::ReadNone, i32t, 32, &[mask0])
        };
        let is_rep = s.m.cmp(match_blk, pred::EQ, rep_lane, lane);
        s.m.terminate(match_blk, Term::CondBr(is_rep, atomic_blk, not_rep));

        s.m.terminate(not_rep, Term::Br(merge_body));

        let byte_off = s.m.bin(atomic_blk, Bin::Shl, first, k2);
        let op_k = s.m.i32(atomic_op);
        let orig = s.m.emit_dx_op(
            atomic_blk,
            "atomicBinOp.i32",
            Attr::NoUnwind,
            i32t,
            78,
            &[handle, op_k, byte_off, undef_i32, undef_i32, cnt],
        );
        if use_atomic_ret {
            let _ = s.m.emit_dx_op(
                atomic_blk,
                "atomicBinOp.i32",
                Attr::NoUnwind,
                i32t,
                78,
                &[handle, k0, k0, undef_i32, undef_i32, orig],
            );
        }
        if extra_side_effect {
            let _ = s.m.emit_dx_op(
                atomic_blk,
                "atomicBinOp.i32",
                Attr::NoUnwind,
                i32t,
                78,
                &[handle, k0, k0, undef_i32, undef_i32, k1],
            );
        }
        s.m.terminate(atomic_blk, Term::Br(merge_body));

        let eq_i32 = s.m.select(merge_body, eq, k1, k0);
        let next_pend = s.m.bin(merge_body, Bin::Xor, eq_i32, k1);
        s.m.terminate(merge_body, Term::Br(latch));

        let pend_back = s.m.phi(latch, i32t);
        s.m.set_phi(pend_back, vec![(k0, skip), (next_pend, merge_body)]);
        let iter_next = s.m.bin(latch, Bin::Add, iter_phi, k1);
        let pend_nz = s.m.cmp(latch, pred::NE, pend_back, k0);
        let any_pend = s.m.emit_dx_op(latch, "waveAnyTrue", Attr::NoUnwind, i1t, 113, &[pend_nz]);
        let in_bound = s.m.cmp(latch, pred::IULT, iter_next, k_bound);
        let keep_going = s.m.bin(latch, Bin::And, any_pend, in_bound);
        s.m.terminate(latch, Term::CondBr(keep_going, hdr, exit));

        s.m.set_phi(iter_phi, vec![(k0, pre), (iter_next, latch)]);
        s.m.set_phi(pend_phi, vec![(k1, pre), (pend_back, latch)]);

        s.m.terminate(exit, Term::Ret);
        (s, bin)
    }

    #[test]
    fn rewrite_wave_histogram_wave32_and_wave64_emit_wavematch_and_validate_dxil() {
        let prev_opt = crate::emit::TEST_RAY_BIN_OPT.replace(Some(true));
        for wave64 in [false, true] {
            let prev_w64 = crate::emit::lower::TEST_HOST_WAVE64.replace(Some(wave64));
            let (mut s, bin) = build_histogram_shader(wave64, 0, false, false);
            s.m.optimise_in(ALL, !wave64);

            let reached = s.m.reached();
            let live_calls = |name: &str| -> Vec<&[V]> {
                (0..s.m.blocks.len())
                    .filter(|&b| reached[b])
                    .flat_map(|b| s.m.blocks[b].body.iter().copied())
                    .filter_map(|id| s.m.hist_call_args(V::Inst(id), name))
                    .collect()
            };

            assert!(live_calls("dx.op.waveReadLaneFirst.i32").is_empty());
            assert!(live_calls("dx.op.waveActiveBallot").is_empty());
            assert!(live_calls("dx.op.waveActiveOp.i32").is_empty());
            assert!(live_calls("dx.op.waveAnyTrue").is_empty());

            let wm = live_calls("dx.op.waveMatch.i32");
            assert_eq!(wm.len(), 1);
            assert_eq!(s.m.int_value(wm[0][0]), Some(165));
            assert_eq!(wm[0][1], bin);

            let ub = live_calls("dx.op.unaryBits.i32");
            let fbl_count = ub.iter().filter(|a| s.m.int_value(a[0]) == Some(32)).count();
            let cb_count = ub.iter().filter(|a| s.m.int_value(a[0]) == Some(31)).count();
            if wave64 {
                assert_eq!((fbl_count, cb_count), (2, 2), "Wave64 must inspect both m0 and m1");
            } else {
                assert_eq!((fbl_count, cb_count), (1, 1), "Wave32 inspects m0 only");
            }

            let atomics = live_calls("dx.op.atomicBinOp.i32");
            assert_eq!(atomics.len(), 1);
            assert_eq!(s.m.int_value(atomics[0][0]), Some(78));
            assert_eq!(s.m.int_value(atomics[0][2]), Some(0));
            let cnt_arg = atomics[0][6];
            if wave64 {
                let V::Inst(cid) = cnt_arg else { panic!("expected Add(Countbits(m0), Countbits(m1))") };
                assert!(matches!(s.m.insts[cid as usize].op, Op::Bin(Bin::Add, _, _)));
            } else {
                assert!(s.m.hist_unary_arg(cnt_arg, "dx.op.unaryBits.i32", 31).is_some());
            }

            let mut blob = s.finish();
            crate::emit::lower::TEST_HOST_WAVE64.set(prev_w64);
            if let Some(path) = crate::emit::validator::Validator::default_path() {
                let mut v = crate::emit::validator::Validator::load(Some(&path)).expect("load dxil.dll");
                v.validate(&mut blob)
                    .expect("DXIL validation of rewritten WaveMatch histogram shader");
            }
        }
        crate::emit::TEST_RAY_BIN_OPT.set(prev_opt);
    }

    #[test]
    fn rewrite_wave_histogram_rejects_unsafe_cases_and_wave32_on_wave64() {
        for (label, atomic_op, use_ret, extra) in [
            ("used_return", 0, true, false),
            ("non_add_op", 1, false, false),
            ("extra_side_effect", 0, false, true),
        ] {
            let (mut s, _) = build_histogram_shader(false, atomic_op, use_ret, extra);
            let changed = s.m.rewrite_wave_histogram_loops(true);
            assert!(!changed, "histogram loop must NOT be rewritten for case `{label}`");
            assert!(!s.m.funcs.iter().any(|f| f.name == "dx.op.waveMatch.i32"));
        }

        // A 32-bit-only ballot loop MUST NOT be rewritten when running on Wave64 (`wave32=false`,
        // `host_max_wave() == 64` on AMD RDNA 2).
        let (mut s_w32, _) = build_histogram_shader(false, 0, false, false);
        let prev_max = crate::emit::lower::TEST_HOST_WAVE64.replace(Some(true));
        let changed = s_w32.m.rewrite_wave_histogram_loops(false);
        crate::emit::lower::TEST_HOST_WAVE64.set(prev_max);
        assert!(!changed, "32-bit-only ballot loop must NOT rewrite as Wave64");
    }
}
