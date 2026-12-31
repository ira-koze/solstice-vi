use super::*;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Frames of `each` pictures that the card is through with every `every` ms, seen by one who asks at each time it is told and every tenth of a ms else.
fn shown(each: u32, made: &[Duration]) -> Vec<(u64, One, f64)> {
    let start = Instant::now();
    let mut pace = Pace::default();
    let (mut all, mut planned) = (Vec::new(), 0);
    for tick in 0..20_000u32 {
        let now = start + Duration::from_micros(100) * tick;
        // (The engine hands a frame over two before the card has made it.)
        while planned < made.len() && (planned < 2 || start + made[planned - 2] <= now) {
            pace.plan(planned as u64, each, planned as u64 + 1);
            planned += 1;
        }
        let done = made.iter().filter(|&&at| start + at <= now).count() as u64;
        loop {
            let ahead = pace.ahead();
            let Next::Show(of, one) = pace.next(done, now) else { break };
            // (Later ones of the same frame, if some were late.)
            assert!(ahead.is_some_and(|(frame, first)| frame == of && (first == one || first != One::Real)), "{ahead:?}: {of} {one:?}");
            all.push((of, one, (now - start).as_secs_f64() * 1000.0));
        }
    }
    assert!(matches!(pace.next(u64::MAX, start + ms(5000)), Next::Nothing));
    all
}

#[test]
fn a_frame_s_pictures_come_at_even_steps_and_its_own_last() {
    for each in 0..=3 {
        let all = shown(each, &(1..=30).map(|n| ms(24 * n)).collect::<Vec<_>>());
        let want: Vec<_> = (0..30).flat_map(|n| (0..each).map(move |k| (n, One::Generated(k as usize))).chain([(n, One::Real)])).collect();
        let late: Vec<_> = all.iter().skip(8).map(|&(of, one, _)| (of, one)).collect();
        assert_eq!(late, want[want.len() - late.len()..], "{each}");
        let step = 24.0 / f64::from(each + 1);
        // (The first frames are before anybody knows how long one takes.)
        let far = all.windows(2).skip(8).map(|w| (w[1].2 - w[0].2 - step).abs()).fold(0.0, f64::max);
        assert!(far < 0.5, "{each}: {far}");
    }
}

#[test]
fn frames_that_come_unevenly_are_shown_more_evenly_and_never_out_of_turn() {
    // Three milliseconds early and late in turn.
    let made: Vec<_> = (1..=40u64).map(|n| ms(26 * n + if n % 2 == 0 { 3 } else { 0 })).collect();
    let all = shown(2, &made);
    assert!(all.is_sorted_by_key(|a| (a.0, a.1 == One::Real)));
    assert_eq!(all.iter().filter(|a| a.1 == One::Real).count(), 40, "each of the engine's own");
    let gaps: Vec<_> = all.windows(2).skip(12).map(|w| w[1].2 - w[0].2).collect();
    assert!(gaps.iter().all(|&gap| gap > 26.0 / 6.0), "{gaps:?}");
}

#[test]
fn late_pictures_are_left_out_but_never_the_engine_s_own() {
    let start = Instant::now();
    let mut pace = Pace::default();
    // The card takes 24 ms a frame.
    for n in 1..=10 {
        pace.plan(n, 0, n);
        assert_eq!(pace.next(n, start + ms(24 * n)), Next::Show(n, One::Real));
    }
    let now = start + ms(264);
    pace.plan(11, 3, 11);
    assert_eq!(pace.next(10, now), Next::Card);
    assert_eq!(pace.ahead(), Some((11, One::Generated(0))));
    assert_eq!(pace.next(11, now), Next::Show(11, One::Generated(0)));
    assert_eq!(pace.ahead(), Some((11, One::Generated(1))));
    assert_eq!(pace.next(11, now + ms(5)), Next::At(now + ms(6)));
    assert_eq!(pace.next(11, now + ms(13)), Next::Show(11, One::Generated(2)));
    // The next one is there and waits: no more of this one's.
    pace.plan(12, 3, 12);
    assert_eq!(pace.next(12, now + ms(14)), Next::At(now + ms(18)));
    assert_eq!(pace.next(12, now + ms(22)), Next::Show(11, One::Real));
}

