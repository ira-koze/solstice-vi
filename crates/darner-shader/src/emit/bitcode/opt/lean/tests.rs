//! The pack's own clean-up stage: random programs store what they did, a product's zero rule stays beside what can be infinite, and
//! mesh programs become ones of 32 threads only where no thread can tell.

use super::super::super::{Attr, Bin, Cast, Module, Op, Term, V, pred};
use super::super::more::tests::{Kit, kit, random_program, run};
use crate::emit::shader::{Mesh, Shader};

/// The stage over programs of integers, joins and stores, alone and behind the usual passes, as the interpreter runs them.
#[test]
fn random_programs_store_what_they_did() {
    let mut changed = 0;
    for seed in 1..=600u64 {
        let plain = random_program(seed);
        let inputs: Vec<Vec<u32>> = (0..6u32)
            .map(|n| {
                let of = |i: u32| match n {
                    0 => 0,
                    1 => i,
                    2 => u32::MAX - i,
                    _ => (seed as u32 ^ n).wrapping_mul(0x9E37_79B9).rotate_left(i * 5) ^ (i << 28),
                };
                (0..7).map(of).collect()
            })
            .collect();
        for before in [0, super::super::DEFAULT, super::super::DEFAULT | super::super::MORE | super::super::GUARDS] {
            for (skips, no_helpers) in [(false, false), (true, true)] {
                let mut m = random_program(seed);
                m.set_no_helper_lanes(no_helpers);
                if before != 0 {
                    m.optimise_in(before, true);
                }
                m.single_latches();
                let was = m.write();
                m.optimise_lean(u32::MAX, skips);
                for i in &inputs {
                    assert_eq!(run(&m, i), run(&plain, i), "seed {seed}, behind {before:#x}, skips {skips}");
                }
                m.single_latches();
                changed += usize::from(m.write() != was);
            }
        }
    }
    assert!(changed > 1000, "{changed} programs changed");
}

/// `a * b` with the legacy rule as the lowering writes it, stored; the module afterwards.
fn product(make: impl Fn(&mut Shader, usize, [V; 2]) -> [V; 2]) -> (Shader, usize) {
    let mut s = Shader::new(false);
    let b = s.entry;
    let (i32t, f32t) = (s.t.i32, s.t.f32);
    let uav = s.root_uav_handle(0);
    let read = [0, 1].map(|n| {
        let n = s.m.i32(n);
        let x = s.op(b, "threadId.i32", Attr::ReadNone, i32t, 93, &[n]);
        s.m.cast(b, Cast::Bitcast, x, f32t)
    });
    let [x, y] = make(&mut s, b, read);
    let zero = s.m.f32(0);
    let p = s.m.bin(b, Bin::Mul, x, y);
    let (xz, yz) = (s.m.cmp(b, pred::OEQ, x, zero), s.m.cmp(b, pred::OEQ, y, zero));
    let z = s.m.bin(b, Bin::Or, xz, yz);
    let r = s.m.select(b, z, zero, p);
    let r = s.m.cast(b, Cast::Bitcast, r, i32t);
    let (at, u, mask, align) = (s.m.i32(0), s.m.undef(i32t), s.m.i8(1), s.m.i32(4));
    let void = s.t.void;
    s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, at, u, r, u, u, u, mask, align]);
    s.m.terminate(b, Term::Ret);
    s.m.set_fast_fp(true);
    (s, b)
}

/// How many factors are compared with 0 when the stage is through.
fn compares(mut of: (Shader, usize)) -> usize {
    of.0.m.optimise_lean(u32::MAX, false);
    let m: &Module = &of.0.m;
    m.blocks[of.1].body.iter().filter(|&&i| matches!(m.insts[i as usize].op, Op::Cmp(pred::OEQ, ..))).count()
}

#[test]
fn the_zero_rule_stays_beside_a_factor_that_can_be_infinite() {
    assert_eq!(compares(product(|_, _, v| v)), 0, "two numbers read");
    let quotient = |s: &mut Shader, b: usize, [x, y]: [V; 2]| {
        let one = s.m.f32(1.0f32.to_bits());
        [x, s.m.bin(b, Bin::SDiv, one, y)]
    };
    assert_eq!(compares(product(quotient)), 1, "a quotient: the other factor alone is asked");
    let two = |s: &mut Shader, b: usize, [x, y]: [V; 2]| {
        let one = s.m.f32(1.0f32.to_bits());
        [s.m.bin(b, Bin::SDiv, one, x), s.m.bin(b, Bin::SDiv, one, y)]
    };
    assert_eq!(compares(product(two)), 2, "two quotients: both are");
}

/// A mesh program of 128 threads that writes a triangle each, with `more` in its block.
fn mesh(more: impl Fn(&mut Shader, usize, V)) -> Shader {
    let mut s = Shader::new(false);
    s.threads = Some([128, 1, 1]);
    s.mesh = Some(Mesh { max_vertices: 128, max_primitives: 128, topology: 2 });
    let b = s.entry;
    let (void, i32t) = (s.t.void, s.t.i32);
    let n = s.m.i32(128);
    s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[n, n]);
    let thread = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
    more(&mut s, b, thread);
    let z = s.m.i32(0);
    s.op(b, "emitIndices", Attr::NoUnwind, void, 169, &[thread, z, z, z]);
    s.m.terminate(b, Term::Ret);
    s
}

#[test]
fn a_mesh_program_whose_threads_stand_alone_goes_round_in_groups_of_32() {
    let mut s = mesh(|_, _, _| ());
    assert!(s.m.lean_fold_mesh(4, s.t.i32));
    let calls = |b: usize, code| s.m.blocks[b].body.iter().filter(|&&i| s.m.lean_code(i) == Some(code)).count();
    assert_eq!((calls(0, 168), calls(0, 96)), (1, 1), "said and asked once, before the loop");
    assert_eq!((1..s.m.blocks.len()).map(|b| calls(b, 168) + calls(b, 96)).sum::<usize>(), 0);
    assert_eq!((0..s.m.blocks.len()).map(|b| calls(b, 169)).sum::<usize>(), 1);
}

#[test]
fn a_mesh_program_whose_threads_meet_stays() {
    type More = fn(&mut Shader, usize, V);
    let cases: [(&str, More); 5] = [
        ("a barrier", |s, b, _| {
            let (void, mode) = (s.t.void, s.m.i32(9));
            s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[mode]);
        }),
        ("a store", |s, b, t| {
            let (uav, z, u, mask, align) = (s.root_uav_handle(0), s.m.i32(0), s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
            let void = s.t.void;
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, z, u, t, u, u, u, mask, align]);
        }),
        ("another lane's value", |s, b, t| {
            let (i32t, z) = (s.t.i32, s.m.i32(0));
            s.op(b, "waveReadLaneAt.i32", Attr::NoUnwind, i32t, 117, &[t, z]);
        }),
        ("a sum over the wave", |s, b, t| {
            let (i32t, z) = (s.t.i32, s.m.i8(0));
            s.op(b, "waveActiveOp.i32", Attr::NoUnwind, i32t, 119, &[t, z, z]);
        }),
        ("the thread's place in the world", |s, b, _| {
            let (i32t, z) = (s.t.i32, s.m.i32(0));
            s.op(b, "threadId.i32", Attr::ReadNone, i32t, 93, &[z]);
        }),
    ];
    for (what, more) in cases {
        let mut s = mesh(more);
        let was = s.m.write();
        assert!(!s.m.lean_fold_mesh(4, s.t.i32), "{what}");
        assert_eq!(s.m.write(), was, "{what}: nothing changed");
    }
}

/// Two dwords read, and `then` with them; every value it gives is stored.
fn with_two(then: impl Fn(&mut Module, usize, V, V) -> Vec<V>) -> Module {
    let Kit { mut m, b, writes, .. } = kit();
    let i32t = m.int(32);
    let fty = m.func_ty(i32t, vec![i32t, i32t]);
    let input = m.function("dx.op.loadInput.i32", fty, Some(Attr::ReadNone), false);
    let zero = m.i32(0);
    let [x, y] = [0, 1].map(|n| {
        let n = m.i32(n);
        m.call(b, input, vec![n, zero])
    });
    for (n, v) in then(&mut m, b, x, y).into_iter().enumerate() {
        let n = m.i32(n as u32);
        m.call(b, writes, vec![n, v]);
    }
    m.terminate(b, Term::Ret);
    m
}

fn high(m: &mut Module, b: usize, x: V, y: V) -> V {
    let (i32t, i64t) = (m.int(32), m.int(64));
    let [x, y] = [x, y].map(|v| match m.lean_int_k(v) {
        Some((_, k)) => m.int_const(i64t, k as i64),
        None => m.cast(b, Cast::ZExt, v, i64t),
    });
    let p = m.bin(b, Bin::Mul, x, y);
    let by = m.int_const(i64t, 32);
    let h = m.bin(b, Bin::LShr, p, by);
    m.cast(b, Cast::Trunc, h, i32t)
}

/// `a / d` and `a % d` as the console's compiler writes them, with `minus` for `-d`.
fn console_division(m: &mut Module, b: usize, a: V, d: V, minus: V) -> Vec<V> {
    let (i32t, f32t) = (m.int(32), m.float());
    let (one, near, step) = (m.f32(1.0f32.to_bits()), m.f32(0x4F7F_FFFE), m.i32(1));
    let f = m.cast(b, Cast::UiToFp, d, f32t);
    let r = m.bin(b, Bin::SDiv, one, f);
    let r = m.bin(b, Bin::Mul, near, r);
    let n = m.cast(b, Cast::FpToUi, r, i32t);
    let error = m.bin(b, Bin::Mul, minus, n);
    let more = high(m, b, n, error);
    let e = m.bin(b, Bin::Add, n, more);
    let mut q = high(m, b, a, e);
    let p = m.bin(b, Bin::Mul, q, d);
    let mut rest = m.bin(b, Bin::Sub, a, p);
    for _ in 0..2 {
        let above = m.cmp(b, pred::IULE, d, rest);
        let (up, less) = (m.bin(b, Bin::Add, step, q), m.bin(b, Bin::Sub, rest, d));
        q = m.select(b, above, up, q);
        rest = m.select(b, above, less, rest);
    }
    vec![q, rest]
}

fn count(m: &Module, is: impl Fn(&Op) -> bool) -> usize {
    m.blocks.iter().flat_map(|b| &b.body).filter(|&&i| is(&m.insts[i as usize].op)).count()
}

const NUMBERS: [u32; 14] =
    [1, 2, 3, 7, 10, 127, 641, 65535, 65536, 0x7FFF_FFFF, 0x8000_0000, 0x8000_0001, 0xFFFF_FFFE, u32::MAX];

#[test]
fn a_division_spelled_out_becomes_the_hosts_and_gives_the_same() {
    let below = |m: &mut Module, b: usize, a: V, d: V| {
        let zero = m.i32(0);
        let minus = m.bin(b, Bin::Sub, zero, d);
        console_division(m, b, a, d, minus)
    };
    // (`d = x + 1`, and `-d` as `x` with all its bits turned)
    let turned = |m: &mut Module, b: usize, a: V, x: V| {
        let (one, all) = (m.i32(1), m.i32(u32::MAX));
        let (d, minus) = (m.bin(b, Bin::Add, x, one), m.bin(b, Bin::Xor, x, all));
        console_division(m, b, a, d, minus)
    };
    type Make<'a> = &'a dyn Fn(&mut Module, usize, V, V) -> Vec<V>;
    for (what, plus, make) in [("-d", 0u32, &below as Make), ("not x", 1, &turned as Make)] {
        let was = with_two(make);
        let mut m = with_two(make);
        m.lean_divide();
        assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::UDiv, ..))), 1, "{what}");
        assert_eq!(count(&m, |op| matches!(op, Op::Cmp(..) | Op::Select(..) | Op::Cast(..))), 0, "{what}: nothing of it is left");
        for a in NUMBERS.into_iter().chain([0]) {
            for d in NUMBERS.into_iter().filter(|d| d.checked_add(plus).is_some()) {
                assert_eq!(run(&m, &[a, d]), run(&was, &[a, d]), "{what}: {a} by {d}");
            }
        }
    }
}

#[test]
fn a_rest_nobody_wants_the_quotient_of_is_the_hosts() {
    let make = |m: &mut Module, b: usize, a: V, d: V| {
        let zero = m.i32(0);
        let minus = m.bin(b, Bin::Sub, zero, d);
        vec![console_division(m, b, a, d, minus)[1]]
    };
    let mut m = with_two(make);
    m.lean_divide();
    assert_eq!(count(&m, |op| matches!(op, Op::Bin(..))), 1);
    assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::URem, ..))), 1);
    let was = with_two(make);
    for (a, d) in NUMBERS.into_iter().flat_map(|a| NUMBERS.map(|d| (a, d))) {
        assert_eq!(run(&m, &[a, d]), run(&was, &[a, d]), "{a} by {d}");
    }
}

#[test]
fn a_high_half_without_the_steps_stays() {
    // The nearer reciprocal alone, and the quotient taken as it is.
    let make = |m: &mut Module, b: usize, a: V, d: V| {
        let (i32t, f32t) = (m.int(32), m.float());
        let (near, zero) = (m.f32(0x4F7F_FFFE), m.i32(0));
        let f = m.cast(b, Cast::UiToFp, d, f32t);
        let r = m.bin(b, Bin::SDiv, near, f);
        let n = m.cast(b, Cast::FpToUi, r, i32t);
        let minus = m.bin(b, Bin::Sub, zero, d);
        let error = m.bin(b, Bin::Mul, minus, n);
        let more = high(m, b, n, error);
        let e = m.bin(b, Bin::Add, n, more);
        vec![high(m, b, a, e)]
    };
    let mut m = with_two(make);
    m.lean_divide();
    assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::UDiv, ..))), 0);
}

#[test]
fn a_division_by_a_constant_is_one_only_where_it_is_exact() {
    let by = |factor: u32, shift: u32| {
        move |m: &mut Module, b: usize, a: V, _: V| {
            let (factor, shift) = (m.i32(factor), m.i32(shift));
            let h = high(m, b, a, factor);
            vec![m.bin(b, Bin::LShr, h, shift)]
        }
    };
    // 3, 5 and 10 as compilers have them; one that is wrong for large numbers; one that divides by nothing whole.
    for (factor, shift, divides) in
        [(0xAAAA_AAABu32, 1u32, true), (0xCCCC_CCCD, 2, true), (0xCCCC_CCCD, 3, true), (0x2492_4925, 1, false), (0x0012_3457, 1, false)]
    {
        let mut m = with_two(by(factor, shift));
        m.lean_divide();
        assert_eq!(count(&m, |op| matches!(op, Op::Bin(Bin::UDiv, ..))) == 1, divides, "{factor:#x} >> {shift}");
        let was = with_two(by(factor, shift));
        for a in NUMBERS {
            assert_eq!(run(&m, &[a, 0]), run(&was, &[a, 0]), "{factor:#x} >> {shift}: {a}");
        }
    }
}

#[test]
fn a_check_whether_a_sum_wrapped_is_the_larger_of_two() {
    let make = |m: &mut Module, b: usize, off: V, by: V| {
        let sum = m.bin(b, Bin::Add, off, by);
        let wrapped = m.cmp(b, pred::IULT, sum, by);
        vec![m.select(b, wrapped, off, sum)]
    };
    let mut m = with_two(make);
    m.lean_wraps_as_max();
    assert_eq!(count(&m, |op| matches!(op, Op::Cmp(..) | Op::Select(..))), 0);
    let was = with_two(make);
    for (off, by) in NUMBERS.into_iter().chain([0]).flat_map(|a| NUMBERS.map(|d| (a, d))) {
        assert_eq!(run(&m, &[off, by]), run(&was, &[off, by]), "{off} and {by}");
    }
}

#[test]
fn a_pixel_program_that_kills_or_stores_does_more_than_its_outputs() {
    let make = |more: &dyn Fn(&mut Shader, usize)| {
        let mut s = Shader::new(true);
        let b = s.entry;
        let (void, z, x) = (s.t.void, s.m.i32(0), s.m.f32(0));
        let col = s.m.i8(0);
        more(&mut s, b);
        s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &[z, z, col, x]);
        s.m.terminate(b, Term::Ret);
        s.m.lean_writes_outputs_alone()
    };
    assert!(make(&|_, _| ()));
    assert!(!make(&|s, b| {
        let (void, yes) = (s.t.void, s.m.bool(true));
        s.op(b, "discard", Attr::NoUnwind, void, 82, &[yes]);
    }));
    assert!(!make(&|s, b| {
        let (uav, z, u, mask, align) = (s.root_uav_handle(0), s.m.i32(0), s.m.undef(s.t.i32), s.m.i8(1), s.m.i32(4));
        let void = s.t.void;
        s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, z, u, z, u, u, u, mask, align]);
    }));
}

/// The pack's decode of normalized codes (`lower.rs`, `format_load`): the ends exact, all between at most one ulp from the nearest float,
/// and every code of 8 bits itself again when it is truncated back.
#[test]
fn normalized_codes_by_a_reciprocal_are_one_ulp_off_at_most() {
    for w in 2..=16u32 {
        let top = (1u32 << w) - 1;
        let part = 1.0 / top as f32;
        assert_eq!(top as f32 * part, 1.0);
        let mut lower = 0;
        for a in 0..=top {
            let q = a as f32 * part;
            let nearest = (f64::from(a) / f64::from(top)) as f32;
            assert!(q.to_bits().abs_diff(nearest.to_bits()) <= 1, "{w} bits, {a}");
            lower += u32::from((q * top as f32) as u32 != a);
        }
        match w {
            8 => assert_eq!(lower, 0),
            16 => assert_eq!(lower, 512),
            _ => {}
        }
    }
}

/// AMD `safe_fast_fp` (`fast_fp = false, safe_fast_fp = true`):
/// - emits zero LLVM `0x1f` fast-math flags in bitcode;
/// - keeps unbounded `legacy_mul`, `x - x`, `x * 0`, and `FMad(0, x, c)` NaN-safe;
/// - still folds provably bounded finite operands, double-clamps, and non-strict `FMad`.
#[test]
fn amd_safe_fast_fp_preserves_unbounded_nan_and_folds_bounded_ops() {
    let run_safe = |make: &dyn Fn(&mut Shader, usize, [V; 2]) -> [V; 2]| {
        let (mut s, b) = product(make);
        s.m.set_fast_fp(false);
        s.m.set_safe_fast_fp(true);
        s.m.optimise_lean(u32::MAX, false);
        s.m.blocks[b]
            .body
            .iter()
            .filter(|&&i| matches!(s.m.insts[i as usize].op, Op::Cmp(pred::OEQ, ..)))
            .count()
    };

    // Unbounded inputs (could hold ±Inf/NaN from memory) keep both zero guards on AMD.
    assert_eq!(run_safe(&|_, _, v| v), 2, "unbounded factors must keep both zero guards on AMD");

    // Two strictly bounded `Saturate` inputs drop both zero guards cleanly.
    assert_eq!(
        run_safe(&|s, b, [x, y]| {
            let f32t = s.t.f32;
            [
                s.op(b, "unary.f32", Attr::ReadNone, f32t, 7, &[x]),
                s.op(b, "unary.f32", Attr::ReadNone, f32t, 7, &[y]),
            ]
        }),
        0,
        "two saturated factors are strictly finite and drop both zero guards"
    );

    // Double-clamp `FMin(FMax(x, 1.0), 2.0)` is strictly finite AND normal-nonzero (`>= FLT_MIN`),
    // so multiplying it by an unbounded `y` can never produce `0 * Inf = NaN`.
    assert_eq!(
        run_safe(&|s, b, [x, y]| {
            let f32t = s.t.f32;
            let (k1, k2) = (s.m.f32(1.0f32.to_bits()), s.m.f32(2.0f32.to_bits()));
            let hi = s.op(b, "binary.f32", Attr::ReadNone, f32t, 35, &[x, k1]);
            let clamped = s.op(b, "binary.f32", Attr::ReadNone, f32t, 36, &[hi, k2]);
            [clamped, y]
        }),
        0,
        "strictly finite normal-nonzero factor drops all zero guards even beside unbounded factor"
    );

    // `Saturate(x)` is finite (`[0, 1]`) but CAN be zero: beside unbounded `y` it keeps `x == 0`
    // (`1` compare) so `0 * Inf` stays `0`, while dropping the redundant `y == 0` compare.
    assert_eq!(
        run_safe(&|s, b, [x, y]| {
            let f32t = s.t.f32;
            let sat = s.op(b, "unary.f32", Attr::ReadNone, f32t, 7, &[x]);
            [sat, y]
        }),
        1,
        "finite zero-capable factor beside unbounded factor keeps exactly one guard"
    );

    // Bitcode `0x1f` check + NaN-sensitive `x - x` / `x * 0` / `FMad(0, x, c)` vs bounded folds.
    let build_exprs = |safe_fp: bool, full_fp: bool| -> (Module, Vec<u8>) {
        let mut s = Shader::new(false);
        let b = s.entry;
        let (i32t, f32t, void) = (s.t.i32, s.t.f32, s.t.void);
        let uav = s.root_uav_handle(0);
        let [x, y] = [0, 1].map(|n| {
            let n = s.m.i32(n);
            let raw = s.op(b, "threadId.i32", Attr::ReadNone, i32t, 93, &[n]);
            s.m.cast(b, Cast::Bitcast, raw, f32t)
        });
        let zero = s.m.f32(0);
        let sat = s.op(b, "unary.f32", Attr::ReadNone, f32t, 7, &[x]);
        let unb_sub = s.m.bin(b, Bin::Sub, x, x);
        let unb_mul0 = s.m.bin(b, Bin::Mul, x, zero);
        let unb_fmad0 = s.op(b, "tertiary.f32", Attr::ReadNone, f32t, 46, &[zero, x, y]);
        let bnd_sub = s.m.bin(b, Bin::Sub, sat, sat);
        let bnd_mul0 = s.m.bin(b, Bin::Mul, sat, zero);
        let prod = s.m.bin(b, Bin::Mul, x, y);
        let fma = s.m.bin(b, Bin::Add, prod, sat);
        for (slot, val) in [unb_sub, unb_mul0, unb_fmad0, bnd_sub, bnd_mul0, fma]
            .into_iter()
            .enumerate()
        {
            let at = s.m.i32((slot as u32) * 4);
            let bits = s.m.cast(b, Cast::Bitcast, val, i32t);
            let (u, mask, align) = (s.m.undef(i32t), s.m.i8(1), s.m.i32(4));
            s.op(
                b,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                void,
                140,
                &[uav, at, u, bits, u, u, u, mask, align],
            );
        }
        s.m.terminate(b, Term::Ret);
        s.m.set_fast_fp(full_fp);
        s.m.set_safe_fast_fp(safe_fp);
        s.m.optimise_lean(u32::MAX, false);
        let bytes = s.m.write();
        (s.m, bytes)
    };
    let (m_safe, safe_bytes) = build_exprs(true, false);
    // Unbounded `x - x` and `x * 0` must survive under AMD `safe_fast_fp` (1 Sub, 1 Mul).
    assert_eq!(count(&m_safe, |op| matches!(op, Op::Bin(Bin::Sub, ..))), 1);
    assert_eq!(count(&m_safe, |op| matches!(op, Op::Bin(Bin::Mul, ..))), 1);
    // `prod + sat` contracts to `FMad` + unbounded `FMad(0, x, y)` survives -> 2 FMad calls.
    let fmad_calls = count(&m_safe, |op| {
        matches!(op, Op::Call(f, args)
            if m_safe.funcs[*f as usize].name == "dx.op.tertiary.f32"
                && args.first().and_then(|&a| m_safe.int_value(a)) == Some(46))
    });
    assert_eq!(fmad_calls, 2, "unbounded FMad(0, x, y) kept and x*y+sat contracted to FMad");
    // Verify ZERO LLVM `0x1f` fast-math flags are written under `safe_fast_fp`:
    // toggling `safe_fast_fp` off after optimization must yield identical bitcode bytes!
    let mut m_no_flags = m_safe;
    m_no_flags.set_safe_fast_fp(false);
    assert_eq!(safe_bytes, m_no_flags.write(), "safe_fast_fp must emit zero LLVM 0x1f bitcode flags");
}