#[test]
fn too_many_frames_that_wait_leave_the_oldest_out_and_the_last_is_shown_when_it_is_over() {
    let mut pace = Pace::default();
    (1..=5).for_each(|n| pace.plan(n, 1, n));
    assert_eq!((pace.waiting().copied().collect::<Vec<_>>(), pace.makes()), (vec![3, 4, 5], true));
    assert_eq!((pace.over(), pace.over()), (Some(5), None));
    assert!(matches!(pace.next(9, Instant::now()), Next::Nothing));
}

#[test]
fn what_is_asked_for_is_what_the_card_offers_at_the_most() {
    let none = |why: &str| Err::<u32, _>(why.to_owned());
    assert_eq!(allowed(3, Generator::Dlss, 1, &[Ok(1), Ok(1)]), Ok(1));
    assert_eq!(allowed(2, Generator::Dlss, 0, &[Ok(3), none("no library")]), Ok(2));
    assert_eq!(allowed(3, Generator::Fsr, 2, &[Ok(3), Ok(1)]), Ok(1));
    let neither = [none("an old card"), none("no library")];
    assert_eq!(allowed(0, Generator::Dlss, 1, &neither), Ok(0));
    assert_eq!(allowed(1, Generator::Dlss, 1, &neither), none("DLSS: an old card"));
    assert_eq!(allowed(1, Generator::Fsr, 2, &neither), none("FSR: no library"));
    assert_eq!(allowed(1, Generator::Dlss, 0, &neither), none("DLSS: an old card; FSR: no library"));
    assert!(allowed(1, Generator::Later("XeSS"), 3, &[Ok(3), Ok(1)]).is_err());
}

#[test]
fn whoever_can_does_it_unless_one_is_named() {
    let who = |number| [[true, true], [true, false], [false, true], [false, false]].map(|can| chosen(number, can));
    use Generator::{Dlss, Fsr};
    assert_eq!(who(0), [Dlss, Dlss, Fsr, Dlss]);
    assert_eq!((who(1), who(2)), ([Dlss; 4], [Fsr; 4]));
    assert_eq!(who(3), [Generator::Later("XeSS"); 4]);
}

#[test]
fn the_menu_says_what_is_made_or_why_not() {
    let said = |asked, who, wanted, refused| told(&(asked, who, wanted), refused);
    assert_eq!(said(0, Generator::Fsr, Ok(0), false), "Frame generation is off");
    assert_eq!(said(1, Generator::Fsr, Ok(1), false), "Frame generation: 2x by FSR");
    assert_eq!(said(3, Generator::Fsr, Ok(1), false), "Frame generation: 2x by FSR, the most it makes here");
    assert_eq!(said(1, Generator::Dlss, Ok(0), false), "Frame generation rests while a cutscene plays");
    assert!(said(1, Generator::Fsr, Ok(1), true).starts_with("No frame generation: FSR refuses"));
    assert_eq!(said(1, Generator::Fsr, Err("FSR: no library".into()), true), "No frame generation: FSR: no library");
}

const SAID: Said =
    Said { render: [64, 32], vectors_size: [64, 32], vectors_scale: [1.0; 2], jitter: [0.0; 2], reset: false, planes: [900.0, 0.2], fov: 1.0, inverted: true, vectors_jittered: false };

#[test]
fn inputs_reach_the_present_after_their_list_and_keep_a_reset() {
    let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
    let one = || texture(&gpu.device, &plain([64, 32], DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE)).unwrap();
    let copies = Arc::new(Copies { depth: one(), vectors: one(), of: [(64, 32, 34); 2] });
    let inputs = |x: f32, reset| Inputs { copies: copies.clone(), said: Said { reset, jitter: [x, 0.0], ..SAID }, view: None, consumed: Default::default() };
    let extra = |frame_ms, infinite| Extra { frame_ms, infinite, max_render: [0, 0] };
    let mut way = Way { pending: Vec::new(), ran: None };
    let x = |i: &Option<(Inputs, Extra)>| i.as_ref().map(|(i, e)| (i.said.jitter[0], i.said.reset, e.frame_ms, e.infinite));
    way.recorded(10, inputs(1.0, true), extra(16.5, true));
    way.recorded(11, inputs(2.0, false), extra(20.0, false));
    way.ran(9);
    assert_eq!(x(&way.ran), None, "another list");
    way.ran(10);
    assert_eq!(x(&way.ran), Some((1.0, true, 16.5, true)));
    way.ran(11);
    assert_eq!(x(&way.ran.take()), Some((2.0, true, 20.0, false)), "nobody showed the first");
    // Even when the dropped unshown frame had `reset == false`, overwriting it MUST force `reset == true`
    // because the new frame's 1-frame MVs span `N -> N+1`, not `N-1 -> N+1`!
    way.recorded(12, inputs(3.0, false), extra(16.6, false));
    way.recorded(13, inputs(4.0, false), extra(16.6, false));
    way.ran(12);
    assert_eq!(x(&way.ran), Some((3.0, false, 16.6, false)));
    way.ran(13);
    assert_eq!(x(&way.ran.take()), Some((4.0, true, 16.6, false)), "dropped non-reset frame must force FG reset");
    way.ran(11);
    assert_eq!(x(&way.ran), None);
    (0..50).for_each(|n| way.recorded(n, inputs(0.0, false), Extra::default()));
    assert_eq!(way.pending.len(), 8);
}

#[test]
fn hard_camera_cut_catches_teleports_lookback_and_roll_flips_without_normal_pan_false_positives() {
    let fov = 60f32.to_radians();
    let view = |at, yaw_deg: f32| View::of(&camera_at(at, yaw_deg.to_radians()), [900.0, 0.2], fov, true).unwrap();
    let base = view([0.0, 1.6, 0.0], 0.0);
    // Normal fast driving + brisk 20 deg/frame pan: never a hard cut.
    assert!(!hard_camera_cut(&base, &view([0.0, 1.6, -5.0], 20.0)));
    // Teleport > 25 m: cut!
    assert!(hard_camera_cut(&base, &view([30.0, 1.6, 0.0], 0.0)));
    // Look-behind 180 deg flip & 90 deg instant camera switch at identical FOV: cut!
    assert!(hard_camera_cut(&base, &view([0.0, 1.6, 0.0], 180.0)));
    assert!(hard_camera_cut(&base, &view([0.0, 1.6, 0.0], 90.0)));
    // Roll flip (up vector negated): cut!
    let mut rolled = base;
    rolled.to_world[1] = rolled.to_world[1].map(|v| -v);
    assert!(hard_camera_cut(&base, &rolled));
}

#[test]
fn copy_ring_allocates_four_distinct_slots_rotates_fifo_and_retires_on_resize() {
    let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
    let mk = |of: [(u64, u32, i32); 2]| -> Result<Copies, String> {
        let one = || texture(&gpu.device, &plain([of[0].0 as u32, of[0].1], DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE));
        Ok(Copies { depth: one()?, vectors: one()?, of })
    };
    let mut ring = CopyRing::new();
    let mut left = Vec::new();
    let small = [(64, 32, 34); 2];
    let mut created = 0usize;
    let mut first_four = Vec::new();
    for i in 0..COPIES_RING {
        let (slot, first) = ring
            .acquire(small, &mut left, || {
                created += 1;
                mk(small)
            })
            .unwrap();
        assert_eq!(first, i == 0);
        first_four.push(slot);
    }
    assert_eq!(created, COPIES_RING);
    assert!(left.is_empty());
    // Every slot in the ring is a distinct allocation so Frame N+1..N+3 never overwrite Frame N.
    for i in 0..COPIES_RING {
        for j in (i + 1)..COPIES_RING {
            assert!(!Arc::ptr_eq(&first_four[i], &first_four[j]), "slots {i} and {j} must be distinct");
        }
    }
    // Subsequent acquires rotate strictly FIFO (oldest slot first) without new allocations.
    for round in 0..(COPIES_RING * 2) {
        let (slot, first) = ring
            .acquire(small, &mut left, || {
                created += 1;
                mk(small)
            })
            .unwrap();
        assert!(!first);
        assert!(Arc::ptr_eq(&slot, &first_four[round % COPIES_RING]));
    }
    assert_eq!(created, COPIES_RING);
    // Resolution/format change retires all 4 old slots cleanly to `left` and logs `first == true` again.
    let large = [(128, 64, 34); 2];
    let (resized, first) = ring.acquire(large, &mut left, || mk(large)).unwrap();
    assert!(first);
    assert_eq!(left.len(), COPIES_RING);
    assert!(first_four.iter().all(|old| !Arc::ptr_eq(old, &resized)));
    ring.retire(&mut left);
    assert_eq!(left.len(), COPIES_RING + 1);
}