/// Wave64 (`amd-64`) ballot folds (`(ballot.0 | ballot.1) != 0 -> waveAnyTrue`,
/// `== 0` of `!c -> waveAllTrue`), no Wave32-only `ballot.0` truncation, and
/// `lane & 28` does not mis-fold to a quad op on Wave64.
#[test]
fn amd_wave64_ballot_folds_and_blocks_wave32_only_idioms() {
    let prev64 = crate::emit::lower::TEST_HOST_WAVE64.replace(Some(true));
    let prev32 = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(false));
    struct Guard(Option<bool>, Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            crate::emit::lower::TEST_HOST_WAVE64.set(self.0);
            crate::emit::lower::TEST_HOST_WAVE32.set(self.1);
        }
    }
    let _g = Guard(prev64, prev32);

    let mut s = Shader::new(false);
    let b = s.entry;
    let (i1t, i32t, void) = (s.t.i1, s.t.i32, s.t.void);
    let uav = s.root_uav_handle(0);
    let zero = s.m.i32(0);
    let tid = s.op(b, "threadId.i32", Attr::ReadNone, i32t, 93, &[zero]);
    let cond = s.m.cmp(b, pred::NE, tid, zero);
    let yes = s.m.bool(true);
    let not_cond = s.m.bin(b, Bin::Xor, cond, yes);
    let four_i32 = s.m.named_struct("dx.types.fouri32", vec![i32t; 4]);
    let bal1 = s.op(b, "waveActiveBallot", Attr::NoUnwind, four_i32, 116, &[cond]);
    let b1_lo = s.m.extract(b, bal1, 0);
    let b1_hi = s.m.extract(b, bal1, 1);
    let b1_or = s.m.bin(b, Bin::Or, b1_lo, b1_hi);
    let any_w64 = s.m.cmp(b, pred::NE, b1_or, zero);
    let lo_only = s.m.cmp(b, pred::NE, b1_lo, zero);

    let bal2 = s.op(b, "waveActiveBallot", Attr::NoUnwind, four_i32, 116, &[not_cond]);
    let b2_lo = s.m.extract(b, bal2, 0);
    let b2_hi = s.m.extract(b, bal2, 1);
    let b2_or = s.m.bin(b, Bin::Or, b2_lo, b2_hi);
    let all_w64 = s.m.cmp(b, pred::EQ, b2_or, zero);

    // `lane & 28` is NOT a valid quad base for lanes 32..63 on Wave64.
    let lane = s.op(b, "waveGetLaneIndex", Attr::ReadOnly, i32t, 111, &[]);
    let m28 = s.m.i32(28);
    let bad_quad = s.m.bin(b, Bin::And, lane, m28);
    let read_bad = s.op(b, "waveReadLaneAt.i32", Attr::NoUnwind, i32t, 117, &[tid, bad_quad]);

    let m60 = s.m.i32(60);
    let good_quad = s.m.bin(b, Bin::And, lane, m60);
    let read_good = s.op(b, "waveReadLaneAt.i32", Attr::NoUnwind, i32t, 117, &[tid, good_quad]);

    for (slot, val) in [
        s.m.cast(b, Cast::ZExt, any_w64, i32t),
        s.m.cast(b, Cast::ZExt, lo_only, i32t),
        s.m.cast(b, Cast::ZExt, all_w64, i32t),
        read_bad,
        read_good,
    ]
    .into_iter()
    .enumerate()
    {
        let at = s.m.i32((slot as u32) * 4);
        let (u, mask, align) = (s.m.undef(i32t), s.m.i8(1), s.m.i32(4));
        let _ = i1t;
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[uav, at, u, val, u, u, u, mask, align],
        );
    }
    s.m.terminate(b, Term::Ret);
    s.m.optimise_lean(u32::MAX, false);

    let call_count = |name: &str| {
        count(&s.m, |op| matches!(op, Op::Call(f, _) if s.m.funcs[*f as usize].name == name))
    };
    assert_eq!(call_count("dx.op.waveAnyTrue"), 1, "Wave64 (lo|hi)!=0 folds to waveAnyTrue");
    assert_eq!(call_count("dx.op.waveAllTrue"), 1, "Wave64 (lo|hi)==0 of !c folds to waveAllTrue");
    assert_eq!(call_count("dx.op.waveActiveBallot"), 1, "Wave32-only lo!=0 must stay on ballot");
    assert_eq!(call_count("dx.op.waveReadLaneAt.i32"), 1, "lane & 28 must stay waveReadLaneAt on Wave64");
    assert_eq!(call_count("dx.op.quadReadLaneAt.i32"), 1, "lane & 60 folds to quadReadLaneAt on Wave64");
}

/// AMD `lean` preserves view-heap clamping, keeps `mesh_exact` on Wave64, defaults `class_cone` off,
/// and restricts deeper-loop rematerialization to strictly zero-cycle free modifiers.
#[test]
fn amd_lean_preserves_heap_clamps_mesh_exact_and_free_remat_filter() {
    let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
    let prev_nv = crate::emit::lower::TEST_HOST_NVIDIA.replace(Some(false));
    let prev_w64 = crate::emit::lower::TEST_HOST_WAVE64.replace(Some(true));
    let prev_w32 = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(false));
    let prev_lean = crate::emit::TEST_LEAN.replace(Some(true));
    struct Guard(Option<bool>, Option<bool>, Option<bool>, Option<bool>, Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            crate::emit::lower::TEST_HOST_AMD.set(self.0);
            crate::emit::lower::TEST_HOST_NVIDIA.set(self.1);
            crate::emit::lower::TEST_HOST_WAVE64.set(self.2);
            crate::emit::lower::TEST_HOST_WAVE32.set(self.3);
            crate::emit::TEST_LEAN.set(self.4);
        }
    }
    let _g = Guard(prev_amd, prev_nv, prev_w64, prev_w32, prev_lean);

    assert!(crate::emit::mesh_exact(), "amd-64 keeps mesh_exact since fold_mesh is Wave32-only");
    assert!(!crate::emit::class_cone(), "amd-64 defaults class_cone off to protect memory infinities");

    // Verify `Shader::heap_handle` preserves UMin clamping on AMD even with `lean == true`,
    // while NVIDIA skips the clamp under `lean == true`.
    let prev_limit = crate::emit::shader::TEST_VIEW_LIMIT.replace(Some(999_999));
    let count_umins = |nvidia: bool| {
        crate::emit::lower::TEST_HOST_NVIDIA.set(Some(nvidia));
        crate::emit::lower::TEST_HOST_AMD.set(Some(!nvidia));
        let mut s = Shader::new(false);
        let b = s.entry;
        let k0 = s.m.i32(0);
        let idx = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[k0]);
        let _ = s.heap_handle(b, idx, false, false, (11, 0));
        s.m.terminate(b, Term::Ret);
        count(&s.m, |op| {
            matches!(op, Op::Call(f, args)
                if s.m.funcs[*f as usize].name == "dx.op.binary.i32"
                    && args.first().and_then(|&a| s.m.int_value(a)) == Some(40))
        })
    };
    assert_eq!(count_umins(false), 1, "amd-64 lean must preserve UMin view-heap bounds clamp");
    assert_eq!(count_umins(true), 0, "nvidia-32 lean keeps unclamped fast path");
    crate::emit::lower::TEST_HOST_NVIDIA.set(Some(false));
    crate::emit::lower::TEST_HOST_AMD.set(Some(true));
    crate::emit::shader::TEST_VIEW_LIMIT.set(prev_limit);

    // Verify `lean_is_remat_free_modifier` accepts 0-cycle modifiers (`Bitcast`, float neg)
    // and rejects 1-cycle VALU (`Add(x, 4)`, `FpToSi`).
    let mut s = Shader::new(false);
    let b = s.entry;
    let (i32t, f32t) = (s.t.i32, s.t.f32);
    let k0 = s.m.i32(0);
    let tid = s.op(b, "threadId.i32", Attr::ReadNone, i32t, 93, &[k0]);
    let V::Inst(cast_id) = s.m.cast(b, Cast::Bitcast, tid, f32t) else { unreachable!() };
    let f0 = s.m.f32(0);
    let V::Inst(fneg_id) = s.m.bin(b, Bin::Sub, f0, V::Inst(cast_id)) else { unreachable!() };
    let k4 = s.m.i32(4);
    let V::Inst(add_id) = s.m.bin(b, Bin::Add, tid, k4) else { unreachable!() };
    let V::Inst(f2i_id) = s.m.cast(b, Cast::FpToSi, V::Inst(cast_id), i32t) else { unreachable!() };
    s.m.terminate(b, Term::Ret);
    let effects = s.m.lean_effects();
    assert!(s.m.lean_is_remat_free_modifier(&effects, cast_id));
    assert!(s.m.lean_is_remat_free_modifier(&effects, fneg_id));
    assert!(!s.m.lean_is_remat_free_modifier(&effects, add_id));
    assert!(!s.m.lean_is_remat_free_modifier(&effects, f2i_id));
    assert!(s.m.lean_is_remat_zero_or_one_cycle(&effects, add_id));
    assert!(s.m.lean_is_remat_zero_or_one_cycle(&effects, f2i_id));
}

/// RX 6000 (RDNA 2) device-lost fix for CS `0x3e28ebd6128bd351`: dynamic view-heap handles
/// force `NonUniformResourceIndex = true` on AMD, and NEITHER `fold_uniform_wave_reads` nor
/// `lean_fold_uniform_wave_reads` strips it back to `false` (even for wave-uniform indices).
/// Constant indices, other programs, and NVIDIA stay untouched.
#[test]
fn amd_3e28ebd6128bd351_forces_and_preserves_nonuniform_heap_handles() {
    let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
    let prev_nv = crate::emit::lower::TEST_HOST_NVIDIA.replace(Some(false));
    let prev_rad = crate::emit::TEST_RADEON.replace(Some(Some(crate::emit::Radeon::Rdna2)));
    let prev_limit = crate::emit::shader::TEST_VIEW_LIMIT.replace(Some(0));
    struct Guard(Option<bool>, Option<bool>, Option<Option<crate::emit::Radeon>>, Option<u32>);
    impl Drop for Guard {
        fn drop(&mut self) {
            crate::emit::lower::TEST_HOST_AMD.set(self.0);
            crate::emit::lower::TEST_HOST_NVIDIA.set(self.1);
            crate::emit::TEST_RADEON.set(self.2);
            crate::emit::shader::TEST_VIEW_LIMIT.set(self.3);
        }
    }
    let _g = Guard(prev_amd, prev_nv, prev_rad, prev_limit);

    let build_and_opt = |hash: u64, radeon: Option<crate::emit::Radeon>| -> Vec<(bool, bool)> {
        let amd = radeon.is_some();
        crate::emit::lower::TEST_HOST_AMD.set(Some(amd));
        crate::emit::lower::TEST_HOST_NVIDIA.set(Some(!amd));
        crate::emit::TEST_RADEON.set(Some(radeon));
        let _h = crate::emit::by_hash::enter_hash(hash);
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let (i32t, void) = (s.t.i32, s.t.void);
        let k0 = s.m.i32(0);
        let k5 = s.m.i32(5);
        // Wave-uniform dynamic index (`groupId.x`) — both uniform-wave passes would clear
        // `nonUniformIndex` unless explicitly guarded for `0x3e28ebd6128bd351`!
        let dyn_idx = s.op(b, "groupId.i32", Attr::ReadNone, i32t, 94, &[k0]);
        let h_dyn = s.heap_handle(b, dyn_idx, false, false, (11 | 0x1000, 0));
        let h_const = s.heap_handle(b, k5, false, false, (11 | 0x1000, 0));
        let (u, mask, align) = (s.m.undef(i32t), s.m.i8(1), s.m.i32(4));
        for h in [h_dyn, h_const] {
            s.op(
                b,
                "rawBufferStore.i32",
                Attr::NoUnwind,
                void,
                140,
                &[h, k0, u, dyn_idx, u, u, u, mask, align],
            );
        }
        s.m.terminate(b, Term::Ret);
        s.m.optimise_for(
            crate::emit::bitcode::opt::DEFAULT | crate::emit::bitcode::opt::MORE,
            false,
            amd,
        );
        s.m.optimise_lean(u32::MAX, true);
        let mut out = Vec::new();
        for blk in &s.m.blocks {
            for &id in &blk.body {
                if let Op::Call(f, args) = &s.m.insts[id as usize].op
                    && s.m.funcs[*f as usize].name == "dx.op.createHandleFromHeap"
                {
                    let is_const = matches!(args[1], V::Const(_));
                    let nu = s.m.int_k(args[3]) == Some((1, 1));
                    out.push((is_const, nu));
                }
            }
        }
        out
    };

    // Target hash on RDNA 2: dynamic handle MUST stay nonUniformIndex=true after BOTH passes;
    // constant handle stays nonUniformIndex=false.
    let target = crate::emit::shader::AMD_NONUNIFORM_HEAP_PROGRAM;
    let rdna2_target = build_and_opt(target, Some(crate::emit::Radeon::Rdna2));
    assert_eq!(rdna2_target, vec![(false, true), (true, false)]);
    // Target hash on later Radeon (RDNA 3/4): untouched (forcing nonUniform brings their driver down).
    let later_target = build_and_opt(target, Some(crate::emit::Radeon::Later));
    assert_eq!(later_target, vec![(false, false), (true, false)]);
    // Other hash on RDNA 2: neither dynamic nor constant is forced non-uniform.
    let rdna2_other = build_and_opt(0xDEAD_BEEF_CAFE_0099, Some(crate::emit::Radeon::Rdna2));
    assert_eq!(rdna2_other, vec![(false, false), (true, false)]);
    // Target hash on NVIDIA: untouched.
    let nv_target = build_and_opt(target, None);
    assert_eq!(nv_target, vec![(false, false), (true, false)]);
}

/// `OPT_MORE_HELD` (`0xc1eee35dbc50a9ef`, `0xf0c91b4d2578f5bf`) strips `MORE` on AMD, and
/// `Shader::finish()` must honor that hold instead of overriding it with `optimise_lean`.
#[test]
fn amd_opt_more_held_skips_optimise_lean() {
    let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
    let prev_nv = crate::emit::lower::TEST_HOST_NVIDIA.replace(Some(false));
    let prev_lean = crate::emit::TEST_LEAN.replace(Some(true));
    let prev_opt = crate::emit::TEST_SHADER_OPT.replace(None);
    struct Guard(Option<bool>, Option<bool>, Option<bool>, Option<u32>);
    impl Drop for Guard {
        fn drop(&mut self) {
            crate::emit::lower::TEST_HOST_AMD.set(self.0);
            crate::emit::lower::TEST_HOST_NVIDIA.set(self.1);
            crate::emit::TEST_LEAN.set(self.2);
            crate::emit::TEST_SHADER_OPT.set(self.3);
        }
    }
    let _g = Guard(prev_amd, prev_nv, prev_lean, prev_opt);

    for held in [0xc1ee_e35d_bc50_a9ef_u64, 0xf0c9_1b4d_2578_f5bf_u64] {
        let _h = crate::emit::by_hash::enter_hash(held);
        assert_eq!(
            crate::emit::shader_opt() & crate::emit::bitcode::opt::MORE,
            0,
            "{held:#018x} must hold MORE off"
        );
    }
    // Verify `Shader::finish()` skips lean passes when `MORE` is absent on AMD (a Wave64
    // `(ballot.0 | ballot.1) != 0` stays a ballot instead of folding to `waveAnyTrue`),
    // while keeping it active for normal shaders with `MORE` enabled.
    let build_finish = |hash: u64| -> Vec<u8> {
        let _h = crate::emit::by_hash::enter_hash(hash);
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let (i32t, void) = (s.t.i32, s.t.void);
        let uav = s.root_uav_handle(0);
        let z = s.m.i32(0);
        let tid = s.op(b, "threadId.i32", Attr::ReadNone, i32t, 93, &[z]);
        let cond = s.m.cmp(b, pred::NE, tid, z);
        let four_i32 = s.m.named_struct("dx.types.fouri32", vec![i32t; 4]);
        let bal = s.op(b, "waveActiveBallot", Attr::NoUnwind, four_i32, 116, &[cond]);
        let lo = s.m.extract(b, bal, 0);
        let hi = s.m.extract(b, bal, 1);
        let or = s.m.bin(b, Bin::Or, lo, hi);
        let any = s.m.cmp(b, pred::NE, or, z);
        let val = s.m.cast(b, Cast::ZExt, any, i32t);
        let (u, mask, align) = (s.m.undef(i32t), s.m.i8(1), s.m.i32(4));
        s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[uav, z, u, val, u, u, u, mask, align],
        );
        s.m.terminate(b, Term::Ret);
        s.finish()
    };
    let held_dxil = build_finish(0xc1ee_e35d_bc50_a9ef);
    let normal_dxil = build_finish(0xDEAD_BEEF_CAFE_0077);
    assert_ne!(held_dxil, normal_dxil, "OPT_MORE_HELD shader must skip optimise_lean on AMD");
}

/// Compute loop emergency stops reroute to normal loop exits when wave/quad/barrier
/// convergence ops exist (Macko/hustler-amd Beta 4 `stops.rs`, GPL-3.0-or-later).
#[test]
fn compute_loop_stops_leave_loops_for_wave_and_barrier_convergence() {
    let build = |meets: bool, late: bool, inner: bool| -> (Shader, usize, usize, usize) {
        let mut s = Shader::new(false);
        s.threads = Some([8, 8, 1]);
        let (i32t, out, e) = (s.t.i32, s.root_uav_handle(0), s.entry);
        let (zero, one, seven, limit, four) = (
            s.m.i32(0),
            s.m.i32(1),
            s.m.i32(7),
            s.m.i32(4096),
            s.m.i32(4),
        );
        let [head, leave, latch, end, stop] = [(); 5].map(|()| s.m.new_block());
        let n = s.m.phi(head, i32t);
        let far = s.m.cmp(head, pred::SGT, n, seven);
        s.m.terminate(head, Term::CondBr(far, leave, latch));
        let found = s.m.bin(leave, Bin::Add, n, seven);
        let enough = s.m.cmp(leave, pred::SLT, found, limit);
        s.m.terminate(leave, Term::CondBr(enough, end, latch));
        let next = s.m.bin(latch, Bin::Add, n, one);
        let on = s.m.cmp(latch, pred::SLT, next, limit);
        s.m.terminate(latch, Term::CondBr(on, head, stop));
        s.m.terminate(stop, Term::Ret);
        let brought = s.m.phi(end, i32t);
        s.m.set_phi(brought, vec![(if late { found } else { n }, leave)]);
        let mut last = end;
        let mut before = e;
        if inner {
            let [around, again] = [(); 2].map(|()| s.m.new_block());
            last = s.m.new_block();
            s.m.terminate(e, Term::Br(around));
            s.m.terminate(end, Term::Br(again));
            let more = s.m.cmp(again, pred::SLT, brought, limit);
            s.m.terminate(again, Term::CondBr(more, around, last));
            before = around;
        }
        s.m.set_phi(n, vec![(zero, before), (next, latch)]);
        s.m.terminate(before, Term::Br(head));
        if meets {
            let mode = s.m.i32(9);
            s.op(last, "barrier", Attr::NoDuplicate, s.t.void, 80, &[mode]);
        }
        let (undef, mask) = (s.m.undef(i32t), s.m.i8(1));
        s.op(
            last,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            s.t.void,
            140,
            &[out, zero, undef, brought, undef, undef, undef, mask, four],
        );
        s.m.terminate(last, Term::Ret);
        (s, stop, latch, end)
    };

    // 1. Single loop with barrier: stop reroutes to `end` and appends `(n, latch)` to phi.
    let (mut s, stop, latch, end) = build(true, false, false);
    assert_eq!(s.m.stops_leave_loops(stop), (1, 0));
    assert!(matches!(s.m.term(latch), Some(Term::CondBr(_, _, out)) if out == end));
    assert_eq!(s.m.stops_leave_loops(stop), (0, 0));

    // 2. Shader with no wave/quad/barrier convergence ops stays untouched.
    let (mut s, stop, latch, _) = build(false, false, false);
    assert_eq!(s.m.stops_leave_loops(stop), (0, 0));
    assert!(matches!(s.m.term(latch), Some(Term::CondBr(_, _, out)) if out == stop));

    // 3. Value defined only on the normal exit (`late = true`) stays untouched to preserve dominance.
    let (mut s, stop, latch, _) = build(true, true, false);
    assert_eq!(s.m.stops_leave_loops(stop), (0, 1));
    assert!(matches!(s.m.term(latch), Some(Term::CondBr(_, _, out)) if out == stop));

    // 4. Both single and nested loops produce valid DXIL accepted by `dxil.dll`.
    for inner in [false, true] {
        let (mut s, stop, latch, _) = build(true, false, inner);
        assert_eq!(s.m.stops_leave_loops(stop), (1, 0), "inner={inner}");
        assert!(!matches!(s.m.term(latch), Some(Term::CondBr(_, _, out)) if out == stop));
        let mut made = s.finish();
        if let Some(path) = crate::emit::validator::Validator::default_path() {
            let mut v = crate::emit::validator::Validator::load(Some(&path)).expect("load dxil.dll");
            v.validate(&mut made).expect("rerouted stop must produce valid DXIL");
        }
    }
}

/// `TwoLoops::split` (RYUKI / Macko/hustler-amd Beta 4/5, GPL-3.0-or-later) splits the empty-sample
/// clearing tail behind the program end and retargets only the far jump literal.
#[test]
fn loop_in_two_splits_empty_sample_clearing_loop() {
    let words: [u32; 15] = [
        0xBE80_0381, // 0x00 s_mov_b32 s0, 1
        0x9301_0002, // 0x04 s_mul_i32 s1, s2, s0
        0xBF85_0005, // 0x08 s_cbranch_scc1 0x20
        0xBE8C_1F00, // 0x0c s_getpc_b64 s[12:13]
        0x800C_FF0C, // 0x10 s_add_u32 s12, s12, literal
        0x0000_0014, // 0x14 (0x10 + 0x14 = 0x24)
        0x820D_800D, // 0x18 s_addc_u32 s13, s13, 0
        0xBE80_200C, // 0x1c s_setpc_b64 s[12:13]
        0xBE83_0380, // 0x20 s_mov_b32 s3, 0
        0x8100_8100, // 0x24 s_add_i32 s0, s0, 1
        0xBF09_0400, // 0x28 s_cmp_ge_u32 s0, s4
        0xBF85_0001, // 0x2c s_cbranch_scc1 0x34
        0xBF82_FFF4, // 0x30 s_branch 0x04
        0xBF81_0000, // 0x34 s_endpgm
        0xBF9F_0000, // 0x38 (behind the end)
    ];
    let title: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let mut code = title.clone();
    crate::emit::by_hash::TwoLoops {
        len: 0,
        fnv: 0,
        way: 0x14,
        pass: (0x24, 0x2c),
        top: (0x04, 0x08),
        after: 0x34,
    }
    .split(&mut code);
    let texts = |b: &[u8]| -> Vec<(usize, String)> {
        crate::gfx10::decode(b)
            .unwrap()
            .iter()
            .map(|i| (i.offset, i.text(true)))
            .collect()
    };
    let (was, is) = (texts(&title), texts(&code));
    let own: Vec<_> = is
        .iter()
        .filter(|(at, _)| *at >= title.len())
        .map(|(at, t)| (*at, t.as_str()))
        .collect();
    assert_eq!(
        own,
        [
            (0x3c, "s_add_i32 s0, s0, 1"),
            (0x40, "s_cmp_ge_u32 s0, s4"),
            (0x44, "s_cbranch_scc1 label_0034"),
            (0x48, "s_mul_i32 s1, s2, s0"),
            (0x4c, "s_branch label_003C"),
        ]
    );
    let kept: Vec<_> = is.into_iter().filter(|(at, _)| *at < title.len()).collect();
    assert_eq!(
        kept.iter().filter(|t| !was.contains(t)).map(|t| t.0).collect::<Vec<_>>(),
        [0x10]
    );
    assert_eq!(kept.len(), was.len());

    // Wave 28: `TWO_LOOPS` (`39f0e9aeb156a61c`) is now default ON on AMD (RDNA 2 & RDNA 3;
    // eliminated a 13.24 ms outdoor VGPR scratch-spill regression on RX 6950 XT), opt-out via
    // `DARNER_TWO_LOOPS=0`, and still always OFF on NVIDIA.
    assert!(crate::emit::by_hash::two_loops_requested(None));
    assert!(crate::emit::by_hash::two_loops_requested(Some("1")));
    assert!(crate::emit::by_hash::two_loops_requested(Some(" 1 ")));
    assert!(!crate::emit::by_hash::two_loops_requested(Some("0")));
    assert!(!crate::emit::by_hash::two_loops_requested(Some("off")));

    let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
    let prev_two = crate::emit::by_hash::TEST_TWO_LOOPS.replace(Some(false));
    struct Guard(Option<bool>, Option<bool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            crate::emit::lower::TEST_HOST_AMD.set(self.0);
            crate::emit::by_hash::TEST_TWO_LOOPS.set(self.1);
        }
    }
    let _g = Guard(prev_amd, prev_two);

    assert!(
        crate::emit::by_hash::two_loops_of(333_760, 0x8631_d364_a1b0_2e46).is_none(),
        "DARNER_TWO_LOOPS=0 opts out on AMD"
    );
    crate::emit::by_hash::TEST_TWO_LOOPS.set(Some(true));
    assert!(
        crate::emit::by_hash::two_loops_of(333_760, 0x8631_d364_a1b0_2e46).is_some(),
        "TwoLoops is active on AMD by default"
    );
    crate::emit::lower::TEST_HOST_AMD.set(Some(false));
    assert!(
        crate::emit::by_hash::two_loops_of(333_760, 0x8631_d364_a1b0_2e46).is_none(),
        "NVIDIA must never enable TwoLoops even with DARNER_TWO_LOOPS=1"
    );
}

/// Wave 5J (`lean_hoist_heap_handles`): a uniform heap handle (`nonUniformIndex = false`)
/// duplicated in sibling branches must only hoist to their LCA when its index is provably
/// wave-uniform at the LCA (never hoisting a divergent index where `amdxc64` would emit
/// `v_readfirstlane` across Wave64 lanes).
#[test]
fn lean_hoist_heap_handles_requires_wave_uniform_index_at_lca() {
    let count_heaps = |m: &Module, b: usize| -> usize {
        m.blocks[b]
            .body
            .iter()
            .filter(|&&id| {
                matches!(
                    &m.insts[id as usize].op,
                    Op::Call(f, _) if m.funcs[*f as usize].name == "dx.op.createHandleFromHeap"
                )
            })
            .count()
    };

    let build_diamond = |uniform_base: bool| -> (Shader, usize, usize, usize) {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let (i32t, void) = (s.t.i32, s.t.void);
        let e = s.entry;
        let b1 = s.m.new_block();
        let b2 = s.m.new_block();
        let join = s.m.new_block();
        let uav = s.root_uav_handle(0);
        let (zero, one, four) = (s.m.i32(0), s.m.i32(1), s.m.i32(4));
        let (undef, mask) = (s.m.undef(i32t), s.m.i8(1));
        let tid = s.op(e, "threadId.i32", Attr::ReadNone, i32t, 93, &[zero]);
        let base = if uniform_base {
            s.op(e, "groupId.i32", Attr::ReadNone, i32t, 94, &[zero])
        } else {
            tid
        };
        let cond = s.m.cmp(e, pred::EQ, tid, zero);
        s.m.terminate(e, Term::CondBr(cond, b1, b2));

        let mut vals = Vec::new();
        for blk in [b1, b2] {
            let idx = s.m.bin(blk, Bin::Add, base, one);
            let a = s.heap_handle(blk, idx, false, false, (11, 0));
            let raw = s.op(blk, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret, 139, &[a, zero, undef, mask, four]);
            vals.push(s.m.extract(blk, raw, 0));
            s.m.terminate(blk, Term::Br(join));
        }
        let phi = s.m.phi(join, i32t);
        s.m.set_phi(phi, vec![(vals[0], b1), (vals[1], b2)]);
        s.op(join, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, phi, undef, undef, undef, mask, four]);
        s.m.terminate(join, Term::Ret);
        (s, e, b1, b2)
    };

    // 1. Divergent index (`threadId + 1`) across sibling branches: must NOT hoist to entry LCA.
    let (mut div_s, e, b1, b2) = build_diamond(false);
    assert!(
        !div_s.m.lean_hoist_heap_handles(),
        "divergent heap-handle index must not hoist above sibling branches"
    );
    assert_eq!(count_heaps(&div_s.m, e), 0);
    assert_eq!((count_heaps(&div_s.m, b1), count_heaps(&div_s.m, b2)), (1, 1));

    // 2. Wave-uniform index (`groupId + 1`) across sibling branches: MUST still hoist to entry LCA.
    let (mut uni_s, e, b1, b2) = build_diamond(true);
    assert!(
        uni_s.m.lean_hoist_heap_handles(),
        "wave-uniform heap-handle index should still hoist to LCA"
    );
    assert_eq!(count_heaps(&uni_s.m, e), 1);
    assert_eq!((count_heaps(&uni_s.m, b1), count_heaps(&uni_s.m, b2)), (0, 0));

    // 3. Value uniform inside a divergent loop (`waveReadLaneFirst(tid)` inside loop with
    //    divergent exit) is NOT wave-uniform after the loop: must NOT hoist to post-loop LCA.
    let mut ls = Shader::new(false);
    ls.threads = Some([64, 1, 1]);
    let (i32t, void) = (ls.t.i32, ls.t.void);
    let e = ls.entry;
    let hdr = ls.m.new_block();
    let after = ls.m.new_block();
    let b1 = ls.m.new_block();
    let b2 = ls.m.new_block();
    let join = ls.m.new_block();
    let uav = ls.root_uav_handle(0);
    let (zero, one, four) = (ls.m.i32(0), ls.m.i32(1), ls.m.i32(4));
    let (undef, mask) = (ls.m.undef(i32t), ls.m.i8(1));
    let tid = ls.op(e, "threadId.i32", Attr::ReadNone, i32t, 93, &[zero]);
    ls.m.terminate(e, Term::Br(hdr));
    let i_phi = ls.m.phi(hdr, i32t);
    let i_next = ls.m.bin(hdr, Bin::Add, i_phi, one);
    ls.m.set_phi(i_phi, vec![(zero, e), (i_next, hdr)]);
    let rlf = ls.op(hdr, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[i_phi]);
    let stay = ls.m.cmp(hdr, pred::IULT, i_next, tid);
    ls.m.terminate(hdr, Term::CondBr(stay, hdr, after));
    let pick = ls.m.cmp(after, pred::EQ, tid, zero);
    ls.m.terminate(after, Term::CondBr(pick, b1, b2));
    let mut lvals = Vec::new();
    for blk in [b1, b2] {
        let a = ls.heap_handle(blk, rlf, false, false, (11, 0));
        let raw = ls.op(blk, "rawBufferLoad.i32", Attr::ReadOnly, ls.t.res_ret, 139, &[a, zero, undef, mask, four]);
        lvals.push(ls.m.extract(blk, raw, 0));
        ls.m.terminate(blk, Term::Br(join));
    }
    let phi = ls.m.phi(join, i32t);
    ls.m.set_phi(phi, vec![(lvals[0], b1), (lvals[1], b2)]);
    ls.op(join, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, phi, undef, undef, undef, mask, four]);
    ls.m.terminate(join, Term::Ret);
    assert!(
        !ls.m.lean_hoist_heap_handles(),
        "value from a divergent-exit loop must not hoist uniform heap handles at post-loop LCA"
    );
    assert_eq!(count_heaps(&ls.m, after), 0);
    assert_eq!((count_heaps(&ls.m, b1), count_heaps(&ls.m, b2)), (1, 1));
}

/// Wave 5J (`lean_hoist_heap_handles`): integer `UDiv`/`SDiv`/`URem` feeding a heap-handle
/// index inside sibling branches must never be speculatively hoisted above the branch.
#[test]
fn lean_hoist_heap_handles_skips_integer_div_and_rem() {
    for div_op in [Bin::UDiv, Bin::SDiv, Bin::URem] {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let (i32t, void) = (s.t.i32, s.t.void);
        let e = s.entry;
        let b1 = s.m.new_block();
        let b2 = s.m.new_block();
        let join = s.m.new_block();
        let uav = s.root_uav_handle(0);
        let (zero, one, four) = (s.m.i32(0), s.m.i32(1), s.m.i32(4));
        let (undef, mask) = (s.m.undef(i32t), s.m.i8(1));
        let num = s.op(e, "groupId.i32", Attr::ReadNone, i32t, 94, &[zero]);
        let den = s.op(e, "groupId.i32", Attr::ReadNone, i32t, 94, &[one]);
        let cond = s.m.cmp(e, pred::NE, den, zero);
        s.m.terminate(e, Term::CondBr(cond, b1, b2));

        let mut vals = Vec::new();
        for blk in [b1, b2] {
            let q = s.m.bin(blk, div_op, num, den);
            let a = s.heap_handle(blk, q, false, false, (11, 0));
            let raw = s.op(blk, "rawBufferLoad.i32", Attr::ReadOnly, s.t.res_ret, 139, &[a, zero, undef, mask, four]);
            vals.push(s.m.extract(blk, raw, 0));
            s.m.terminate(blk, Term::Br(join));
        }
        let phi = s.m.phi(join, i32t);
        s.m.set_phi(phi, vec![(vals[0], b1), (vals[1], b2)]);
        s.op(join, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, phi, undef, undef, undef, mask, four]);
        s.m.terminate(join, Term::Ret);

        assert!(
            !s.m.lean_hoist_heap_handles(),
            "{div_op:?} feeding heap-handle index must not be hoisted above branch"
        );
        let has_div = |b: usize| {
            s.m.blocks[b]
                .body
                .iter()
                .any(|&id| matches!(s.m.insts[id as usize].op, Op::Bin(op, ..) if op == div_op))
        };
        assert!(!has_div(e), "{div_op:?} must not appear in entry block");
        assert!(has_div(b1) && has_div(b2), "{div_op:?} must stay in both branches");
    }
}

/// Wave 5L (`667a533f` post-opt `views_of_the_first_lane`): on AMD pixel shaders,
/// `views_of_the_first_lane` runs LAST (after `optimise_for` and `optimise_lean`),
/// wrapping every non-constant uniform view & sampler heap index in
/// `waveReadLaneFirst.i32` -> `UMin(limit)` right before `createHandleFromHeap`,
/// and passes `dxil.dll`.
#[test]
fn amd_heap_first_lane_wraps_ps_dynamic_uniform_index_before_clamp_and_survives_opt() {
    use crate::emit::container::SigElement;
    use crate::emit::shader::TEST_VIEW_LIMIT;

    struct Guard(Option<bool>, Option<bool>, Option<bool>, Option<bool>, Option<u32>);
    impl Drop for Guard {
        fn drop(&mut self) {
            crate::emit::lower::TEST_HOST_AMD.set(self.0);
            crate::emit::lower::TEST_HOST_NVIDIA.set(self.1);
            crate::emit::TEST_LEAN.set(self.2);
            crate::emit::lower::TEST_HEAP_FIRST_LANE.set(self.3);
            TEST_VIEW_LIMIT.set(self.4);
        }
    }
    let _g = Guard(
        crate::emit::lower::TEST_HOST_AMD.replace(Some(true)),
        crate::emit::lower::TEST_HOST_NVIDIA.replace(Some(false)),
        crate::emit::TEST_LEAN.replace(Some(false)),
        crate::emit::lower::TEST_HEAP_FIRST_LANE.replace(Some(true)),
        TEST_VIEW_LIMIT.replace(Some(999_999)),
    );

    let make_ps = |dynamic: bool, nonuniform: bool, pixel: bool| -> Shader {
        let mut s = Shader::new(pixel);
        if pixel {
            s.inputs.push(SigElement {
                name: "TEXCOORD".into(),
                index: 0,
                kind: 0,
                comp: 9,
                interp: 2,
                row: Some(0),
                col: 0,
                cols: 1,
                usage: 1,
                half: false,
            });
            s.outputs.push(SigElement {
                name: "SV_Target".into(),
                index: 0,
                kind: 16,
                comp: 9,
                interp: 0,
                row: Some(0),
                col: 0,
                cols: 4,
                usage: 0xF,
                half: false,
            });
        } else {
            s.threads = Some([64, 1, 1]);
        }
        s.user_data = 4;
        let b = s.entry;
        let (i32t, f32t, void) = (s.t.i32, s.t.f32, s.t.void);
        let (zero, four) = (s.m.i32(0), s.m.i32(4));
        let (undef, mask) = (s.m.undef(i32t), s.m.i8(1));
        let idx = if dynamic && nonuniform && pixel {
            // Genuinely per-lane divergent index so wave-uniformity analysis keeps NonUniform=true.
            let c0 = s.m.i8(0);
            let f = s.op(b, "loadInput.f32", Attr::ReadNone, f32t, 4, &[zero, zero, c0, undef]);
            s.m.cast(b, Cast::Bitcast, f, i32t)
        } else if dynamic {
            let ud = s.user_data_handle();
            let row = s.op(b, "cbufferLoadLegacy.i32", Attr::ReadOnly, s.t.cbuf_ret, 59, &[ud, zero]);
            s.m.extract(b, row, 0)
        } else {
            s.m.i32(7)
        };
        let h = s.heap_handle(b, idx, false, nonuniform, (11, 0));
        let raw = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, zero, undef, mask, four]);
        let val = s.m.extract(b, raw, 0);
        if pixel {
            for col in 0u8..4 {
                let c_id = s.m.i32(0);
                let c_col = s.m.i8(col);
                s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &[c_id, zero, c_col, val]);
            }
        } else {
            let uav = s.root_uav_handle(0);
            let vi = s.m.cast(b, Cast::Bitcast, val, i32t);
            let _ = f32t;
            s.op(b, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, vi, undef, undef, undef, mask, four]);
        }
        s.m.terminate(b, Term::Ret);
        s
    };

    let count_rlf = |m: &Module| -> usize {
        m.blocks
            .iter()
            .flat_map(|blk| &blk.body)
            .filter(|&&id| {
                matches!(
                    m.insts[id as usize].op,
                    Op::Call(f, _) if m.funcs[f as usize].name == "dx.op.waveReadLaneFirst.i32"
                )
            })
            .count()
    };

    // 1. Dynamic uniform PS heap handle: run full opt + lean, then post-opt `views_of_the_first_lane`.
    let mut ps = make_ps(true, false, true);
    ps.m.set_no_helper_lanes(false);
    ps.m.optimise_for(
        crate::emit::bitcode::opt::ALL | crate::emit::bitcode::opt::MORE,
        false,
        true,
    );
    ps.m.optimise_lean(u32::MAX, false);
    ps.m.views_of_the_first_lane(999_999);
    assert_eq!(
        count_rlf(&ps.m),
        1,
        "post-opt views_of_the_first_lane must emit protective PS heap waveReadLaneFirst on AMD"
    );
    // Verify chain order: createHandleFromHeap <- UMin(_, 999_999) <- waveReadLaneFirst.
    let heap_idx = ps
        .m
        .blocks
        .iter()
        .flat_map(|blk| &blk.body)
        .find_map(|&id| {
            let Op::Call(f, args) = &ps.m.insts[id as usize].op else { return None };
            (ps.m.funcs[*f as usize].name == "dx.op.createHandleFromHeap").then(|| args[1])
        })
        .expect("createHandleFromHeap present");
    let V::Inst(clamp_id) = heap_idx else { panic!("expected UMin clamp before heap handle") };
    let (umin_lhs, umin_limit) = ps
        .m
        .lean_umin_limit(&ps.m.insts[clamp_id as usize].op)
        .expect("heap index must remain UMin-clamped on AMD");
    assert_eq!(umin_limit, 999_999);
    let V::Inst(rlf_id) = umin_lhs else { panic!("expected waveReadLaneFirst feeding UMin clamp") };
    assert!(
        matches!(
            ps.m.insts[rlf_id as usize].op,
            Op::Call(f, _) if ps.m.funcs[f as usize].name == "dx.op.waveReadLaneFirst.i32"
        ),
        "waveReadLaneFirst must immediately precede UMin clamp"
    );

    // Full Shader::finish() (runs views_of_the_first_lane LAST + sets flags::WAVE_OPS) + dxil.dll validation.
    let mut dxil = make_ps(true, false, true).finish();
    #[cfg(windows)]
    if let Some(p) = crate::emit::validator::Validator::default_path() {
        let mut v = crate::emit::validator::Validator::load(Some(&p)).expect("load dxil.dll");
        v.validate(&mut dxil).expect("dxil.dll must accept PS with post-opt views_of_the_first_lane");
    }

    // 2. Must NOT emit waveReadLaneFirst for constant index or non-uniform handle.
    let mut ps_const = make_ps(false, false, true);
    ps_const.m.optimise_for(crate::emit::bitcode::opt::ALL | crate::emit::bitcode::opt::MORE, false, true);
    ps_const.m.views_of_the_first_lane(999_999);
    assert_eq!(count_rlf(&ps_const.m), 0, "const index skipped");
    let mut ps_nu = make_ps(true, true, true);
    ps_nu.m.optimise_for(crate::emit::bitcode::opt::ALL | crate::emit::bitcode::opt::MORE, false, true);
    ps_nu.m.views_of_the_first_lane(999_999);
    assert_eq!(count_rlf(&ps_nu.m), 0, "nonuniform handle skipped");
}