fn camera_at(at: [f32; 3], yaw: f32) -> Camera {
    let (s, c) = yaw.sin_cos();
    Camera { matrix: [[c, 0.0, -s, 0.0], [0.0, 1.0, 0.0, 0.0], [s, 0.0, c, 0.0], [at[0], at[1], at[2], 1.0]], near: 0.2, far: 900.0, degrees: 60.0, aspect: 1.5 }
}

/// For whoever turns a picture.
pub(in super::super) const SAID_SMALL: Said = Said { render: [640, 360], vectors_size: [640, 360], ..SAID };

/// For whoever tries the window with it.
pub(in super::super) const SAID_LARGE: Said = Said { render: [1280, 720], vectors_size: [1280, 720], ..SAID };

pub(in super::super) fn view_with(at: [f32; 3], near: f32, far: f32, degrees: f32, aspect: f32) -> View {
    View::of(&Camera { near, far, degrees, aspect, ..camera_at(at, 0.0) }, [far, near], degrees.to_radians(), true).unwrap()
}

pub(in super::super) fn view_at(x: f32) -> View {
    View::of(&camera_at([x, 0.0, 0.0], 0.0), [900.0, 0.2], 60f32.to_radians(), true).unwrap()
}

#[test]
fn a_point_is_where_the_other_camera_sees_it() {
    let fov = 60f32.to_radians();
    let view = |at, yaw| View::of(&camera_at(at, yaw), [900.0, 0.2], fov, true).unwrap();
    let (a, b) = (view([10.0, 2.0, 5.0], 0.1), view([10.5, 2.0, 4.0], 0.15));
    let through = |p: [f64; 4], m: &M4| -> [f64; 4] { std::array::from_fn(|j| (0..4).map(|i| p[i] * m[i][j]).sum()) };
    let flat = |p: [f64; 4]| [p[0] / p[3], p[1] / p[3], p[2] / p[3]];
    let sees = |v: &View, p| flat(through(through(p, &v.from_world), &v.to_clip));
    let point = [12.0, 3.0, -20.0, 1.0];
    let (from, want) = (sees(&a, point), sees(&b, point));
    assert!(from[2] > 0.0 && from[2] < 1.0);
    let got = flat(through([from[0], from[1], from[2], 1.0], &a.to(&b)));
    assert!(got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-5), "{got:?} {want:?}");
    // Not the upscaler's camera, or none at all.
    assert!(View::of(&camera_at([0.0; 3], 0.0), [900.0, 0.1], fov, true).is_none());
    assert!(View::of(&camera_at([0.0; 3], 0.0), [900.0, 0.2], fov * 1.1, true).is_none());
    assert!(View::of(&camera_at([f32::NAN; 3], 0.0), [900.0, 0.2], fov, true).is_none());
    // Inverted infinite far plane (`f32::MAX` or `DEPTH_INFINITE`) builds a valid finite clip/inverse transform.
    let inf_a = View::of_with(&camera_at([10.0, 2.0, 5.0], 0.1), [f32::MAX, 0.2], fov, true, true).unwrap();
    let inf_b = View::of_with(&camera_at([10.5, 2.0, 4.0], 0.15), [f32::INFINITY, 0.2], fov, true, false).unwrap();
    let (inf_from, inf_want) = (sees(&inf_a, point), sees(&inf_b, point));
    assert!(inf_from[2] > 0.0 && inf_from[2] < 1.0);
    let inf_got = flat(through([inf_from[0], inf_from[1], inf_from[2], 1.0], &inf_a.to(&inf_b)));
    assert!(inf_got.iter().zip(inf_want).all(|(g, w)| (g - w).abs() < 1e-5), "{inf_got:?} {inf_want:?}");
    // Non-inverted infinite far plane is rejected (depth cannot map `[near, inf)` linearly).
    assert!(View::of_with(&camera_at([0.0; 3], 0.0), [f32::MAX, 0.2], fov, false, true).is_none());
}