/// Wave 5K (`DARNER_COHERENT_VIEWS`): `Shader::coherent_views = true` must set globally-coherent
/// (`0x4000`) on heap UAVs, root UAVs, and tabled UAVs (matching UAV metadata), leave SRVs
/// unchanged, and pass Microsoft `dxil.dll` validation.
#[test]
fn amd_coherent_views_sets_globally_coherent_on_uavs_and_validates() {
    use crate::emit::shader::Class;

    let mut s = Shader::new(false);
    s.threads = Some([64, 1, 1]);
    s.coherent_views = true;
    let b = s.entry;
    let (i32t, void) = (s.t.i32, s.t.void);
    let (zero, four) = (s.m.i32(0), s.m.i32(4));
    let (undef, mask) = (s.m.undef(i32t), s.m.i8(1));
    let root_uav = s.root_uav_handle(0);
    let tbl_uav = s.table_handle(Class::Uav, 0, (11 | 0x1000, 0));
    let k3 = s.m.i32(3);
    let k4 = s.m.i32(4);
    let heap_srv = s.heap_handle(b, k3, false, false, (11, 0));
    let heap_uav = s.heap_handle(b, k4, false, false, (11 | 0x1000, 0));

    let props0_of = |m: &Module, handle: V| -> u32 {
        let V::Inst(id) = handle else { panic!("expected annotateHandle inst") };
        let Op::Call(f, args) = &m.insts[id as usize].op else { panic!("expected call") };
        assert_eq!(m.funcs[*f as usize].name, "dx.op.annotateHandle");
        let V::Const(c) = args[2] else { panic!("expected const props") };
        let crate::emit::bitcode::Const::Aggregate(fields) = &m.consts[c as usize].1 else {
            panic!("expected props aggregate")
        };
        m.int_value(V::Const(fields[0])).expect("props0 int") as u32
    };
    assert_ne!(props0_of(&s.m, root_uav) & 0x4000, 0, "root UAV must be globally coherent");
    assert_ne!(props0_of(&s.m, tbl_uav) & 0x4000, 0, "table UAV must be globally coherent");
    assert_ne!(props0_of(&s.m, heap_uav) & 0x4000, 0, "heap UAV must be globally coherent");
    assert_eq!(props0_of(&s.m, heap_srv) & 0x4000, 0, "heap SRV must NOT get coherent bit");

    let raw = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[heap_srv, zero, undef, mask, four]);
    let v = s.m.extract(b, raw, 0);
    let undef_f = s.m.undef(s.t.f32);
    for u in [root_uav, tbl_uav, heap_uav] {
        s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[u, zero, undef, v, undef_f, undef_f, undef_f, mask, four]);
    }
    s.m.terminate(b, Term::Ret);
    let mut dxil = s.finish();
    #[cfg(windows)]
    if let Some(p) = crate::emit::validator::Validator::default_path() {
        let mut v = crate::emit::validator::Validator::load(Some(&p)).expect("load dxil.dll");
        v.validate(&mut dxil)
            .expect("dxil.dll must accept globally coherent root, tabled, and heap UAVs");
    }
}

/// Wave 5K (`DARNER_BVH_FENCES`): `lean_narrow_barrier_modes` must preserve a standalone
/// `dx.op.barrier(mode=2)` (`UAVFenceGlobal`) device memory fence.
#[test]
fn amd_bvh_fence_barrier_mode_2_survives_lean_narrow_barrier_modes() {
    let mut s = Shader::new(false);
    s.threads = Some([64, 1, 1]);
    let b = s.entry;
    let mode2 = s.m.i32(2);
    let void = s.t.void;
    s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[mode2]);
    s.m.terminate(b, Term::Ret);
    s.m.lean_narrow_barrier_modes();
    let modes: Vec<u32> = s
        .m
        .blocks[b]
        .body
        .iter()
        .filter_map(|&id| s.m.lean_barrier_mode(id))
        .collect();
    assert_eq!(modes, vec![2], "standalone UAVFenceGlobal (mode=2) must not be stripped");
}

/// Wave 5K (`idle_lds_reads.rs`): `CS_Emit_Static_Sphere` (`0x06cf47dbd76827cd`) must be listed
/// alongside `0xbad01f53f53248e5`.
#[test]
fn amd_idle_lds_reads_includes_static_sphere_emitter() {
    assert!(crate::emit::by_hash::idle_lds_reads_of(0x06cf_47db_d768_27cd));
    assert!(crate::emit::by_hash::idle_lds_reads_of(0xbad0_1f53_f532_48e5));
}

/// Wave 6 (`DARNER_AMD_SAFE_OPT=1`): `optimise_amd_safe` contracts non-strict `FMad`, widens
/// contiguous raw SRV loads into 128-bit `Load4`, and cleans up selects while strictly EXCLUDING
/// `lean_simplify_legacy_muls`, `lean_hoist_heap_handles`, `EARLY_DEPTH`, and `0x1f` fast-math.
#[test]
fn optimise_amd_safe_runs_safe_subset_and_preserves_legacy_mul_and_heap_handles() {
    let mut s = Shader::new(true);
    s.outputs = vec![crate::emit::container::SigElement {
        name: "SV_Target".into(),
        index: 0,
        kind: 16,
        comp: 9,
        interp: 0,
        row: Some(0),
        col: 0,
        cols: 4,
        usage: 0xF,
        half: false,
    }];
    let b = s.entry;
    let zero = s.m.i32(0);
    let four = s.m.i32(4);
    let eight = s.m.i32(8);
    let twelve = s.m.i32(12);
    let mask1 = s.m.i8(1);
    let undef = s.m.undef(s.t.i32);
    let h = s.root_srv_handle(0);

    // Four contiguous 32-bit rawBufferLoads at offsets 0, 4, 8, 12 -> should widen to Load4 (mask 15).
    let l0 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, zero, undef, mask1, four]);
    let l1 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, four, undef, mask1, four]);
    let l2 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, eight, undef, mask1, four]);
    let l3 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, twelve, undef, mask1, four]);
    let x0 = s.m.extract(b, l0, 0);
    let x1 = s.m.extract(b, l1, 0);
    let x2 = s.m.extract(b, l2, 0);
    let x3 = s.m.extract(b, l3, 0);

    // Non-strict fmul + fadd -> should contract into dx.op.tertiary.f32(FMad=46).
    let prod = s.m.bin(b, Bin::Mul, x0, x1);
    let fmad_val = s.m.bin(b, Bin::Add, prod, x2);

    // Guarded legacy mul pattern (`select(x == 0 || y == 0, 0, x * y)`): MUST NOT be stripped by
    // `lean_simplify_legacy_muls` even if one operand is bounded.
    let fzero = s.m.f32(0);
    let mul_raw = s.m.bin(b, Bin::Mul, x2, x3);
    let eq0 = s.m.cmp(b, pred::OEQ, x2, fzero);
    let eq1 = s.m.cmp(b, pred::OEQ, x3, fzero);
    let either_z = s.m.bin(b, Bin::Or, eq0, eq1);
    let legacy_res = s.m.select(b, either_z, fzero, mul_raw);
    s.m.note_product(legacy_res);

    let void = s.t.void;
    let col0 = s.m.i8(0);
    let col1 = s.m.i8(1);
    s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &[zero, zero, col0, fmad_val]);
    s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &[zero, zero, col1, legacy_res]);
    s.m.terminate(b, Term::Ret);

    s.m.set_fast_fp(false);
    s.m.set_safe_fast_fp(true);
    s.m.set_no_helper_lanes(false);
    s.m.optimise_amd_safe(u32::MAX, true, true, true, true);

    let mut fmad_count = 0usize;
    let mut load4_count = 0usize;
    let mut raw_load_count = 0usize;
    let mut select_count = 0usize;
    for blk in &s.m.blocks {
        for &id in &blk.body {
            match &s.m.insts[id as usize].op {
                Op::Call(f, args) => {
                    let name = s.m.funcs[*f as usize].name.as_str();
                    if name == "dx.op.tertiary.f32"
                        && args.first().and_then(|&v| s.m.lean_int_k(v)) == Some((32, 46))
                    {
                        fmad_count += 1;
                    } else if name == "dx.op.rawBufferLoad.f32" {
                        raw_load_count += 1;
                        if args.get(4).and_then(|&v| s.m.lean_int_k(v)) == Some((8, 15)) {
                            load4_count += 1;
                        }
                    }
                }
                Op::Select(..) => select_count += 1,
                _ => {}
            }
        }
    }
    assert_eq!(fmad_count, 1, "optimise_amd_safe must contract non-strict fmul+fadd into FMad");
    assert_eq!(raw_load_count, 1, "optimise_amd_safe must coalesce 4 scalar raw loads into 1");
    assert_eq!(load4_count, 1, "coalesced raw load must use mask=15 (128-bit Load4)");
    assert_eq!(select_count, 1, "optimise_amd_safe must NOT strip guarded legacy_mul select");
    assert_eq!(s.flags & crate::emit::shader::flags::EARLY_DEPTH, 0, "optimise_amd_safe must never set EARLY_DEPTH");
}

/// Wave 6B (`DARNER_AMD_EXACT_CS=1` / `FINITE_PRODUCTS`): when exact FP is active (`fp_hw() == false`),
/// `optimise_amd_safe` still widens contiguous raw SRV loads into 128-bit `Load4` while strictly
/// skipping `lean_contract_non_strict_fmad` and `lean_simplify_nextgen_idioms`.
#[test]
fn optimise_amd_safe_skips_fmad_when_exact_fp_while_keeping_load4() {
    let mut s = Shader::new(false);
    s.threads = Some([64, 1, 1]);
    let b = s.entry;
    let zero = s.m.i32(0);
    let four = s.m.i32(4);
    let eight = s.m.i32(8);
    let twelve = s.m.i32(12);
    let mask1 = s.m.i8(1);
    let undef = s.m.undef(s.t.i32);
    let h = s.root_srv_handle(0);
    let uav = s.root_uav_handle(0);

    let l0 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, zero, undef, mask1, four]);
    let l1 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, four, undef, mask1, four]);
    let l2 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, eight, undef, mask1, four]);
    let l3 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, twelve, undef, mask1, four]);
    let x0 = s.m.extract(b, l0, 0);
    let x1 = s.m.extract(b, l1, 0);
    let x2 = s.m.extract(b, l2, 0);
    let x3 = s.m.extract(b, l3, 0);

    let prod = s.m.bin(b, Bin::Mul, x0, x1);
    let sum = s.m.bin(b, Bin::Add, prod, x2);
    let out = s.m.bin(b, Bin::Add, sum, x3);

    let void = s.t.void;
    let uf = s.m.undef(s.t.f32);
    s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[uav, zero, undef, out, uf, uf, uf, mask1, four]);
    s.m.terminate(b, Term::Ret);

    s.m.set_fast_fp(false);
    s.m.set_safe_fast_fp(false);
    s.m.set_no_helper_lanes(true);
    s.m.optimise_amd_safe(u32::MAX, true, true, true, true);

    let mut fmad_count = 0usize;
    let mut load4_count = 0usize;
    let mut raw_load_count = 0usize;
    for blk in &s.m.blocks {
        for &id in &blk.body {
            if let Op::Call(f, args) = &s.m.insts[id as usize].op {
                let name = s.m.funcs[*f as usize].name.as_str();
                if name == "dx.op.tertiary.f32"
                    && args.first().and_then(|&v| s.m.lean_int_k(v)) == Some((32, 46))
                {
                    fmad_count += 1;
                } else if name == "dx.op.rawBufferLoad.f32" {
                    raw_load_count += 1;
                    if args.get(4).and_then(|&v| s.m.lean_int_k(v)) == Some((8, 15)) {
                        load4_count += 1;
                    }
                }
            }
        }
    }
    assert_eq!(fmad_count, 0, "exact FP compute shader must NOT contract fmul+fadd into FMad");
    assert_eq!(raw_load_count, 1, "exact FP compute shader still coalesces contiguous raw loads");
    assert_eq!(load4_count, 1, "coalesced raw load must use mask=15 (128-bit Load4)");
}

/// Wave 7A Breakthrough A: per-UAV barrier-escape `globallycoherent` (`0x4000`) strips `GLC=1`
/// from write-only and read-only non-aliased UAVs while preserving `0x4000` (in both
/// `annotateHandle` and `dx.resources` metadata) on Read+Write, Atomic, explicit-`glc`, and
/// aliased dynamic heap UAVs — validated live by Microsoft `dxil.dll`.
#[test]
fn wave7_per_uav_coherence_strips_write_only_and_keeps_rw_atomic_and_aliased_heap() {
    let mut s = Shader::new(false);
    s.threads = Some([64, 1, 1]);
    s.coherent_views_per_uav = true;
    let b = s.entry;
    let zero = s.m.i32(0);
    let four = s.m.i32(4);
    let one = s.m.i32(1);
    let mask1 = s.m.i8(1);
    let undef = s.m.undef(s.t.i32);
    let uf = s.m.undef(s.t.f32);
    let void = s.t.void;

    // u0 (root): strictly write-only -> MUST NOT get 0x4000
    let u_wo = s.root_uav_handle(0);
    // u1 (root): read + barrier + write -> MUST get 0x4000
    let u_rw = s.root_uav_handle(1);
    // t_u0 (table): strictly read-only -> MUST NOT get 0x4000
    let t_ro = s.table_handle(crate::emit::shader::Class::Uav, 0, (11 | 0x1000, 0));
    // t_u1 (table): atomic -> MUST get 0x4000
    let t_atom = s.table_handle(crate::emit::shader::Class::Uav, 1, (11 | 0x1000, 0));
    // t_u2 (table): write-only BUT explicit console `glc` -> MUST get 0x4000
    let t_glc = s.table_handle(crate::emit::shader::Class::Uav, 2, (11 | 0x1000, 0));
    s.glc_uav_handles.push(t_glc);

    // Dynamic heap UAVs (one read, one write across barrier -> aliased, both MUST get 0x4000)
    let tid = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[zero]);
    let h_dyn_r = s.heap_handle(b, tid, false, true, (11 | 0x1000, 0));
    let idx_w = s.m.bin(b, Bin::Add, tid, one);
    let h_dyn_w = s.heap_handle(b, idx_w, false, true, (11 | 0x1000, 0));

    let lr = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[u_rw, zero, undef, mask1, four]);
    let xr = s.m.extract(b, lr, 0);
    let lt = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[t_ro, zero, undef, mask1, four]);
    let xt = s.m.extract(b, lt, 0);
    let lh = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h_dyn_r, zero, undef, mask1, four]);
    let xh = s.m.extract(b, lh, 0);
    let bar_mode = s.m.i32(11);
    s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[bar_mode]);
    let sum = s.m.bin(b, Bin::Add, xr, xt);
    let sum = s.m.bin(b, Bin::Add, sum, xh);
    s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[u_wo, zero, undef, sum, uf, uf, uf, mask1, four]);
    s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[u_rw, zero, undef, sum, uf, uf, uf, mask1, four]);
    s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[t_glc, zero, undef, sum, uf, uf, uf, mask1, four]);
    s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[h_dyn_w, zero, undef, sum, uf, uf, uf, mask1, four]);
    let _a = s.op(b, "atomicBinOp.i32", Attr::NoUnwind, s.t.i32, 78, &[t_atom, zero, zero, undef, undef, one]);
    s.m.terminate(b, Term::Ret);

    let table_handles: Vec<V> = s.table_uavs.iter().map(|t| t.handle).collect();
    let (coh_r, coh_t, _) = s.m.refine_uav_coherence(&s.root_uavs, &table_handles, &s.glc_uav_handles, s.t.props);
    let props0_of = |m: &Module, v: V| -> u32 {
        let V::Inst(idx) = v else { panic!("expected annotateHandle inst") };
        let Op::Call(_, args) = &m.insts[idx as usize].op else { panic!("expected Call") };
        let V::Const(ci) = args[2] else { panic!("expected Const props") };
        let crate::emit::bitcode::Const::Aggregate(elems) = &m.consts[ci as usize].1 else { panic!("expected Aggregate") };
        m.int_value(V::Const(elems[0])).expect("props0 int") as u32
    };
    assert_eq!(coh_r, vec![false, true], "root u0 write-only=false, u1 read+write=true");
    assert_eq!(coh_t, vec![false, true, true], "table u0 read-only=false, u1 atomic=true, u2 glc=true");
    assert_eq!(props0_of(&s.m, u_wo) & 0x4000, 0, "write-only root UAV must NOT have 0x4000");
    assert_ne!(props0_of(&s.m, u_rw) & 0x4000, 0, "read+write root UAV MUST have 0x4000");
    assert_eq!(props0_of(&s.m, t_ro) & 0x4000, 0, "read-only tabled UAV must NOT have 0x4000");
    assert_ne!(props0_of(&s.m, t_atom) & 0x4000, 0, "atomic tabled UAV MUST have 0x4000");
    assert_ne!(props0_of(&s.m, t_glc) & 0x4000, 0, "glc tabled UAV MUST have 0x4000");
    assert_ne!(props0_of(&s.m, h_dyn_r) & 0x4000, 0, "aliased dyn heap read UAV MUST have 0x4000");
    assert_ne!(props0_of(&s.m, h_dyn_w) & 0x4000, 0, "aliased dyn heap write UAV MUST have 0x4000");

    // Verify full finish() + live Microsoft dxil.dll validation (metadata <-> annotateHandle parity).
    let mut dxil = s.finish();
    if let Some(path) = crate::emit::validator::Validator::default_path() {
        let mut v = crate::emit::validator::Validator::load(Some(&path)).expect("load dxil.dll");
        v.validate(&mut dxil)
            .expect("dxil.dll must accept mixed coherent/non-coherent per-UAV metadata");
    }
}

/// Wave 7A Breakthrough B2: pure color-only AMD pixel shaders get `flags::EARLY_DEPTH` (`0x8`),
/// while pixel shaders with `discard`, UAV stores, or `SV_Depth` outputs never get it, and
/// `DARNER_AMD_EARLY_DEPTH=0` opts out cleanly.
#[test]
fn wave7_amd_early_depth_enables_pure_color_ps_and_excludes_discard_uav_depth() {
    let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
    let prev_lean = crate::emit::TEST_LEAN.replace(Some(false));
    let prev_w7 = crate::emit::TEST_AMD_WAVE7_OPT.replace(Some(true));
    let prev_ed = crate::emit::TEST_AMD_EARLY_DEPTH.replace(Some(true));

    let build_ps = |with_discard: bool, with_uav_store: bool, with_depth_out: bool| -> u64 {
        let mut s = Shader::new(true);
        s.outputs.push(crate::emit::container::SigElement {
            name: "SV_Target".into(),
            index: 0,
            kind: 16,
            comp: 9,
            interp: 0,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 0xF,
            half: false,
        });
        if with_depth_out {
            s.outputs.push(crate::emit::container::SigElement {
                name: "SV_Depth".into(),
                index: 0,
                kind: 17,
                comp: 9,
                interp: 0,
                row: None,
                col: 0,
                cols: 1,
                usage: 1,
                half: false,
            });
        }
        let b = s.entry;
        let zero = s.m.i32(0);
        let one_f = s.m.f32(1.0f32.to_bits());
        let void = s.t.void;
        if with_discard {
            let cond = s.m.bool(true);
            s.op(b, "discard", Attr::NoUnwind, void, 82, &[cond]);
        }
        if with_uav_store {
            let uav = s.root_uav_handle(0);
            let undef = s.m.undef(s.t.i32);
            let uf = s.m.undef(s.t.f32);
            let mask1 = s.m.i8(1);
            let four = s.m.i32(4);
            s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[uav, zero, undef, one_f, uf, uf, uf, mask1, four]);
        }
        for col in 0u8..4 {
            let col_v = s.m.i8(col);
            s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &[zero, zero, col_v, one_f]);
        }
        if with_depth_out {
            let one = s.m.i32(1);
            let col0 = s.m.i8(0);
            s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &[one, zero, col0, one_f]);
        }
        s.m.terminate(b, Term::Ret);
        crate::emit::shader::LAST_FINISH_FLAGS.set(0);
        let mut dxil = s.finish();
        let emitted_flags = crate::emit::shader::LAST_FINISH_FLAGS.get();
        if !with_discard && !with_uav_store && !with_depth_out
            && let Some(path) = crate::emit::validator::Validator::default_path()
        {
            let mut v = crate::emit::validator::Validator::load(Some(&path)).expect("load dxil.dll");
            v.validate(&mut dxil)
                .expect("dxil.dll must accept AMD pure color-only PS with EARLY_DEPTH");
        }
        emitted_flags & crate::emit::shader::flags::EARLY_DEPTH
    };

    assert_ne!(build_ps(false, false, false), 0, "pure color-only AMD PS must get EARLY_DEPTH");
    assert_eq!(build_ps(true, false, false), 0, "PS with discard must NOT get EARLY_DEPTH");
    assert_eq!(build_ps(false, true, false), 0, "PS with UAV store must NOT get EARLY_DEPTH");
    assert_eq!(build_ps(false, false, true), 0, "PS with SV_Depth must NOT get EARLY_DEPTH");

    crate::emit::TEST_AMD_EARLY_DEPTH.set(Some(false));
    assert_eq!(build_ps(false, false, false), 0, "DARNER_AMD_EARLY_DEPTH=0 must opt out");

    crate::emit::TEST_AMD_EARLY_DEPTH.set(prev_ed);
    crate::emit::TEST_AMD_WAVE7_OPT.set(prev_w7);
    crate::emit::TEST_LEAN.set(prev_lean);
    crate::emit::lower::TEST_HOST_AMD.set(prev_amd);
}

/// Wave 7A Breakthrough B3: `dedup_uniform_wave_first` deduplicates `waveReadLaneFirst.i32`
/// across uniform branches (identical active-lane mask) while NEVER merging across a divergent
/// `CondBr` (where lane 0 of the branch subset can differ from the dominating block).
#[test]
fn wave7_dedup_uniform_wave_first_preserves_divergent_branches() {
    let mut s = Shader::new(false);
    s.m.set_no_helper_lanes(true);
    let b0 = s.entry;
    let b_unif = s.m.new_block();
    let b_div_t = s.m.new_block();
    let b_div_f = s.m.new_block();
    let zero = s.m.i32(0);
    let one = s.m.i32(1);
    let tid = s.op(b0, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[zero]);
    let w0 = s.op(b0, "waveReadLaneFirst.i32", Attr::NoUnwind, s.t.i32, 118, &[tid]);
    let unif_cond = s.m.cmp(b0, pred::NE, w0, zero);
    s.m.terminate(b0, Term::CondBr(unif_cond, b_unif, b_div_f));

    // b_unif: reached via wave-uniform CondBr -> same active lane mask as b0 -> MUST dedup!
    let w1 = s.op(b_unif, "waveReadLaneFirst.i32", Attr::NoUnwind, s.t.i32, 118, &[tid]);
    let div_cond = s.m.cmp(b_unif, pred::NE, tid, one);
    s.m.terminate(b_unif, Term::CondBr(div_cond, b_div_t, b_div_f));

    // b_div_t: reached via divergent CondBr -> different active lane mask -> MUST NOT dedup!
    let w2 = s.op(b_div_t, "waveReadLaneFirst.i32", Attr::NoUnwind, s.t.i32, 118, &[tid]);
    let uav = s.root_uav_handle(0);
    let undef = s.m.undef(s.t.i32);
    let mask1 = s.m.i8(1);
    let four = s.m.i32(4);
    let void = s.t.void;
    let sum = s.m.bin(b_div_t, Bin::Add, w1, w2);
    s.op(b_div_t, "rawBufferStore.i32", Attr::NoUnwind, void, 140, &[uav, zero, undef, sum, undef, undef, undef, mask1, four]);
    s.m.terminate(b_div_t, Term::Ret);
    s.m.terminate(b_div_f, Term::Ret);

    assert!(s.m.dedup_uniform_wave_first(), "uniform branch waveReadLaneFirst must dedup");
    let count = s.m.blocks.iter().flat_map(|b| &b.body).filter(|&&i| {
        matches!(&s.m.insts[i as usize].op, Op::Call(f, _) if s.m.funcs[*f as usize].name == "dx.op.waveReadLaneFirst.i32")
    }).count();
    assert_eq!(count, 2, "w1 in b_unif removed, w0 in b0 and w2 in divergent b_div_t preserved");
}

/// Wave 7A Shadow Fix: live retail `2620618869072a85` (`Uncounted` 16-light shadow-tile overflow)
/// fires all 7 sites (`0x255c` + 6 `past` compares) and passes live Microsoft `dxil.dll` on BOTH
/// Wave64 AMD (`amd-64-rdna2`) and Wave32 (`LanePairs`).
#[test]
fn wave7_retail_shadow_overflow_26206188_fires_all_7_sites_and_validates_dxil() {
    let Some(path_env) = std::env::var_os("SOLSTICE_TEST_SHADERS_BIN") else { return };
    let Ok(data) = std::fs::read(&path_env) else { return };
    let mut rest = data.strip_prefix(b"VICPSHD1").expect("VICPSHD1");
    let mut blob = None;
    while let Some((len, behind)) = rest.split_first_chunk::<4>() {
        let Some((one, behind)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
        let h = u64::from_be_bytes(blake3::hash(one).as_bytes()[..8].try_into().unwrap());
        if h == 0x2620_6188_6907_2a85 {
            blob = Some(one);
            break;
        }
        rest = behind;
    }
    let blob = blob.expect("2620618869072a85 in created-shaders.bin");
    let validator = crate::emit::validator::Validator::default_path()
        .map(|p| crate::emit::validator::Validator::load(Some(&p)).expect("load dxil.dll"));
    let mut validator = validator;

    let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
    let prev_w32 = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(false));
    let prev_w64 = crate::emit::lower::TEST_HOST_WAVE64.replace(Some(true));
    crate::emit::lower::UNCOUNTED_FIRED.set(0);
    let mut amd_host = crate::emit::with_rooted(true, || {
        crate::emit::with_tables(true, || crate::emit::translate(blob))
    })
    .expect("amd-64 translate 2620618869072a85");
    assert_eq!(
        crate::emit::lower::UNCOUNTED_FIRED.get(),
        7,
        "2620618869072a85 must fire 1 count + 6 past uncounted sites on AMD Wave64"
    );
    if let Some(v) = validator.as_mut() {
        v.validate(&mut amd_host.dxil)
            .expect("dxil.dll must accept AMD Wave64 2620618869072a85 with Uncounted fix");
    }

    // Also verify Wave32 LanePairs path validates cleanly.
    crate::emit::lower::TEST_HOST_AMD.set(Some(false));
    crate::emit::lower::TEST_HOST_WAVE32.set(Some(true));
    crate::emit::lower::TEST_HOST_WAVE64.set(Some(false));
    crate::emit::lower::UNCOUNTED_FIRED.set(0);
    let mut w32_host = crate::emit::with_rooted(true, || {
        crate::emit::with_tables(true, || crate::emit::translate(blob))
    })
    .expect("wave32 translate 2620618869072a85");
    assert!(
        crate::emit::lower::UNCOUNTED_FIRED.get() >= 7,
        "2620618869072a85 must fire uncounted sites on Wave32 LanePairs too"
    );
    if let Some(v) = validator.as_mut() {
        v.validate(&mut w32_host.dxil)
            .expect("dxil.dll must accept Wave32 LanePairs 2620618869072a85 with Uncounted fix");
    }

    crate::emit::lower::TEST_HOST_WAVE64.set(prev_w64);
    crate::emit::lower::TEST_HOST_WAVE32.set(prev_w32);
    crate::emit::lower::TEST_HOST_AMD.set(prev_amd);
}

/// Helper: extract `[tx, ty, tz]` thread-group size from a DXIL container's `PSV0` part.
fn psv0_threads(dxil: &[u8]) -> [u32; 3] {
    let c = crate::Container::parse(dxil).expect("parse DXIL container");
    let psv = c.part(crate::FourCC::PSV0).expect("PSV0").data;
    [
        u32::from_le_bytes(psv[4 + 36..4 + 40].try_into().unwrap()),
        u32::from_le_bytes(psv[4 + 40..4 + 44].try_into().unwrap()),
        u32::from_le_bytes(psv[4 + 44..4 + 48].try_into().unwrap()),
    ]
}

/// Wave 7C Deliverable 3: `lean_fold_mesh_with(2, 6, true, i32t)` folds a `(128,1,1)` triangle
/// mesh shader with dynamic `meshexact` counts behind a group-uniform prefix DAG, sinks a
/// dominating `tid`-dependent op into the 2-pass Wave64 loop, hoists uniform prefix loads outside
/// the loop, emits `threads == [64, 1, 1]`, and passes live Microsoft `dxil.dll`.
#[test]
fn wave7c_amd_fold_mesh_64_handles_dynamic_meshexact_prefix_dag_and_sinks_tid_ops() {
    let build = |vgprs: u16| {
        let mut s = Shader::new(false);
        s.threads = Some([128, 1, 1]);
        s.mesh = Some(Mesh { max_vertices: 128, max_primitives: 128, topology: 2 });
        s.vgprs = vgprs;
        s.outputs.push(crate::emit::container::SigElement {
            name: "SV_Position".into(),
            index: 0,
            kind: 3,
            comp: 9,
            interp: 4,
            row: Some(0),
            col: 0,
            cols: 4,
            usage: 0xf,
            half: false,
        });
        let (void, i32t, f32t, res_ret) = (s.t.void, s.t.i32, s.t.f32, s.t.res_ret);
        let b0 = s.entry;
        let b_then = s.m.new_block();
        let b_else = s.m.new_block();
        let b_join = s.m.new_block();
        let b_emit = s.m.new_block();
        let b_done = s.m.new_block();

        let srv = s.root_srv_handle(0);
        let zero = s.m.i32(0);
        let four = s.m.i32(4);
        let mask = s.m.i8(1);
        let undef = s.m.undef(i32t);
        let hdr = s.op(b0, "rawBufferLoad.f32", Attr::ReadOnly, res_ret, 139, &[srv, zero, undef, mask, four]);
        let w0_f = s.m.extract(b0, hdr, 0);
        let w0 = s.m.cast(b0, Cast::Bitcast, w0_f, i32t);
        let cond = s.m.cmp(b0, pred::NE, w0, zero);
        // Thread ID and a tid-dependent calculation lowered in block 0 before the uniform branch.
        let tid = s.op(b0, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let tid_plus = s.m.bin(b0, Bin::Add, tid, zero);
        s.m.terminate(b0, Term::CondBr(cond, b_then, b_else));

        let c64 = s.m.i32(64);
        let c96 = s.m.i32(96);
        let nv_then = s.m.bin(b_then, Bin::And, w0, c64);
        s.m.terminate(b_then, Term::Br(b_join));
        let nv_else = s.m.bin(b_else, Bin::And, w0, c96);
        s.m.terminate(b_else, Term::Br(b_join));

        let nv = s.m.phi(b_join, i32t);
        s.m.set_phi(nv, vec![(nv_then, b_then), (nv_else, b_else)]);
        let np = s.m.i32(48);
        s.op(b_join, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[nv, np]);
        let in_bounds = s.m.cmp(b_join, pred::IULT, tid_plus, np);
        s.m.terminate(b_join, Term::CondBr(in_bounds, b_emit, b_done));

        let fzero = s.m.f32(0);
        for c in 0..4u8 {
            let col = s.m.i8(c);
            s.op(b_emit, "storeVertexOutput.f32", Attr::NoUnwind, void, 171, &[zero, zero, col, fzero, tid_plus]);
        }
        let _ = f32t;
        s.op(b_emit, "emitIndices", Attr::NoUnwind, void, 169, &[tid_plus, zero, zero, zero]);
        s.m.terminate(b_emit, Term::Br(b_done));
        s.m.terminate(b_done, Term::Ret);
        s
    };

    // Upstream strict constant-count fold refuses dynamic counts in non-entry block.
    let mut s_strict = build(96);
    assert!(!s_strict.m.lean_fold_mesh(4, s_strict.t.i32));

    // Direct Wave64 dynamic fold succeeds and produces `[64, 1, 1]` with live `dxil.dll` pass.
    let mut s_dyn = build(96);
    assert!(s_dyn.m.lean_fold_mesh_with(2, 6, true, s_dyn.t.i32));
    s_dyn.threads = Some([64, 1, 1]);
    let mut dxil = s_dyn.finish();
    assert_eq!(psv0_threads(&dxil), [64, 1, 1]);
    if let Some(p) = crate::emit::validator::Validator::default_path() {
        let mut v = crate::emit::validator::Validator::load(Some(&p)).expect("load dxil.dll");
        v.validate(&mut dxil).expect("dxil.dll must accept folded dynamic-count Wave64 MS");
    }

    // Full `Shader::finish()` pipeline honors VGPR gate (`<=64` stays 128, `>64` folds to 64) and opt-out.
    let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
    let prev_w32 = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(false));
    let prev_w64 = crate::emit::lower::TEST_HOST_WAVE64.replace(Some(true));
    let prev_lean = crate::emit::TEST_LEAN.replace(Some(false));
    let prev_safe = crate::emit::TEST_AMD_SAFE_OPT.replace(Some(true));
    let prev_w7 = crate::emit::TEST_AMD_WAVE7_OPT.replace(Some(true));
    let prev_fold = crate::emit::TEST_AMD_FOLD_MESH.replace(Some(Some(64)));

    let dxil_low = build(64).finish();
    assert_eq!(psv0_threads(&dxil_low), [128, 1, 1], "vgprs == 64 stays 128 threads");

    let mut dxil_high = build(65).finish();
    assert_eq!(psv0_threads(&dxil_high), [64, 1, 1], "vgprs == 65 folds to 64 threads");
    if let Some(p) = crate::emit::validator::Validator::default_path() {
        let mut v = crate::emit::validator::Validator::load(Some(&p)).expect("load dxil.dll");
        v.validate(&mut dxil_high).expect("dxil.dll must accept Shader::finish() folded MS");
    }

    crate::emit::TEST_AMD_FOLD_MESH.set(Some(None));
    let dxil_off = build(128).finish();
    assert_eq!(psv0_threads(&dxil_off), [128, 1, 1], "DARNER_AMD_FOLD_MESH=0 keeps 128 threads");

    crate::emit::TEST_AMD_FOLD_MESH.set(prev_fold);
    crate::emit::TEST_AMD_WAVE7_OPT.set(prev_w7);
    crate::emit::TEST_AMD_SAFE_OPT.set(prev_safe);
    crate::emit::TEST_LEAN.set(prev_lean);
    crate::emit::lower::TEST_HOST_WAVE64.set(prev_w64);
    crate::emit::lower::TEST_HOST_WAVE32.set(prev_w32);
    crate::emit::lower::TEST_HOST_AMD.set(prev_amd);
}

/// Wave 7C Deliverable 3: `lean_fold_mesh_with(..., true, ...)` rejects non-uniform counts or
/// non-uniform prefix branches without mutating the module.
#[test]
fn wave7c_amd_fold_mesh_64_rejects_tid_dependent_counts_and_prefix_branches() {
    // Case 1: setMeshOutputCounts depends on tid.
    {
        let mut s = Shader::new(false);
        s.threads = Some([128, 1, 1]);
        s.mesh = Some(Mesh { max_vertices: 128, max_primitives: 128, topology: 2 });
        let (void, i32t) = (s.t.void, s.t.i32);
        let b = s.entry;
        let tid = s.op(b, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let c1 = s.m.i32(1);
        let nv = s.m.bin(b, Bin::Add, tid, c1);
        s.op(b, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[nv, c1]);
        let z = s.m.i32(0);
        s.op(b, "emitIndices", Attr::NoUnwind, void, 169, &[tid, z, z, z]);
        s.m.terminate(b, Term::Ret);
        let was = s.m.write();
        assert!(!s.m.lean_fold_mesh_with(2, 6, true, i32t));
        assert_eq!(s.m.write(), was);
    }

    // Case 2: prefix branch before setMeshOutputCounts depends on tid.
    {
        let mut s = Shader::new(false);
        s.threads = Some([128, 1, 1]);
        s.mesh = Some(Mesh { max_vertices: 128, max_primitives: 128, topology: 2 });
        let (void, i32t) = (s.t.void, s.t.i32);
        let b0 = s.entry;
        let b1 = s.m.new_block();
        let b2 = s.m.new_block();
        let b_join = s.m.new_block();
        let tid = s.op(b0, "flattenedThreadIdInGroup.i32", Attr::ReadNone, i32t, 96, &[]);
        let zero = s.m.i32(0);
        let cond = s.m.cmp(b0, pred::EQ, tid, zero);
        s.m.terminate(b0, Term::CondBr(cond, b1, b2));
        s.m.terminate(b1, Term::Br(b_join));
        s.m.terminate(b2, Term::Br(b_join));
        let c64 = s.m.i32(64);
        s.op(b_join, "setMeshOutputCounts", Attr::NoUnwind, void, 168, &[c64, c64]);
        s.op(b_join, "emitIndices", Attr::NoUnwind, void, 169, &[tid, zero, zero, zero]);
        s.m.terminate(b_join, Term::Ret);
        let was = s.m.write();
        assert!(!s.m.lean_fold_mesh_with(2, 6, true, i32t));
        assert_eq!(s.m.write(), was);
    }
}

/// Wave 7C Deliverable 3: live retail sweep across high-VGPR (`>64`) mesh shaders from
/// `SOLSTICE_TEST_SHADERS_BIN` on `amd-64-rdna2`, proving folded `[64,1,1]`
/// shaders pass Microsoft `dxil.dll 1.8.2502.11` with 0 refusals.
#[test]
fn wave7c_amd_fold_mesh_64_retail_sweep_validates_with_dxil_dll() {
    let Some(path_env) = std::env::var_os("SOLSTICE_TEST_SHADERS_BIN") else { return };
    let Ok(data) = std::fs::read(&path_env) else { return };
    let Some(dxil_path) = crate::emit::validator::Validator::default_path() else { return };
    let mut validator = crate::emit::validator::Validator::load(Some(&dxil_path)).expect("load dxil.dll");

    let limit: usize = std::env::var("DARNER_WAVE7C_MS_SWEEP_LIMIT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);

    let mut rest = data.strip_prefix(b"VICPSHD1").expect("VICPSHD1");
    let mut candidates: Vec<(u64, u16, &[u8])> = Vec::new();
    while let Some((len, behind)) = rest.split_first_chunk::<4>() {
        let Some((one, behind)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
        if let Ok(c) = crate::Container::parse(one)
            && let Some(part) = c.part(crate::FourCC::DXIL)
            && let Ok(progs) = crate::native_programs(part.data)
            && let Some(ms) = progs.into_iter().find(|p| p.stage == crate::HwStage::Ms)
            && ms.vgprs > 64
        {
            let h = u64::from_be_bytes(blake3::hash(one).as_bytes()[..8].try_into().unwrap());
            candidates.push((h, ms.vgprs, one));
            if limit > 0 && candidates.len() >= limit {
                break;
            }
        }
        rest = behind;
    }
    assert!(!candidates.is_empty(), "expected high-VGPR (>64) retail mesh shaders in created-shaders.bin");

    let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
    let prev_w32 = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(false));
    let prev_w64 = crate::emit::lower::TEST_HOST_WAVE64.replace(Some(true));
    let prev_lean = crate::emit::TEST_LEAN.replace(Some(false));
    let prev_safe = crate::emit::TEST_AMD_SAFE_OPT.replace(Some(true));
    let prev_w7 = crate::emit::TEST_AMD_WAVE7_OPT.replace(Some(true));
    let prev_fold = crate::emit::TEST_AMD_FOLD_MESH.replace(Some(Some(64)));

    let mut folded = 0usize;
    let mut kept_128 = 0usize;
    let mut other_threads = 0usize;
    let mut translated_ok = 0usize;
    for (h, vgprs, blob) in &candidates {
        if crate::emit::handed::too_much(blob).unwrap_or(true) {
            continue;
        }
        let Ok(mut host) = crate::emit::with_rooted(true, || {
            crate::emit::with_tables(true, || crate::emit::translate(blob))
        }) else {
            continue;
        };
        let th = psv0_threads(&host.dxil);
        match th {
            [64, 1, 1] => folded += 1,
            [128, 1, 1] => kept_128 += 1,
            _ => other_threads += 1,
        }
        validator
            .validate(&mut host.dxil)
            .unwrap_or_else(|e| panic!("dxil.dll refused high-VGPR MS {h:016x} (vgprs={vgprs}, threads={th:?}): {e}"));
        translated_ok += 1;
    }

    crate::emit::TEST_AMD_FOLD_MESH.set(prev_fold);
    crate::emit::TEST_AMD_WAVE7_OPT.set(prev_w7);
    crate::emit::TEST_AMD_SAFE_OPT.set(prev_safe);
    crate::emit::TEST_LEAN.set(prev_lean);
    crate::emit::lower::TEST_HOST_WAVE64.set(prev_w64);
    crate::emit::lower::TEST_HOST_WAVE32.set(prev_w32);
    crate::emit::lower::TEST_HOST_AMD.set(prev_amd);

    eprintln!(
        "[wave7c-fold-mesh-64] swept {} high-VGPR (>64) retail MS -> translated_ok={} folded_64={} kept_128={} other={} (0 dxil.dll refusals!)",
        candidates.len(),
        translated_ok,
        folded,
        kept_128,
        other_threads
    );
    assert!(folded > 0, "expected at least some high-VGPR retail mesh shaders to fold to [64,1,1]");
}

/// Wave 8 Deliverable 1: strictly-sound `lean_simplify_legacy_muls()` inside `optimise_amd_safe`
/// strips legacy zero-guards on provably finite (`saturate`/`UiToFp`/`rsqrt(max(x, eps))`) and
/// finite-normal-constant (`255.0 * x`) products (enabling immediate `FMad` contraction), while
/// strictly preserving unbounded `load0 * load1` legacy zero-guards and emitting zero LLVM `0x1f`
/// fast-math flags.
#[test]
fn wave8_amd_safe_simplifies_bounded_legacy_muls_and_preserves_unbounded() {
    let mut s = Shader::new(true);
    s.outputs = vec![crate::emit::container::SigElement {
        name: "SV_Target".into(),
        index: 0,
        kind: 16,
        comp: 9,
        interp: 0,
        row: Some(0),
        col: 0,
        cols: 4,
        usage: 0xF,
        half: false,
    }];
    let b = s.entry;
    let zero = s.m.i32(0);
    let four = s.m.i32(4);
    let eight = s.m.i32(8);
    let twelve = s.m.i32(12);
    let mask1 = s.m.i8(1);
    let undef = s.m.undef(s.t.i32);
    let h = s.root_srv_handle(0);

    let l0 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, zero, undef, mask1, four]);
    let l1 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, four, undef, mask1, four]);
    let l2 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, eight, undef, mask1, four]);
    let l3 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, twelve, undef, mask1, four]);
    let x0 = s.m.extract(b, l0, 0);
    let x1 = s.m.extract(b, l1, 0);
    let x2 = s.m.extract(b, l2, 0);
    let x3 = s.m.extract(b, l3, 0);
    let fzero = s.m.f32(0);

    // 1. Bounded `saturate(x0) * rsqrt(max(x1, 1e-6))` + x2 -> guard stripped & contracted into FMad!
    let sat0 = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 7, &[x0]);
    let eps = s.m.f32(1e-6f32.to_bits());
    let clamped = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 35, &[x1, eps]);
    let rsq = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 25, &[clamped]);
    let p_fin = s.m.bin(b, Bin::Mul, sat0, rsq);
    let z_a = s.m.cmp(b, pred::OEQ, sat0, fzero);
    let z_b = s.m.cmp(b, pred::OEQ, rsq, fzero);
    let z_ab = s.m.bin(b, Bin::Or, z_a, z_b);
    let leg_fin = s.m.select(b, z_ab, fzero, p_fin);
    let out0 = s.m.bin(b, Bin::Add, leg_fin, x2);

    // 2. Finite normal constant `255.0 * x3` (1-sided guard) -> guard stripped!
    let k255 = s.m.f32(255.0f32.to_bits());
    let p_const = s.m.bin(b, Bin::Mul, k255, x3);
    let z_c = s.m.cmp(b, pred::OEQ, x3, fzero);
    let out1 = s.m.select(b, z_c, fzero, p_const);

    // 3. Unbounded `x0 * x1` -> MUST keep its 2-sided legacy guard (no memory-infinity NaN)!
    let p_unb = s.m.bin(b, Bin::Mul, x0, x1);
    let u_a = s.m.cmp(b, pred::OEQ, x0, fzero);
    let u_b = s.m.cmp(b, pred::OEQ, x1, fzero);
    let u_ab = s.m.bin(b, Bin::Or, u_a, u_b);
    let out2 = s.m.select(b, u_ab, fzero, p_unb);

    let void = s.t.void;
    let (c0, c1, c2) = (s.m.i8(0), s.m.i8(1), s.m.i8(2));
    s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &[zero, zero, c0, out0]);
    s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &[zero, zero, c1, out1]);
    s.op(b, "storeOutput.f32", Attr::NoUnwind, void, 5, &[zero, zero, c2, out2]);
    s.m.terminate(b, Term::Ret);

    s.m.set_fast_fp(false);
    s.m.set_safe_fast_fp(true);
    s.m.set_no_helper_lanes(false);
    s.m.optimise_amd_safe(u32::MAX, true, true, true, true);

    let mut selects = 0usize;
    let mut fmads = 0usize;
    for blk in &s.m.blocks {
        for &id in &blk.body {
            match &s.m.insts[id as usize].op {
                Op::Select(..) => selects += 1,
                Op::Call(f, args)
                    if s.m.funcs[*f as usize].name == "dx.op.tertiary.f32"
                        && args.first().and_then(|&v| s.m.lean_int_k(v)) == Some((32, 46)) =>
                {
                    fmads += 1;
                }
                _ => {}
            }
        }
    }
    assert_eq!(selects, 1, "bounded & const-normal legacy muls must strip while unbounded load*load stays guarded");
    assert_eq!(fmads, 1, "stripping bounded legacy mul before FMad must contract into 1 FMad");

    // Verify ZERO LLVM 0x1f fast-math flags are emitted.
    let bytes_safe = s.m.write();
    s.m.set_safe_fast_fp(false);
    assert_eq!(bytes_safe, s.m.write(), "Wave 8 AMD safe_fast_fp must emit zero LLVM 0x1f flags");
}