#[test]
fn pace_damps_isolated_hitch_recovers_fast_and_ignores_zero_gap_batches() {
    let start = Instant::now();
    let mut pace = Pace::default();
    // Establish steady 16 ms (60 FPS) cadence.
    let mut t = start;
    for n in 1..=8u64 {
        t += ms(16);
        pace.plan(n, 0, n);
        assert_eq!(pace.pending_fence(), Some(n));
        assert_eq!(pace.next(n, t), Next::Show(n, One::Real));
        assert_eq!(pace.pending_fence(), None);
    }
    assert_eq!(pace.every, ms(16));

    // Two frames observed ready in the same poll (0 ms gap) must not drag `every` down toward 4 ms.
    pace.plan(9, 0, 9);
    pace.plan(10, 0, 10);
    t += ms(16);
    assert_eq!(pace.next(10, t), Next::Show(9, One::Real));
    // Frame 10 is smoothed half a step ahead (t + 8 ms) rather than clumping at 0 ms, while `every` stays 16 ms.
    assert_eq!(pace.next(10, t), Next::At(t + ms(8)));
    assert_eq!(pace.every, ms(16));
    assert_eq!(pace.next(10, t + ms(8)), Next::Show(10, One::Real));
    assert_eq!(pace.every, ms(16));

    // An isolated 120 ms streaming hitch damps upward pull to `MOST_SLOWDOWN` (+4% = 16.64 ms, `VCRR 2608160`), not 42 ms.
    t += ms(120);
    pace.plan(11, 0, 11);
    assert_eq!(pace.next(11, t), Next::Show(11, One::Real));
    assert_eq!(pace.every, Duration::from_micros(16_640));

    // A sustained slowdown (40 ms/frame) still tracks upward smoothly.
    for n in 12..=20u64 {
        t += ms(40);
        pace.plan(n, 0, n);
        assert_eq!(pace.next(n, t), Next::Show(n, One::Real));
    }
    assert!(pace.every >= ms(35), "sustained slowdown should track upward: {:?}", pace.every);

    // Returning to 16 ms recovers within 3 frames (fast downward recovery).
    for n in 21..=23u64 {
        t += ms(16);
        pace.plan(n, 0, n);
        let mut shown = pace.next(n, t);
        if let Next::At(at) = shown {
            shown = pace.next(n, at);
        }
        assert_eq!(shown, Next::Show(n, One::Real));
    }
    assert!(pace.every <= ms(20), "downward recovery should settle quickly: {:?}", pace.every);
}

#[test]
fn vrr_ceiling_floor_and_thirty_calm_frame_recovery_prevent_above_165hz_bursts() {
    // 1. `VCRR 2608160` 30-calm-frame faster equilibrium step-down:
    let start = Instant::now();
    let mut p_calm = Pace::default();
    let mut t = start;
    // Start at 24 ms, then feed 35 calm 21 ms frames (within 0.75..1.0x so normal EWMA would decay slowly).
    for n in 1..=4u64 {
        t += ms(24);
        p_calm.plan(n, 0, n);
        let _ = p_calm.next(n, t);
    }
    for n in 5..=40u64 {
        t += ms(21);
        p_calm.plan(n, 0, n);
        let mut s = p_calm.next(n, t);
        if let Next::At(at) = s {
            s = p_calm.next(n, at);
        }
        assert_eq!(s, Next::Show(n, One::Real));
    }
    assert!(p_calm.calm_streak >= Pace::<u64>::CALM_RECOVERY_FRAMES);
    assert!(p_calm.every <= Duration::from_micros(21_050), "30-calm-frame recovery should settle tightly to 21 ms: {:?}", p_calm.every);

    // 2. 165 Hz FreeSync VRR ceiling guard (`6.172_839 ms` / `162 Hz` floor):
    // Feed fast 10 ms real engine frames at 2x FG (raw step = 5.0 ms = 200 Hz, above 165 Hz VRR!).
    // With `vrr_floor = 1 / 162 s`, no two emitted presents ever land `< 6.17 ms` apart!
    let vrr_floor = Duration::from_secs_f64(1.0 / 162.0);
    let mut p_vrr = Pace::default();
    p_vrr.set_vrr_floor(Some(vrr_floor));
    let mut shown_ms = Vec::new();
    let mut planned = 0u64;
    for tick in 0..4_000u32 {
        let now = start + Duration::from_micros(100) * tick;
        while planned < 25 && now >= start + Duration::from_millis(10 * planned) {
            planned += 1;
            p_vrr.plan(planned, 1, planned);
        }
        let done = ((now - start).as_millis() / 10) as u64;
        while let Next::Show(_, _) = p_vrr.next(done.min(planned), now) {
            shown_ms.push((now - start).as_secs_f64() * 1000.0);
        }
    }
    assert!(shown_ms.len() >= 25);
    for w in shown_ms.windows(2).skip(2) {
        let gap = w[1] - w[0];
        assert!(gap + 0.05 >= vrr_floor.as_secs_f64() * 1000.0, "VRR ceiling violated: gap={gap:.3} ms < 6.173 ms");
    }
}