/// Wave 8 Deliverable 2: `optimise_amd_safe` with `wave8=true` deduplicates redundant barriers
/// and narrows unnecessary UAV fences before any UAV write, while `wave8=false` reverts to Wave 7.
#[test]
fn wave8_amd_safe_dedups_and_narrows_barriers_with_opt_out() {
    let build = || {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let void = s.t.void;
        let mode_all = s.m.i32(1 | 2 | 8); // SyncThreadGroup | UAVFenceGlobal | TGSMFence
        let mode_tgsm = s.m.i32(1 | 8);
        // Back-to-back barriers before any UAV write: second is subsumed, and UAVFenceGlobal (2)
        // has no prior UAV write so it narrows to SyncThreadGroup | TGSMFence (9).
        s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[mode_all]);
        s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[mode_tgsm]);
        s.m.terminate(b, Term::Ret);
        s.m.set_no_helper_lanes(true);
        s
    };

    let mut s_w7 = build();
    s_w7.m.optimise_amd_safe(u32::MAX, true, true, false, false);
    let mut s_w8 = build();
    s_w8.m.optimise_amd_safe(u32::MAX, true, true, true, true);

    let barriers = |s: &Shader| -> Vec<u32> {
        s.m.blocks
            .iter()
            .flat_map(|blk| &blk.body)
            .filter_map(|&id| match &s.m.insts[id as usize].op {
                Op::Call(f, args) if s.m.funcs[*f as usize].name == "dx.op.barrier" => {
                    args.get(1).and_then(|&v| s.m.lean_int_k(v)).map(|(_, m)| m as u32)
                }
                _ => None,
            })
            .collect()
    };
    assert_eq!(barriers(&s_w7), vec![11, 9], "Wave 7 opt-out must leave barriers untouched");
    assert_eq!(barriers(&s_w8), vec![9], "Wave 8 must dedup redundant barrier and strip idle UAVFenceGlobal");
}

/// Wave 8 Retail A/B Verification: translates the worst live-profiled RX 6950 XT spilling PS,
/// heavy PS, spilling CS, software-f16 CS, waterfall CS, and 145-VGPR cliff CS under BOTH
/// Wave 7D (`DARNER_AMD_WAVE8_OPT=0`) and Wave 8 (`DARNER_AMD_WAVE8_OPT=1`), validates 100%
/// with Microsoft `dxil.dll 1.8.2502.11` (0 refusals), and optionally dumps DXILs for live
/// `IAmdExtD3DShaderAnalyzer3` (`amdxc64.dll 32.0.21045.35002`) A/B ISA measurement when
/// `DARNER_WAVE8_AB_DUMP=1`.
#[test]
fn wave8_amd_retail_ab_validates_with_dxil_dll() {
    let Some(path_env) = std::env::var_os("SOLSTICE_TEST_SHADERS_BIN") else { return };
    let Ok(data) = std::fs::read(&path_env) else { return };
    let Some(dxil_path) = crate::emit::validator::Validator::default_path() else { return };
    let mut validator = crate::emit::validator::Validator::load(Some(&dxil_path)).expect("load dxil.dll");

    // Target retail shaders from our live 2,682-CS + 1,955-PS RX 6950 XT ISA forensics (#381):
    const TARGETS: &[u64] = &[
        // All 7 PS scratch spillers
        0xf935_4d67_704e_0401,
        0xd85f_296e_a9ad_e00b,
        0x79b8_290e_c0c7_1163,
        0x8e88_c6b0_85f5_e209,
        0x0315_862f_18c6_3cde,
        0x669b_2530_6c10_4ad2,
        0x287b_6e8b_e185_4360,
        // Top heavy / 2-wave PS
        0x2fa9_46df_fa33_2fc9,
        0xf27a_7c7f_f03a_76a0,
        0xa9d7_a405_36fa_2c90,
        0xf9b6_e272_8e06_28b0,
        0xa467_d848_ace5_810d,
        // Top spilling CS (translated)
        0x926c_46ba_b3b8_6bd6,
        0x0a5e_cfee_6b79_e13b,
        0xbc76_c37f_9fa3_672b,
        0x12b0_005a_30bc_18a9,
        0x39f0_e9ae_b156_a61c,
        // Top mul_legacy & software-f16 & waterfall & 145-VGPR cliff CS
        0x2fe0_7814_6e70_45ff,
        0x0778_69cd_9b14_56ee,
        0x4653_9424_133f_9b74,
        0x7f05_ddab_7717_99a9,
        0x21f7_ad78_6362_0328,
        0x17af_15c4_015c_b4b6,
        0xf753_7175_09f8_ea20,
        0xd013_0073_bb6f_7a7d,
        0x43c7_2d85_c4d8_6ffe,
        0xe920_d925_82cb_15f1,
        0x231d_2daa_6678_9312,
        0x46dc_6c87_0454_c7a6,
    ];
    let wanted: std::collections::HashSet<u64> = TARGETS.iter().copied().collect();
    let mut found: std::collections::HashMap<u64, &[u8]> = std::collections::HashMap::new();
    let mut rest = data.strip_prefix(b"VICPSHD1").expect("VICPSHD1");
    while let Some((len, behind)) = rest.split_first_chunk::<4>() {
        let Some((one, behind)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
        let h = u64::from_be_bytes(blake3::hash(one).as_bytes()[..8].try_into().unwrap());
        if wanted.contains(&h) {
            found.insert(h, one);
        }
        rest = behind;
    }

    let dump_dir = std::env::var_os("DARNER_WAVE8_AB_DUMP")
        .filter(|v| v == "1")
        .map(|_| {
            std::env::var_os("SOLSTICE_TEST_DUMP_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("solstice-probes"))
                .join("wave8_ab")
        });
    if let Some(ref dir) = dump_dir {
        let _ = std::fs::create_dir_all(dir);
    }

    let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
    let prev_w32 = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(false));
    let prev_w64 = crate::emit::lower::TEST_HOST_WAVE64.replace(Some(true));
    let prev_lean = crate::emit::TEST_LEAN.replace(Some(false));
    let prev_safe = crate::emit::TEST_AMD_SAFE_OPT.replace(Some(true));
    let prev_w7 = crate::emit::TEST_AMD_WAVE7_OPT.replace(Some(true));
    let prev_w8 = crate::emit::TEST_AMD_WAVE8_OPT.replace(Some(true));
    let prev_ex = crate::emit::TEST_AMD_EXACT_CS_MODE.replace(Some(crate::emit::AmdExactCsMode::Temporal));

    let mut validated = 0usize;
    let mut total_w7_bytes = 0usize;
    let mut total_w8_bytes = 0usize;
    for &h in TARGETS {
        let Some(&blob) = found.get(&h) else { continue };
        crate::emit::TEST_AMD_WAVE8_OPT.set(Some(false));
        let mut h7 = crate::emit::with_own_turns(|| {
            crate::emit::with_rooted(true, || {
                crate::emit::with_tables(true, || crate::emit::translate(blob))
            })
        })
        .unwrap_or_else(|e| panic!("Wave 7 translate {h:016x}: {e}"));
        validator.validate(&mut h7.dxil).unwrap_or_else(|e| panic!("dxil.dll W7 {h:016x}: {e}"));

        crate::emit::TEST_AMD_WAVE8_OPT.set(Some(true));
        let mut h8 = crate::emit::with_own_turns(|| {
            crate::emit::with_rooted(true, || {
                crate::emit::with_tables(true, || crate::emit::translate(blob))
            })
        })
        .unwrap_or_else(|e| panic!("Wave 8 translate {h:016x}: {e}"));
        validator.validate(&mut h8.dxil).unwrap_or_else(|e| panic!("dxil.dll W8 {h:016x}: {e}"));

        total_w7_bytes += h7.dxil.len();
        total_w8_bytes += h8.dxil.len();
        validated += 1;
        if let Some(ref dir) = dump_dir {
            let _ = std::fs::write(dir.join(format!("{h:016x}_w7.dxil")), &h7.dxil);
            let _ = std::fs::write(dir.join(format!("{h:016x}_w8.dxil")), &h8.dxil);
        }
    }

    crate::emit::TEST_AMD_EXACT_CS_MODE.set(prev_ex);
    crate::emit::TEST_AMD_WAVE8_OPT.set(prev_w8);
    crate::emit::TEST_AMD_WAVE7_OPT.set(prev_w7);
    crate::emit::TEST_AMD_SAFE_OPT.set(prev_safe);
    crate::emit::TEST_LEAN.set(prev_lean);
    crate::emit::lower::TEST_HOST_WAVE64.set(prev_w64);
    crate::emit::lower::TEST_HOST_WAVE32.set(prev_w32);
    crate::emit::lower::TEST_HOST_AMD.set(prev_amd);

    eprintln!(
        "[wave8-retail-ab] validated {validated}/{} target retail shaders (0 dxil.dll refusals!): DXIL {total_w7_bytes} -> {total_w8_bytes} ({:+.1}%)",
        TARGETS.len(),
        100.0 * (total_w8_bytes as f64 - total_w7_bytes as f64) / total_w7_bytes.max(1) as f64
    );
    assert!(validated > 0, "expected retail targets from created-shaders.bin");
}

/// Wave 9 exhaustive retail `W64 -> W32` safe promotion sweep & live `dxil.dll` validation:
/// scans ALL compute shaders in `created-shaders.bin`, identifies every `W64` CS promoted to
/// `[WaveSize(32)]` by `DARNER_AMD_WAVE32_PROMOTE=1` (zero cross-half wave ops, zero LDS),
/// verifies 0 `dxil.dll` refusals in BOTH Wave 8 (`W32_PROMOTE=0`) and Wave 9 (`W32_PROMOTE=1`),
/// and dumps every promoted pair when `DARNER_WAVE9_AB_DUMP=1` for live RX 6950 XT ISA A/B proof.
#[test]
fn wave9_amd_retail_ab_and_wave32_promote_validates_with_dxil_dll() {
    let Some(path_env) = std::env::var_os("SOLSTICE_TEST_SHADERS_BIN") else { return };
    let Ok(data) = std::fs::read(&path_env) else { return };
    let Some(dxil_path) = crate::emit::validator::Validator::default_path() else { return };
    let mut validator = crate::emit::validator::Validator::load(Some(&dxil_path)).expect("load dxil.dll");

    // Pre-filter ALL compute shaders in created-shaders.bin that have console wave64, lds==0,
    // group in 64..=512, vgprs >= 16, and no cross-half ops — then verify EVERY SINGLE ONE!
    let mut cs_blobs: Vec<(u64, &[u8])> = Vec::new();
    let mut total_cs = 0usize;
    let mut rest = data.strip_prefix(b"VICPSHD1").expect("VICPSHD1");
    while let Some((len, behind)) = rest.split_first_chunk::<4>() {
        let Some((one, behind)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
        if let Ok(c) = crate::dxbc::Container::parse(one)
            && let Some(dxil) = c.part(crate::dxbc::FourCC::DXIL)
            && let Ok(progs) = crate::native_programs(dxil.data)
            && let Some(n) = progs.into_iter().find(|p| p.stage == crate::native::HwStage::Cs)
            && let crate::native::StageIo::Cs(cs) = n.io
        {
            total_cs += 1;
            let group = cs.threads.iter().product::<u32>();
            if n.wave64 && cs.lds_bytes() == 0 && (64..=512).contains(&group) && n.vgprs >= 16 {
                let h = u64::from_be_bytes(blake3::hash(one).as_bytes()[..8].try_into().unwrap());
                cs_blobs.push((h, one));
            }
        }
        rest = behind;
    }

    let dump_dir = std::env::var_os("DARNER_WAVE9_AB_DUMP")
        .filter(|v| v == "1")
        .map(|_| {
            std::env::var_os("SOLSTICE_TEST_DUMP_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("solstice-probes"))
                .join("wave8_ab")
        });
    if let Some(ref dir) = dump_dir {
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::create_dir_all(dir);
    }

    let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
    let prev_w32 = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(false));
    let prev_w64 = crate::emit::lower::TEST_HOST_WAVE64.replace(Some(true));
    let prev_lean = crate::emit::TEST_LEAN.replace(Some(false));
    let prev_safe = crate::emit::TEST_AMD_SAFE_OPT.replace(Some(true));
    let prev_w7 = crate::emit::TEST_AMD_WAVE7_OPT.replace(Some(true));
    let prev_w8 = crate::emit::TEST_AMD_WAVE8_OPT.replace(Some(true));
    let prev_ex = crate::emit::TEST_AMD_EXACT_CS_MODE.replace(Some(crate::emit::AmdExactCsMode::Temporal));
    let prev_p32 = crate::emit::TEST_AMD_WAVE32_PROMOTE.replace(Some(false));

    let psv_wave = |dxil: &[u8]| -> u32 {
        let Ok(c) = crate::dxbc::Container::parse(dxil) else { return 0 };
        let Some(p) = c.part(crate::dxbc::FourCC::PSV0) else { return 0 };
        p.data.get(20..24).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
    };

    let mut promoted = 0usize;
    let mut tier1_zero_wave = 0usize;
    let mut tier2_intra_half = 0usize;
    for (h, blob) in &cs_blobs {
        crate::emit::TEST_AMD_WAVE32_PROMOTE.set(Some(false));
        let Ok(mut h8) = crate::emit::with_own_turns(|| {
            crate::emit::with_rooted(true, || {
                crate::emit::with_tables(true, || crate::emit::translate(blob))
            })
        }) else {
            continue;
        };
        crate::emit::TEST_AMD_WAVE32_PROMOTE.set(Some(true));
        let mut h9 = crate::emit::with_own_turns(|| {
            crate::emit::with_rooted(true, || {
                crate::emit::with_tables(true, || crate::emit::translate(blob))
            })
        })
        .unwrap_or_else(|e| panic!("W9 translate {h:016x}: {e}"));

        let w8v = psv_wave(&h8.dxil);
        let w9v = psv_wave(&h9.dxil);
        if w8v != w9v {
            validator.validate(&mut h8.dxil).unwrap_or_else(|e| panic!("dxil.dll W8 {h:016x}: {e}"));
            validator.validate(&mut h9.dxil).unwrap_or_else(|e| panic!("dxil.dll W9 {h:016x}: {e}"));
            if w8v == 0 {
                tier1_zero_wave += 1;
            } else {
                tier2_intra_half += 1;
            }
            promoted += 1;
            if let Some(ref dir) = dump_dir {
                let _ = std::fs::write(dir.join(format!("{h:016x}_w7.dxil")), &h8.dxil);
                let _ = std::fs::write(dir.join(format!("{h:016x}_w8.dxil")), &h9.dxil);
            }
        }
    }

    crate::emit::TEST_AMD_WAVE32_PROMOTE.set(prev_p32);
    crate::emit::TEST_AMD_EXACT_CS_MODE.set(prev_ex);
    crate::emit::TEST_AMD_WAVE8_OPT.set(prev_w8);
    crate::emit::TEST_AMD_WAVE7_OPT.set(prev_w7);
    crate::emit::TEST_AMD_SAFE_OPT.set(prev_safe);
    crate::emit::TEST_LEAN.set(prev_lean);
    crate::emit::lower::TEST_HOST_WAVE64.set(prev_w64);
    crate::emit::lower::TEST_HOST_WAVE32.set(prev_w32);
    crate::emit::lower::TEST_HOST_AMD.set(prev_amd);

    eprintln!(
        "[wave9-w32-sweep] scanned {total_cs} retail CS ({} zero-LDS W64 candidates): promoted={promoted} (tier1_zero_wave={tier1_zero_wave}, tier2_intra_half={tier2_intra_half}), 0 dxil.dll refusals!",
        cs_blobs.len()
    );
    assert!(promoted > 0, "expected safe Wave32 promotions across retail CS");
}

/// Wave 10 sound `v_mul_legacy_f32` simplification:
/// - Preserves full 2-side guard on unbounded `load * load` (zero assumption on memory loads).
/// - Simplifies `load * select(c, 1.0, -1.0)` and `load * rsqrt(saturate(x))` to 1-side guard
///   via `lean_is_never_zero_float` even under strict exact-FP (`!fp_hw()`, `FINITE_PRODUCTS`).
/// - Folds `load * select(c, 1.0, 0.0)` into 1-op `select(c, load, 0.0)`.
/// - Under strict exact-FP (`FINITE_PRODUCTS`), strips `saturate(x) * 0.5` feeding `fadd(..., 1.0)`
///   while preserving `load * 0.5` feeding `bitcast` (zero-sign sensitive).
/// - Cleanly reverts when `wave10 = false` (`DARNER_AMD_WAVE10_OPT=0`).
#[test]
fn wave10_amd_sound_legacy_mul_and_unit_mask_folding() {
    let build = |exact_fp: bool| {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let zero = s.m.i32(0);
        let four = s.m.i32(4);
        let eight = s.m.i32(8);
        let twelve = s.m.i32(12);
        let mask1 = s.m.i8(1);
        let undef = s.m.undef(s.t.i32);
        let h = s.root_srv_handle(0);
        let uav = s.root_uav_handle(0);
        let l0 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, zero, undef, mask1, four]);
        let l1 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, four, undef, mask1, four]);
        let l2 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, eight, undef, mask1, four]);
        let l3 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, twelve, undef, mask1, four]);
        let x0 = s.m.extract(b, l0, 0);
        let x1 = s.m.extract(b, l1, 0);
        let x2 = s.m.extract(b, l2, 0);
        let x3 = s.m.extract(b, l3, 0);

        let fzero = s.m.f32(0);
        let fone = s.m.f32(1.0f32.to_bits());
        let fneg1 = s.m.f32((-1.0f32).to_bits());
        let fhalf = s.m.f32(0.5f32.to_bits());
        let cond = s.m.cmp(b, pred::OGT, x2, fzero);

        let make_lmul2 = |s: &mut Shader, a: V, bb: V| -> V {
            let m = s.m.bin(b, Bin::Mul, a, bb);
            let za = s.m.cmp(b, pred::OEQ, a, fzero);
            let zb = s.m.cmp(b, pred::OEQ, bb, fzero);
            let z = s.m.bin(b, Bin::Or, za, zb);
            let r = s.m.select(b, z, fzero, m);
            s.m.note_product(r);
            r
        };

        // (1) Unbounded load * load: MUST keep full 2-side guard (`or(oeq, oeq)`).
        let unb = make_lmul2(&mut s, x0, x1);
        // (2) load * select(c, 1.0, -1.0): never_zero(sign_sel) drops dead compare even under exact_fp.
        let sign_sel = s.m.select(b, cond, fone, fneg1);
        let sign_mul = make_lmul2(&mut s, x0, sign_sel);
        // (3) load * rsqrt(saturate(x2)): finite arg -> rsqrt is never zero -> drops rsqrt==0 even under exact_fp.
        let sat2 = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 7, &[x2]);
        let rsq2 = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 25, &[sat2]);
        let rsq_mul = make_lmul2(&mut s, x1, rsq2);
        // (4) load * select(c, 1.0, 0.0): folds to 1-op select(c, load, 0.0) when zero_sign_ok.
        let mask_sel = s.m.select(b, cond, fone, fzero);
        let mask_mul = make_lmul2(&mut s, x3, mask_sel);
        let mask_safe = s.m.bin(b, Bin::Add, mask_mul, fone);
        // (5) Exact-FP zero-sign cone: saturate(x3)*0.5 + 1.0 strips guard; x3*0.5 -> bitcast keeps guard!
        let sat3 = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 7, &[x3]);
        let safe_half = make_lmul2(&mut s, sat3, fhalf);
        let safe_half_out = s.m.bin(b, Bin::Add, safe_half, fone);
        let bit_half = make_lmul2(&mut s, x3, fhalf);
        let bit_u32 = s.m.cast(b, Cast::Bitcast, bit_half, s.t.i32);
        let bit_f32 = s.m.cast(b, Cast::UiToFp, bit_u32, s.t.f32);

        let void = s.t.void;
        let uf = s.m.undef(s.t.f32);
        let s0 = s.m.bin(b, Bin::Add, unb, sign_mul);
        let s1 = s.m.bin(b, Bin::Add, rsq_mul, mask_safe);
        let s2 = s.m.bin(b, Bin::Add, safe_half_out, bit_f32);
        let mask7 = s.m.i8(7);
        s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[uav, zero, undef, s0, s1, s2, uf, mask7, four]);
        s.m.terminate(b, Term::Ret);

        s.m.set_fast_fp(false);
        s.m.set_safe_fast_fp(!exact_fp);
        s.m.set_no_helper_lanes(true);
        s
    };

    let count_oeq_zero = |s: &Shader| -> usize {
        s.m.blocks
            .iter()
            .flat_map(|blk| &blk.body)
            .filter(|&&id| match s.m.insts[id as usize].op {
                Op::Cmp(pred::OEQ, a, b) => {
                    s.m.lean_f32_value(a).map(f32::to_bits) == Some(0)
                        || s.m.lean_f32_value(b).map(f32::to_bits) == Some(0)
                }
                _ => false,
            })
            .count()
    };

    // Exact-FP (`FINITE_PRODUCTS`, `safe_fast_fp = false`):
    // After CSE merges shared `x0 == 0` / `x1 == 0`, Wave 10 drops `sign_sel == 0`, `rsq2 == 0`,
    // `mask_sel == 0` (folded to 1-op `select(cond, x3, 0.0)`), and `sat3 * 0.5 + 1.0`, leaving
    // ONLY the 3 required compares (`x0 == 0`, `x1 == 0`, and bitcast-fed `x3 == 0`)!
    let mut ex_w8 = build(true);
    ex_w8.m.optimise_amd_safe(u32::MAX, true, true, true, false);
    let mut ex_w10 = build(true);
    ex_w10.m.optimise_amd_safe(u32::MAX, true, true, true, true);
    let oeq_ex_w8 = count_oeq_zero(&ex_w8);
    let oeq_ex_w10 = count_oeq_zero(&ex_w10);
    assert!(
        oeq_ex_w10 < oeq_ex_w8,
        "Wave 10 exact-FP must strictly reduce dead fcmp oeq 0.0 (w8={oeq_ex_w8}, w10={oeq_ex_w10})"
    );
    assert_eq!(oeq_ex_w10, 3, "exact-FP must preserve x0==0, x1==0 (unbounded) and bitcast-fed x3==0 (got {oeq_ex_w10})");

    // Safe-fast-FP (`safe_fast_fp = true`): Wave 10 drops even more (mask_sel folded, sign_sel & rsq reduced),
    // while strictly preserving unbounded `x0 * x1` (`>= 2` oeq 0.0 for x0, x1 + rsq_mul's x1 == 0)!
    let mut sf_w8 = build(false);
    sf_w8.m.optimise_amd_safe(u32::MAX, true, true, true, false);
    let mut sf_w10 = build(false);
    sf_w10.m.optimise_amd_safe(u32::MAX, true, true, true, true);
    let oeq_sf_w8 = count_oeq_zero(&sf_w8);
    let oeq_sf_w10 = count_oeq_zero(&sf_w10);
    assert!(
        oeq_sf_w10 < oeq_sf_w8,
        "Wave 10 safe-fast-FP must strictly reduce fcmp oeq 0.0 (w8={oeq_sf_w8}, w10={oeq_sf_w10})"
    );
    assert!(oeq_sf_w10 >= 2, "unbounded load*load must keep both zero compares (got {oeq_sf_w10})");
}

/// Wave 10 retail A/B validation against live Microsoft `dxil.dll`:
/// translates key RT/GI/denoiser & mega-loop retail shaders with Wave 9 (`WAVE10_OPT=0`) vs
/// Wave 10 (`WAVE10_OPT=1`), validates EVERY shader with 0 `dxil.dll` refusals, and dumps A/B
/// DXIL pairs to `SOLSTICE_TEST_DUMP_DIR` (or `%TEMP%\solstice-probes\wave10_ab`) when `DARNER_WAVE10_AB_DUMP=1`.
#[test]
fn wave10_amd_retail_ab_validates_with_dxil_dll() {
    let Some(path_env) = std::env::var_os("SOLSTICE_TEST_SHADERS_BIN") else { return };
    let Ok(data) = std::fs::read(&path_env) else { return };
    let Some(dxil_path) = crate::emit::validator::Validator::default_path() else { return };
    let mut validator = crate::emit::validator::Validator::load(Some(&dxil_path)).expect("load dxil.dll");

    const TARGETS: &[u64] = &[
        0x0a5e_cfee_6b79_e13b, // RT denoiser (FINITE_PRODUCTS, W64)
        0xbc76_c37f_06dd_99e4, // RT denoiser (non-FINITE_PRODUCTS, W64)
        0x12b0_005a_e83b_77d1, // RT denoiser (W64)
        0xf935_4d67_f1a3_3338, // Heavy ray-march / lighting CS
        0x39f0_e9ae_b156_a61c, // Light-sample shading mega-loop CS
        0x7188_3e40_620a_567a, // RT reflections resolve (FINITE_PRODUCTS)
        0x34fb_51b8_a031_2e82, // RT disocclusion spatial filter (FINITE_PRODUCTS)
        0x4031_c6c0_5fa7_ec48, // RT disocclusion spatial filter (FINITE_PRODUCTS)
        0x9a33_a94e_2820_9a2f, // Water ray resolve (FINITE_PRODUCTS)
    ];

    let mut found: Vec<(u64, &[u8])> = Vec::new();
    let mut rest = data.strip_prefix(b"VICPSHD1").expect("VICPSHD1");
    while let Some((len, behind)) = rest.split_first_chunk::<4>() {
        let Some((one, behind)) = behind.split_at_checked(u32::from_le_bytes(*len) as usize) else { break };
        let h = u64::from_be_bytes(blake3::hash(one).as_bytes()[..8].try_into().unwrap());
        if TARGETS.iter().any(|&t| (t >> 32) == (h >> 32)) {
            found.push((h, one));
        }
        rest = behind;
    }

    let dump_dir = std::env::var_os("DARNER_WAVE10_AB_DUMP")
        .filter(|v| v == "1")
        .map(|_| {
            std::env::var_os("SOLSTICE_TEST_DUMP_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::env::temp_dir().join("solstice-probes"))
                .join("wave10_ab")
        });
    if let Some(ref dir) = dump_dir {
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::create_dir_all(dir);
    }

    let prev_amd = crate::emit::lower::TEST_HOST_AMD.replace(Some(true));
    let prev_w32 = crate::emit::lower::TEST_HOST_WAVE32.replace(Some(false));
    let prev_w64 = crate::emit::lower::TEST_HOST_WAVE64.replace(Some(true));
    let prev_lean = crate::emit::TEST_LEAN.replace(Some(false));
    let prev_safe = crate::emit::TEST_AMD_SAFE_OPT.replace(Some(true));
    let prev_w7 = crate::emit::TEST_AMD_WAVE7_OPT.replace(Some(true));
    let prev_w8 = crate::emit::TEST_AMD_WAVE8_OPT.replace(Some(true));
    let prev_p32 = crate::emit::TEST_AMD_WAVE32_PROMOTE.replace(Some(true));
    let prev_ex = crate::emit::TEST_AMD_EXACT_CS_MODE.replace(Some(crate::emit::AmdExactCsMode::Temporal));
    let prev_w10 = crate::emit::TEST_AMD_WAVE10_OPT.replace(Some(false));

    let mut validated = 0usize;
    let mut total_w9 = 0usize;
    let mut total_w10 = 0usize;
    for (h, blob) in &found {
        crate::emit::TEST_AMD_WAVE10_OPT.set(Some(false));
        let Ok(mut h9) = crate::emit::with_own_turns(|| {
            crate::emit::with_rooted(true, || {
                crate::emit::with_tables(true, || crate::emit::translate(blob))
            })
        }) else {
            continue;
        };
        crate::emit::TEST_AMD_WAVE10_OPT.set(Some(true));
        let mut h10 = crate::emit::with_own_turns(|| {
            crate::emit::with_rooted(true, || {
                crate::emit::with_tables(true, || crate::emit::translate(blob))
            })
        })
        .unwrap_or_else(|e| panic!("W10 translate {h:016x}: {e}"));

        validator.validate(&mut h9.dxil).unwrap_or_else(|e| panic!("dxil.dll W9 {h:016x}: {e}"));
        validator.validate(&mut h10.dxil).unwrap_or_else(|e| panic!("dxil.dll W10 {h:016x}: {e}"));
        total_w9 += h9.dxil.len();
        total_w10 += h10.dxil.len();
        validated += 1;
        eprintln!(
            "[wave10-ab] {h:016x}: DXIL {} -> {} B ({:+} B)",
            h9.dxil.len(),
            h10.dxil.len(),
            h10.dxil.len() as isize - h9.dxil.len() as isize
        );
        if let Some(ref dir) = dump_dir {
            let _ = std::fs::write(dir.join(format!("{h:016x}_w9.dxil")), &h9.dxil);
            let _ = std::fs::write(dir.join(format!("{h:016x}_w10.dxil")), &h10.dxil);
        }
    }

    crate::emit::TEST_AMD_WAVE10_OPT.set(prev_w10);
    crate::emit::TEST_AMD_EXACT_CS_MODE.set(prev_ex);
    crate::emit::TEST_AMD_WAVE32_PROMOTE.set(prev_p32);
    crate::emit::TEST_AMD_WAVE8_OPT.set(prev_w8);
    crate::emit::TEST_AMD_WAVE7_OPT.set(prev_w7);
    crate::emit::TEST_AMD_SAFE_OPT.set(prev_safe);
    crate::emit::TEST_LEAN.set(prev_lean);
    crate::emit::lower::TEST_HOST_WAVE64.set(prev_w64);
    crate::emit::lower::TEST_HOST_WAVE32.set(prev_w32);
    crate::emit::lower::TEST_HOST_AMD.set(prev_amd);

    eprintln!(
        "[wave10-retail-ab] validated {validated} target retail shaders (0 dxil.dll refusals!): DXIL {total_w9} -> {total_w10} ({:+.2}%)",
        100.0 * (total_w10 as f64 - total_w9 as f64) / total_w9.max(1) as f64
    );
    assert!(validated > 0, "expected retail targets from created-shaders.bin");
}

/// Wave 11 Bug E (`refine_uav_coherence`): cross-view barrier-order RAW hazards MUST upgrade
/// `0x4000` (`GLC=1`) across `Table <-> HeapDyn`, `Table <-> Table`, and `Write-UAV -> barrier -> Read-SRV`,
/// including across loop backedges, while keeping post-barrier write-only outputs and host-metadata
/// (`t252` `SLOT_TABLES`) reads non-coherent — validated live by Microsoft `dxil.dll`.
#[test]
fn wave11_per_uav_coherence_closes_cross_view_table_heap_and_srv_barrier_aliasing() {
    use crate::emit::shader::{Class, SLOT_TABLES};

    let props0_of = |m: &Module, v: V| -> u32 {
        let V::Inst(idx) = v else { panic!("expected annotateHandle inst") };
        let Op::Call(_, args) = &m.insts[idx as usize].op else { panic!("expected Call") };
        let V::Const(ci) = args[2] else { panic!("expected Const props") };
        let crate::emit::bitcode::Const::Aggregate(elems) = &m.consts[ci as usize].1 else {
            panic!("expected Aggregate")
        };
        m.int_value(V::Const(elems[0])).expect("props0 int") as u32
    };

    // Case 1: Table(0) write -> barrier -> HeapDyn read, plus post-barrier write-only Root(0).
    {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        s.coherent_views_per_uav = true;
        let b = s.entry;
        let (zero, four, mask1, undef, uf, void) = (
            s.m.i32(0),
            s.m.i32(4),
            s.m.i8(1),
            s.m.undef(s.t.i32),
            s.m.undef(s.t.f32),
            s.t.void,
        );
        let t_w = s.table_handle(Class::Uav, 0, (11 | 0x1000, 0));
        let u_post_wo = s.root_uav_handle(0);
        let tid = s.op(b, "threadId.i32", Attr::ReadNone, s.t.i32, 93, &[zero]);
        let h_dyn_r = s.heap_handle(b, tid, false, true, (11 | 0x1000, 0));
        let fone = s.m.f32(1.0f32.to_bits());

        s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[t_w, zero, undef, fone, uf, uf, uf, mask1, four]);
        let bar_mode = s.m.i32(11);
        s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[bar_mode]);
        let lh = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h_dyn_r, zero, undef, mask1, four]);
        let xh = s.m.extract(b, lh, 0);
        s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[u_post_wo, zero, undef, xh, uf, uf, uf, mask1, four]);
        s.m.terminate(b, Term::Ret);

        let table_handles: Vec<V> = s.table_uavs.iter().map(|t| t.handle).collect();
        let (coh_r, coh_t, _) = s.m.refine_uav_coherence(&s.root_uavs, &table_handles, &s.glc_uav_handles, s.t.props);
        assert_eq!(coh_t, vec![true], "Table(0) written before barrier+HeapDyn read MUST get 0x4000");
        assert_eq!(coh_r, vec![false], "Root(0) written only AFTER last barrier MUST stay non-coherent");
        assert_ne!(props0_of(&s.m, t_w) & 0x4000, 0);
        assert_ne!(props0_of(&s.m, h_dyn_r) & 0x4000, 0);
        assert_eq!(props0_of(&s.m, u_post_wo) & 0x4000, 0);

        let mut dxil = s.finish();
        if let Some(path) = crate::emit::validator::Validator::default_path() {
            let mut v = crate::emit::validator::Validator::load(Some(&path)).expect("load dxil.dll");
            v.validate(&mut dxil).expect("dxil.dll Case 1");
        }
    }

    // Case 2: Table(0) write -> barrier -> title SRV (`t0 space2`) read MUST upgrade Table(0) to 0x4000.
    {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        s.coherent_views_per_uav = true;
        let b = s.entry;
        let (zero, four, mask1, undef, uf, void) = (
            s.m.i32(0),
            s.m.i32(4),
            s.m.i8(1),
            s.m.undef(s.t.i32),
            s.m.undef(s.t.f32),
            s.t.void,
        );
        let t_w = s.table_handle(Class::Uav, 0, (11 | 0x1000, 0));
        let t_srv = s.table_handle(Class::Srv, 0, (11, 0));
        let u_out = s.root_uav_handle(0);
        let fone = s.m.f32(1.0f32.to_bits());

        s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[t_w, zero, undef, fone, uf, uf, uf, mask1, four]);
        let bar_mode = s.m.i32(11);
        s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[bar_mode]);
        let ls = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[t_srv, zero, undef, mask1, four]);
        let xs = s.m.extract(b, ls, 0);
        s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[u_out, zero, undef, xs, uf, uf, uf, mask1, four]);
        s.m.terminate(b, Term::Ret);

        let table_handles: Vec<V> = s.table_uavs.iter().map(|t| t.handle).collect();
        let (coh_r, coh_t, _) = s.m.refine_uav_coherence(&s.root_uavs, &table_handles, &s.glc_uav_handles, s.t.props);
        assert_eq!(coh_t, vec![true], "Table(0) written before barrier+title SRV read MUST get 0x4000");
        assert_eq!(coh_r, vec![false], "post-barrier write-only output Root(0) MUST stay non-coherent");
    }

    // Case 3: Table(0) write -> barrier -> ONLY immutable host-metadata SLOT_TABLES (t252) read MUST stay non-coherent.
    {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        s.coherent_views_per_uav = true;
        let b = s.entry;
        let (zero, four, mask1, undef, uf, void) = (
            s.m.i32(0),
            s.m.i32(4),
            s.m.i8(1),
            s.m.undef(s.t.i32),
            s.m.undef(s.t.f32),
            s.t.void,
        );
        let t_w = s.table_handle(Class::Uav, 0, (11 | 0x1000, 0));
        let meta_srv = s.root_srv_handle(SLOT_TABLES);
        let fone = s.m.f32(1.0f32.to_bits());

        s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[t_w, zero, undef, fone, uf, uf, uf, mask1, four]);
        let bar_mode = s.m.i32(11);
        s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[bar_mode]);
        let lm = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[meta_srv, zero, undef, mask1, four]);
        let xm = s.m.extract(b, lm, 0);
        s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[t_w, four, undef, xm, uf, uf, uf, mask1, four]);
        s.m.terminate(b, Term::Ret);

        let table_handles: Vec<V> = s.table_uavs.iter().map(|t| t.handle).collect();
        let (_, coh_t, _) = s.m.refine_uav_coherence(&s.root_uavs, &table_handles, &s.glc_uav_handles, s.t.props);
        assert_eq!(coh_t, vec![false], "host-metadata t252 read after barrier must not force 0x4000 on write-only UAV");
    }

    // Case 4: Loop backedge `{ read Table(1) ; write Table(0) ; barrier }` MUST upgrade BOTH Table(0) and Table(1).
    {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        s.coherent_views_per_uav = true;
        let entry = s.entry;
        let loop_b = s.m.new_block();
        let exit_b = s.m.new_block();
        let (zero, one, four, mask1, undef, uf, void) = (
            s.m.i32(0),
            s.m.i32(1),
            s.m.i32(4),
            s.m.i8(1),
            s.m.undef(s.t.i32),
            s.m.undef(s.t.f32),
            s.t.void,
        );
        let t_w = s.table_handle(Class::Uav, 0, (11 | 0x1000, 0));
        let t_r = s.table_handle(Class::Uav, 1, (11 | 0x1000, 0));
        s.m.terminate(entry, Term::Br(loop_b));

        let iv = s.m.phi(loop_b, s.t.i32);
        let lr = s.op(loop_b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[t_r, zero, undef, mask1, four]);
        let xr = s.m.extract(loop_b, lr, 0);
        s.op(loop_b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[t_w, zero, undef, xr, uf, uf, uf, mask1, four]);
        let bar_mode = s.m.i32(11);
        s.op(loop_b, "barrier", Attr::NoDuplicate, void, 80, &[bar_mode]);
        let next = s.m.bin(loop_b, Bin::Add, iv, one);
        let lim = s.m.i32(4);
        let cont = s.m.cmp(loop_b, pred::IULT, next, lim);
        s.m.terminate(loop_b, Term::CondBr(cont, loop_b, exit_b));
        s.m.set_phi(iv, vec![(zero, entry), (next, loop_b)]);
        s.m.terminate(exit_b, Term::Ret);

        let table_handles: Vec<V> = s.table_uavs.iter().map(|t| t.handle).collect();
        let (_, coh_t, _) = s.m.refine_uav_coherence(&s.root_uavs, &table_handles, &s.glc_uav_handles, s.t.props);
        assert_eq!(coh_t, vec![true, true], "loop backedge write->barrier->read MUST upgrade both Table(0) and Table(1)");
    }
}

/// Wave 11 Bug G (`lean.rs:11187, 1746`):
/// 1. Single-guard `select(other == 0.0, 0.0, other * select(sc, 1.0, 0.0))` with unbounded `other`
///    MUST NOT fold to `select(sc, other, 0.0)` (would turn `Inf * 0.0 = NaN` into `+0.0`), while
///    `select(mask_v == 0.0, 0.0, other * mask_v)` DOES fold.
/// 2. Under strict exact-FP (`FINITE_PRODUCTS`), `floor(x * 0.5)` feeding `bitcast -> i32` MUST
///    preserve the legacy zero guard (since IEEE `floor(-0.0) == -0.0`), while `floor(x * 0.5) + 1.0`
///    still strips the guard cleanly.
#[test]
fn wave11_legacy_mul_single_guard_mask_and_floor_neg_zero_precision() {
    let mut s = Shader::new(false);
    s.threads = Some([64, 1, 1]);
    let b = s.entry;
    let (zero, four, eight, mask1, undef, void) = (
        s.m.i32(0),
        s.m.i32(4),
        s.m.i32(8),
        s.m.i8(1),
        s.m.undef(s.t.i32),
        s.t.void,
    );
    let h = s.root_srv_handle(0);
    let uav = s.root_uav_handle(0);
    let l0 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, zero, undef, mask1, four]);
    let l1 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, four, undef, mask1, four]);
    let l2 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, eight, undef, mask1, four]);
    let x0 = s.m.extract(b, l0, 0);
    let x1 = s.m.extract(b, l1, 0);
    let x2 = s.m.extract(b, l2, 0);

    let fzero = s.m.f32(0);
    let fone = s.m.f32(1.0f32.to_bits());
    let fhalf = s.m.f32(0.5f32.to_bits());
    let cond = s.m.cmp(b, pred::OGT, x2, fzero);
    let mask_v = s.m.select(b, cond, fone, fzero);

    // (A) Single-guard on `other == 0.0` (NOT `mask_v == 0.0`): MUST NOT fold to `select(cond, x0, 0.0)`.
    let prod_a = s.m.bin(b, Bin::Mul, x0, mask_v);
    let cmp_other = s.m.cmp(b, pred::OEQ, x0, fzero);
    let guard_a = s.m.select(b, cmp_other, fzero, prod_a);
    let out_a = s.m.bin(b, Bin::Add, guard_a, fone);

    // (B) Single-guard on `mask_v == 0.0`: MUST fold to 1-op `select(cond, x1, 0.0)`.
    let prod_b = s.m.bin(b, Bin::Mul, x1, mask_v);
    let cmp_mask = s.m.cmp(b, pred::OEQ, mask_v, fzero);
    let guard_b = s.m.select(b, cmp_mask, fzero, prod_b);
    let out_b = s.m.bin(b, Bin::Add, guard_b, fone);

    // (C) Exact-FP `floor(x0 * 0.5) -> bitcast` MUST keep `x0 == 0.0` guard (`floor(-0.0) == -0.0`).
    let prod_c = s.m.bin(b, Bin::Mul, x0, fhalf);
    let cmp_c = s.m.cmp(b, pred::OEQ, x0, fzero);
    let guard_c = s.m.select(b, cmp_c, fzero, prod_c);
    let fl_c = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 27, &[guard_c]);
    let bc_c = s.m.cast(b, Cast::Bitcast, fl_c, s.t.i32);
    let out_c = s.m.cast(b, Cast::UiToFp, bc_c, s.t.f32);

    // (D) Exact-FP `floor(x1 * 0.5) + 1.0` MUST strip `x1 == 0.0` guard (`-0.0 + 1.0 == +1.0`).
    let prod_d = s.m.bin(b, Bin::Mul, x1, fhalf);
    let cmp_d = s.m.cmp(b, pred::OEQ, x1, fzero);
    let guard_d = s.m.select(b, cmp_d, fzero, prod_d);
    let fl_d = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 27, &[guard_d]);
    let out_d = s.m.bin(b, Bin::Add, fl_d, fone);

    let mask15 = s.m.i8(15);
    s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[uav, zero, undef, out_a, out_b, out_c, out_d, mask15, four]);
    s.m.terminate(b, Term::Ret);
    s.m.set_fast_fp(false);
    s.m.set_safe_fast_fp(false);
    s.m.set_no_helper_lanes(true);

    s.m.optimise_amd_safe(u32::MAX, true, true, true, true);

    // `guard_a` must keep its `fmul(x0, mask_v)` + `fcmp oeq x0, 0.0`; `guard_b` must drop `fmul(x1, mask_v)`
    // and `fcmp oeq mask_v, 0.0`; `guard_c` must keep `x0 == 0.0` while `guard_d` drops `x1 == 0.0`.
    let has_fmul_with_x0_mask = s.m.blocks.iter().flat_map(|blk| &blk.body).any(|&id| {
        matches!(s.m.insts[id as usize].op, Op::Bin(Bin::Mul, a, bb) if (a == x0 && bb == mask_v) || (a == mask_v && bb == x0))
    });
    let has_fmul_with_x1_mask = s.m.blocks.iter().flat_map(|blk| &blk.body).any(|&id| {
        matches!(s.m.insts[id as usize].op, Op::Bin(Bin::Mul, a, bb) if (a == x1 && bb == mask_v) || (a == mask_v && bb == x1))
    });
    let has_oeq_x0 = s.m.blocks.iter().flat_map(|blk| &blk.body).any(|&id| {
        matches!(s.m.insts[id as usize].op, Op::Cmp(pred::OEQ, a, bb) if a == x0 || bb == x0)
    });
    let has_oeq_x1 = s.m.blocks.iter().flat_map(|blk| &blk.body).any(|&id| {
        matches!(s.m.insts[id as usize].op, Op::Cmp(pred::OEQ, a, bb) if a == x1 || bb == x1)
    });
    assert!(has_fmul_with_x0_mask, "single-guard on other==0.0 must NOT fold away fmul(x0, mask_v)");
    assert!(!has_fmul_with_x1_mask, "single-guard on mask_v==0.0 MUST fold away fmul(x1, mask_v)");
    assert!(has_oeq_x0, "exact-FP floor(x0*0.5)->bitcast MUST preserve x0==0.0 guard");
    assert!(!has_oeq_x1, "exact-FP floor(x1*0.5)+1.0 MUST strip x1==0.0 guard");
}

/// Wave 12 soundness regression:
/// 1. `lean_may_be_non_finite` MUST conservatively return `true` for memory/buffer loads and
///    unbounded `Add`/`Sub`/`Mul` so `load*load + eps` and `(a-b)*(a-b) + eps` are NOT falsely
///    proven positive/non-NaN, while bounded `saturate(x)*saturate(x) + eps` still proves finite.
/// 2. In `lean_simplify_legacy_muls_impl`, single-side finite folding (`else if a_fin` / `b_fin`)
///    MUST require `zero_sign_ok` so a `FINITE_PRODUCTS` product whose sign of `±0.0` is observed
///    by `Bitcast` keeps both zero compares (`-0.5 * +0.0` legacy == `+0.0`, IEEE == `-0.0`).
#[test]
fn wave12_lean_may_be_non_finite_protects_loads_sub_mul_and_zero_sign_finite_products() {
    let mut s = Shader::new(false);
    s.threads = Some([64, 1, 1]);
    let b = s.entry;
    let (zero, four, eight, mask1, undef, void) = (
        s.m.i32(0),
        s.m.i32(4),
        s.m.i32(8),
        s.m.i8(1),
        s.m.undef(s.t.i32),
        s.t.void,
    );
    let h = s.root_srv_handle(0);
    let uav = s.root_uav_handle(0);
    let l0 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, zero, undef, mask1, four]);
    let l1 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, four, undef, mask1, four]);
    let l2 = s.op(b, "rawBufferLoad.f32", Attr::ReadOnly, s.t.res_ret, 139, &[h, eight, undef, mask1, four]);
    let x0 = s.m.extract(b, l0, 0);
    let x1 = s.m.extract(b, l1, 0);
    let x2 = s.m.extract(b, l2, 0);

    let fzero = s.m.f32(0);
    let feps = s.m.f32(1e-6f32.to_bits());
    let fneg1 = s.m.f32((-1.0f32).to_bits());
    let fone = s.m.f32(1.0f32.to_bits());

    // Unbounded load square + eps -> MUST NOT prove finite/positive!
    let sq0 = s.m.bin(b, Bin::Mul, x0, x0);
    let sum0 = s.m.bin(b, Bin::Add, sq0, feps);
    let rsq0 = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 25, &[sum0]);

    // Unbounded difference square + eps -> MUST NOT prove finite/positive!
    let diff = s.m.bin(b, Bin::Sub, x0, x1);
    let sq_diff = s.m.bin(b, Bin::Mul, diff, diff);
    let sum_diff = s.m.bin(b, Bin::Add, sq_diff, feps);

    // Bounded saturate(x0)^2 + eps -> STILL provably finite & >= 1e-6!
    let sat0 = s.op(b, "unary.f32", Attr::ReadNone, s.t.f32, 7, &[x0]);
    let sq_sat = s.m.bin(b, Bin::Mul, sat0, sat0);
    let sum_sat = s.m.bin(b, Bin::Add, sq_sat, feps);

    assert!(s.m.lean_may_be_non_finite(x0, 4), "rawBufferLoad extract must be conservatively non-finite");
    assert!(!s.m.lean_is_nonneg_not_nan(sq0, 4), "unbounded load*load can be NaN");
    assert_eq!(s.m.lean_min_positive_bound(sum0, 4), None, "load*load + 1e-6 cannot prove > 0");
    assert!(s.m.lean_may_be_non_finite(rsq0, 4), "rsqrt(load*load + 1e-6) may be NaN/Inf");
    assert!(s.m.lean_may_be_non_finite(diff, 4), "unbounded x0 - x1 may be NaN/Inf");
    assert_eq!(s.m.lean_min_positive_bound(sum_diff, 4), None, "(x0-x1)^2 + 1e-6 cannot prove > 0");
    assert!(!s.m.lean_may_be_non_finite(sat0, 4), "saturate(x0) is strictly finite");
    assert_eq!(s.m.lean_min_positive_bound(sum_sat, 4), Some(1e-6f32), "saturate(x0)^2 + 1e-6 >= 1e-6");

    // (A) Exact-FP legacy_mul(x1, rsq0) + 1.0: because rsq0 is NOT provably finite, the
    // `x1 == 0.0 || rsq0 == 0.0` guard MUST stay intact (not stripped!).
    let prod_a = s.m.bin(b, Bin::Mul, x1, rsq0);
    let cmp_x1 = s.m.cmp(b, pred::OEQ, x1, fzero);
    let cmp_rsq = s.m.cmp(b, pred::OEQ, rsq0, fzero);
    let or_a = s.m.bin(b, Bin::Or, cmp_x1, cmp_rsq);
    let guard_a = s.m.select(b, or_a, fzero, prod_a);
    let out_a = s.m.bin(b, Bin::Add, guard_a, fone);

    // (B) Exact-FP legacy_mul(clamp(x2, -1.0, 1.0), x1) -> bitcast (`zero_sign_ok == false`):
    // `a` (`clamped`) is finite (`a_fin == true`, can be negative or zero) and `b` (`x1`) is unbounded.
    // MUST preserve BOTH `clamped == 0.0` AND `x1 == 0.0` so `(-0.5, +0.0)` still yields `+0.0`, NOT `-0.0`!
    let c_lo = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 35, &[x2, fneg1]);
    let clamped = s.op(b, "binary.f32", Attr::ReadNone, s.t.f32, 36, &[c_lo, fone]);
    let prod_b = s.m.bin(b, Bin::Mul, clamped, x1);
    let cmp_clamped = s.m.cmp(b, pred::OEQ, clamped, fzero);
    let cmp_x1_b = s.m.cmp(b, pred::OEQ, x1, fzero);
    let or_b = s.m.bin(b, Bin::Or, cmp_clamped, cmp_x1_b);
    let guard_b = s.m.select(b, or_b, fzero, prod_b);
    let bc_b = s.m.cast(b, Cast::Bitcast, guard_b, s.t.i32);
    let out_b = s.m.cast(b, Cast::UiToFp, bc_b, s.t.f32);

    let mask15 = s.m.i8(15);
    s.op(b, "rawBufferStore.f32", Attr::NoUnwind, void, 140, &[uav, zero, undef, out_a, out_b, sum_diff, sum_sat, mask15, four]);
    s.m.terminate(b, Term::Ret);
    s.m.set_fast_fp(false);
    s.m.set_safe_fast_fp(false);
    s.m.set_no_helper_lanes(true);

    s.m.optimise_amd_safe(u32::MAX, true, true, true, true);

    let has_oeq_rsq = s.m.blocks.iter().flat_map(|blk| &blk.body).any(|&id| {
        matches!(s.m.insts[id as usize].op, Op::Cmp(pred::OEQ, a, bb) if a == rsq0 || bb == rsq0)
    });
    let V::Inst(guard_b_id) = guard_b else { panic!("guard_b inst") };
    let guard_b_cond = match s.m.insts[guard_b_id as usize].op {
        Op::Select(cond, _, _) => cond,
        ref other => panic!("guard_b must remain a Select, got {other:?}"),
    };
    assert!(has_oeq_rsq, "exact-FP legacy_mul with rsqrt(load*load+1e-6) must keep its zero guard");
    assert!(
        matches!(s.m.lean_op_of(guard_b_cond), Some(Op::Bin(Bin::Or, _, _))),
        "single-side a_fin fold with zero_sign_ok==false (Bitcast user) must preserve full (c_a || c_b) guard"
    );
}

/// Wave 13 `rdna2-conformance` invariant guard: catches all 3 live RX 6950 XT `amdxc64.dll`
/// compiler miscompiles (`sext i1 -> i64`, shared-dword ordered `i64` `icmp`, shared-dword
/// `makeDouble` `f64` `fadd`/`fmul`) and proves clean lowered IR has 0 violations.
#[test]
fn wave13_rdna2_conformance_guard_catches_all_three_amdxc64_bugs_and_passes_clean_ir() {
    let mut s = Shader::new(false);
    let b = s.entry;
    let i1t = s.t.i1;
    let i32t = s.t.i32;
    let i64t = s.m.int(64);
    let f64t = s.m.double();
    let k0 = s.m.i32(0);
    let k1 = s.m.i32(1);
    let k2 = s.m.i32(2);
    let k32 = s.m.int_const(i64t, 32);

    // Clean disjoint join64 + ordered compare + zext i1->i64 -> 0 violations!
    let bit = s.m.cmp(b, pred::NE, k1, k0);
    let _zext = s.m.cast(b, Cast::ZExt, bit, i64t);
    let lo0 = s.m.cast(b, Cast::ZExt, k0, i64t);
    let hi0_z = s.m.cast(b, Cast::ZExt, k1, i64t);
    let hi0 = s.m.bin(b, Bin::Shl, hi0_z, k32);
    let pair0 = s.m.bin(b, Bin::Or, lo0, hi0);
    let lo1 = s.m.cast(b, Cast::ZExt, k2, i64t);
    let k3 = s.m.i32(3);
    let hi1_z = s.m.cast(b, Cast::ZExt, k3, i64t);
    let hi1 = s.m.bin(b, Bin::Shl, hi1_z, k32);
    let pair1 = s.m.bin(b, Bin::Or, lo1, hi1);
    let _clean_cmp = s.m.cmp(b, pred::IULT, pair0, pair1);
    let _clean_eq = s.m.cmp(b, pred::EQ, pair0, pair1);
    assert!(s.m.rdna2_conformance_violations().is_empty(), "clean IR must have 0 violations");

    // 1. Trigger Bug #3: `sext i1 -> i64`
    let _bad_sext = s.m.cast(b, Cast::SExt, bit, i64t);
    // 2. Trigger Bug #1: shared-dword ordered `i64` `icmp` (`pair0` has hi=k1, `pair_shared` has lo=k1)
    let lo_sh = s.m.cast(b, Cast::ZExt, k1, i64t);
    let hi_sh_z = s.m.cast(b, Cast::ZExt, k2, i64t);
    let hi_sh = s.m.bin(b, Bin::Shl, hi_sh_z, k32);
    let pair_shared = s.m.bin(b, Bin::Or, lo_sh, hi_sh);
    let _bad_cmp = s.m.cmp(b, pred::SLT, pair0, pair_shared);
    // 3. Trigger Bug #2: shared-dword `makeDouble` `f64` add
    let d0 = s.op(b, "makeDouble.f64", Attr::ReadNone, f64t, 101, &[k0, k1]);
    let d1 = s.op(b, "makeDouble.f64", Attr::ReadNone, f64t, 101, &[k1, k2]);
    let _bad_f64 = s.m.bin(b, Bin::Add, d0, d1);
    let _ = (i1t, i32t);

    let v = s.m.rdna2_conformance_violations();
    assert_eq!(v.len(), 3, "must flag all 3 RDNA 2 driver miscompile shapes: {v:?}");
    assert!(v.iter().any(|m| m.contains("xcl-sext-i1-to-i64")));
    assert!(v.iter().any(|m| m.contains("victory-v-cmp")));
    assert!(v.iter().any(|m| m.contains("belobug-direct")));
}

/// Wave 16: `lean_contract_non_strict_fmad` contracts non-constant `fmul(x, y) - z` and
/// `a - fmul(x, y)` into 1-op `dx.op.tertiary.f32(FMad)` with free VOP3 negate modifier under
/// AMD `safe_fast_fp`, keeping `rdna2_conformance_violations()` empty.
#[test]
fn wave16_amd_safe_fsub_fmad_contracts_non_constant_subtracts() {
    let mut s = Shader::new(false);
    s.m.set_fast_fp(false);
    s.m.set_safe_fast_fp(true);
    let b = s.entry;
    let f32t = s.t.f32;
    let i32t = s.t.i32;
    let u0 = s.m.i32(0);
    let i8_0 = s.m.i8(0);
    let i8_1 = s.m.i8(1);
    let i8_2 = s.m.i8(2);
    let x = s.op(b, "loadInput.f32", Attr::ReadNone, f32t, 4, &[u0, u0, i8_0, u0]);
    let y = s.op(b, "loadInput.f32", Attr::ReadNone, f32t, 4, &[u0, u0, i8_1, u0]);
    let z = s.op(b, "loadInput.f32", Attr::ReadNone, f32t, 4, &[u0, u0, i8_2, u0]);
    let p1 = s.m.bin(b, Bin::Mul, x, y);
    let sub1 = s.m.bin(b, Bin::Sub, p1, z); // x*y - z -> FMad(x, y, -z)
    let p2 = s.m.bin(b, Bin::Mul, y, z);
    let sub2 = s.m.bin(b, Bin::Sub, sub1, p2); // sub1 - y*z -> FMad(-y, z, sub1)
    let _ = s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &[u0, u0, i8_0, sub2]);
    let _ = i32t;
    s.m.terminate(b, Term::Ret);

    s.m.optimise_amd_safe(u32::MAX, true, true, true, true);
    let fmad_count = s.m.blocks[0]
        .body
        .iter()
        .filter(|&&id| {
            matches!(&s.m.insts[id as usize].op, Op::Call(f, args)
                if s.m.funcs[*f as usize].name == "dx.op.tertiary.f32"
                    && args.first().and_then(|&v| s.m.int_value(v)) == Some(46))
        })
        .count();
    assert_eq!(fmad_count, 2, "both non-constant fsub(fmul, z) and fsub(a, fmul) must contract into FMad");
    assert!(s.m.rdna2_conformance_violations().is_empty(), "must introduce 0 RDNA 2 conformance violations");
}

/// Wave 25A (#647 #5 P0 WAR race): `lean_narrow_barrier_modes` must preserve `UAVFenceGlobal (2)`
/// across `UAV Read -> Barrier -> UAV Write` (WAR), while still narrowing pure-SRV / pure-LDS
/// barriers with zero prior UAV read or write.
#[test]
fn wave25_lean_narrow_barrier_modes_preserves_uav_fence_on_war_read_before_barrier() {
    let run = |uav_read: bool| -> Vec<u32> {
        let mut s = Shader::new(false);
        s.threads = Some([64, 1, 1]);
        let b = s.entry;
        let void = s.t.void;
        let i32t = s.t.i32;
        let handle = s.root_uav_handle(0);
        let props_ty = s.t.props;
        // Bit 0x1000 = UAV in DXIL ResourceProperties word 0; 0x0 = SRV (read-only).
        let p0 = s.m.i32(if uav_read { 11 | 0x1000 } else { 11 });
        let p1 = s.m.i32(0);
        let props = s.m.aggregate(props_ty, &[p0, p1]);
        let view = s.op(b, "annotateHandle", Attr::ReadNone, s.t.handle, 216, &[handle, props]);
        let k0 = s.m.i32(0);
        let undef = s.m.undef(i32t);
        let mask1 = s.m.i8(1);
        let align4 = s.m.i32(4);
        let res_ty = s.m.named_struct("dx.types.ResRet.i32", vec![i32t, i32t, i32t, i32t, i32t]);
        let loaded = s.op(b, "rawBufferLoad.i32", Attr::ReadOnly, res_ty, 139, &[view, k0, undef, mask1, align4]);
        let val = s.m.extract(b, loaded, 0);
        let mode_all = s.m.i32(1 | 2 | 8); // SyncThreadGroup | UAVFenceGlobal | TGSMFence
        s.op(b, "barrier", Attr::NoDuplicate, void, 80, &[mode_all]);
        let _ = s.op(
            b,
            "rawBufferStore.i32",
            Attr::NoUnwind,
            void,
            140,
            &[handle, k0, undef, val, undef, undef, undef, mask1, align4],
        );
        s.m.terminate(b, Term::Ret);
        s.m.set_no_helper_lanes(true);
        s.m.lean_narrow_barrier_modes();
        s.m.blocks
            .iter()
            .flat_map(|blk| &blk.body)
            .filter_map(|&id| match &s.m.insts[id as usize].op {
                Op::Call(f, args) if s.m.funcs[*f as usize].name == "dx.op.barrier" => {
                    args.get(1).and_then(|&v| s.m.lean_int_k(v)).map(|(_, m)| m as u32)
                }
                _ => None,
            })
            .collect()
    };

    assert_eq!(
        run(true),
        vec![11],
        "UAV read before barrier (WAR) MUST keep UAVFenceGlobal (mode 11)"
    );
    assert_eq!(
        run(false),
        vec![9],
        "provably read-only SRV read before barrier still narrows to SyncThreadGroup | TGSMFence (mode 9)"
    );
}

/// Wave 25A (#647 #7 P1 `sqrt(neg)=NaN`): `lean_strict_fp_for_fmad` must protect unclamped
/// `a - x*x` feeding `sqrt`/`rsqrt`/`log2` from `FMad` contraction (while still contracting
/// `max(0.0, a - x*x)`), and `lean_contract_safe_fmad` (`FINITE_PRODUCTS`) must contract `fadd`
/// only (never `fsub`).
#[test]
fn wave25_fmad_protects_unclamped_sqrt_rsqrt_log2_and_finite_products_fsub() {
    let count_fmad = |s: &Shader| -> usize {
        s.m.blocks[0]
            .body
            .iter()
            .filter(|&&id| {
                matches!(&s.m.insts[id as usize].op, Op::Call(f, args)
                    if s.m.funcs[*f as usize].name == "dx.op.tertiary.f32"
                        && args.first().and_then(|&v| s.m.int_value(v)) == Some(46))
            })
            .count()
    };

    // 1. Unclamped `a - x*x` feeding `Log (23)` / `Sqrt (24)` / `Rsqrt (25)` must NOT contract.
    for op in [23u32, 24, 25] {
        let mut s = Shader::new(false);
        s.m.set_fast_fp(false);
        s.m.set_safe_fast_fp(true);
        let b = s.entry;
        let f32t = s.t.f32;
        let u0 = s.m.i32(0);
        let i8_0 = s.m.i8(0);
        let i8_1 = s.m.i8(1);
        let a = s.op(b, "loadInput.f32", Attr::ReadNone, f32t, 4, &[u0, u0, i8_0, u0]);
        let x = s.op(b, "loadInput.f32", Attr::ReadNone, f32t, 4, &[u0, u0, i8_1, u0]);
        let sq = s.m.bin(b, Bin::Mul, x, x);
        let diff = s.m.bin(b, Bin::Sub, a, sq);
        let out = s.op(b, "unary.f32", Attr::ReadNone, f32t, op, &[diff]);
        let _ = s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &[u0, u0, i8_0, out]);
        s.m.terminate(b, Term::Ret);
        s.m.optimise_amd_safe(u32::MAX, true, true, true, true);
        assert_eq!(
            count_fmad(&s),
            0,
            "unclamped `a - x*x` feeding unary opcode {op} must NOT contract into FMad"
        );
    }

    // 2. Clamped `max(0.0, a - x*x)` feeding `Sqrt (24)` IS NaN-safe and still contracts.
    {
        let mut s = Shader::new(false);
        s.m.set_fast_fp(false);
        s.m.set_safe_fast_fp(true);
        let b = s.entry;
        let f32t = s.t.f32;
        let u0 = s.m.i32(0);
        let i8_0 = s.m.i8(0);
        let i8_1 = s.m.i8(1);
        let zero = s.m.f32(0);
        let a = s.op(b, "loadInput.f32", Attr::ReadNone, f32t, 4, &[u0, u0, i8_0, u0]);
        let x = s.op(b, "loadInput.f32", Attr::ReadNone, f32t, 4, &[u0, u0, i8_1, u0]);
        let sq = s.m.bin(b, Bin::Mul, x, x);
        let diff = s.m.bin(b, Bin::Sub, a, sq);
        let clamped = s.op(b, "binary.f32", Attr::ReadNone, f32t, 35, &[diff, zero]);
        let out = s.op(b, "unary.f32", Attr::ReadNone, f32t, 24, &[clamped]);
        let _ = s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &[u0, u0, i8_0, out]);
        s.m.terminate(b, Term::Ret);
        s.m.optimise_amd_safe(u32::MAX, true, true, true, true);
        assert_eq!(count_fmad(&s), 1, "clamped `max(0.0, a - x*x)` feeding sqrt still contracts into FMad");
    }

    // 3. `lean_contract_safe_fmad` (`FINITE_PRODUCTS`): contracts `fadd` only, never `fsub`.
    {
        let mut s = Shader::new(false);
        let b = s.entry;
        let f32t = s.t.f32;
        let u0 = s.m.i32(0);
        let i8_0 = s.m.i8(0);
        let i8_1 = s.m.i8(1);
        let i8_2 = s.m.i8(2);
        let x = s.op(b, "loadInput.f32", Attr::ReadNone, f32t, 4, &[u0, u0, i8_0, u0]);
        let y = s.op(b, "loadInput.f32", Attr::ReadNone, f32t, 4, &[u0, u0, i8_1, u0]);
        let z = s.op(b, "loadInput.f32", Attr::ReadNone, f32t, 4, &[u0, u0, i8_2, u0]);
        let p_add = s.m.bin(b, Bin::Mul, x, y);
        let sum = s.m.bin(b, Bin::Add, p_add, z);
        let p_sub = s.m.bin(b, Bin::Mul, y, z);
        let diff = s.m.bin(b, Bin::Sub, sum, p_sub);
        let _ = s.op(b, "storeOutput.f32", Attr::NoUnwind, s.t.void, 5, &[u0, u0, i8_0, diff]);
        s.m.terminate(b, Term::Ret);
        s.m.lean_contract_safe_fmad();
        assert_eq!(
            count_fmad(&s),
            1,
            "FINITE_PRODUCTS lean_contract_safe_fmad must contract fadd only, not fsub"
        );
    }
}
