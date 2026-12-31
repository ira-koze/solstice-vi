use super::super::rays::own_buffer;
use super::super::testgpu::Gpu;
use super::*;

/// Numbers in a buffer that lists copy from place to place: what is in the last says in which order they ran.
struct Bench {
    gpu: Gpu,
    s: Arc<Submission>,
    places: ID3D12Resource,
}

impl Bench {
    fn new() -> Option<Bench> {
        let gpu = Gpu::get()?;
        let s = Arc::new(Submission::new(&gpu.device, gpu.queue.clone(), Mapper::new(&gpu.device).unwrap()).unwrap());
        let places = own_buffer(&gpu.device, 1024).unwrap();
        Some(Bench { gpu, s, places })
    }

    fn put(&self, numbers: &[u32]) {
        self.gpu.write_buffer(&self.places, 0, &numbers.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>());
    }

    fn has(&self, n: usize) -> Vec<u32> {
        self.gpu.read_buffer(&self.places, 0, 4 * n as u64).chunks(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect()
    }

    /// A closed list that copies the number at `from` to `to`.
    fn copy(&self, compute: bool, from: u64, to: u64) -> Order {
        let o = self.s.open(compute).unwrap();
        let all = [D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
            AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
        }];
        let group = [D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: all.as_ptr() },
        }];
        // SAFETY: a fresh list of ours; a buffer that lives as long as the test. (By way of a third place: a buffer is not copied onto itself.)
        unsafe {
            let between = own_buffer(&self.gpu.device, 256).unwrap();
            o.list.Barrier(&group);
            o.list.CopyBufferRegion(&between, 0, &self.places, 4 * from, 4);
            o.list.Barrier(&group);
            o.list.CopyBufferRegion(&self.places, 4 * to, &between, 0, 4);
            o.list.Barrier(&group);
            o.list.Close().unwrap();
            // (It goes when the process does.)
            std::mem::forget(between);
        }
        Order::Run(o)
    }

    /// Until `f` says so, with what the thread that follows the queues does.
    fn until(&self, what: &str, f: impl Fn() -> bool) {
        let began = Instant::now();
        while !f() {
            assert!(began.elapsed() < Duration::from_secs(5), "{what}");
            self.s.land();
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    fn quiet(&self) {
        let said = self.gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
}

#[test]
fn lists_the_card_is_through_with_are_begun_anew_ahead() {
    let Some(b) = Bench::new() else { return };
    b.put(&[5, 0, 0]);
    let done = Arc::new(Word::default());
    let pairs = |what: &[Mutex<Vec<usize>>; 2]| what.each_ref().map(|p| lock(p).len());
    // Two for graphics and one for dispatches, one after the other.
    let round = |value: u64| {
        b.s.go(0, vec![b.copy(false, 0, 1), b.copy(false, 1, 2)]);
        b.s.signal(0, &done, value);
        b.until("the batch", || done.now() == value);
        b.s.go(1, vec![b.copy(true, 2, 0)]);
        b.s.signal(1, &done, value + 1);
        b.until("the dispatches' batch", || done.now() == value + 1);
    };
    round(1);
    assert_eq!((pairs(&b.s.free), pairs(&b.s.ready)), ([2, 1], [0, 0]));
    // Nobody made them ready: whoever wants one begins it.
    round(3);
    assert_eq!((lock(&b.s.pairs).len(), b.s.counts.unready.load(Relaxed)), (3, 3));
    // The thread that does it, from now on (it ends with the process).
    let s = b.s.clone();
    std::thread::spawn(move || s.make_ready());
    b.until("they are ready", || pairs(&b.s.ready) == [2, 1]);
    round(5);
    b.until("they are ready again", || pairs(&b.s.ready) == [2, 1] && pairs(&b.s.free) == [0, 0]);
    round(7);
    assert_eq!((lock(&b.s.pairs).len(), b.s.counts.unready.load(Relaxed)), (3, 3), "none was made, none begun by who wanted it");
    assert_eq!(b.has(3), [5; 3]);
    b.quiet();
}

#[test]
fn queues_wait_for_each_others_words_whichever_comes_first() {
    let Some(b) = Bench::new() else { return };
    let words = [AtomicU64::new(0), AtomicU64::new(0)];
    let at = [words[0].as_ptr() as u64, words[1].as_ptr() as u64];
    b.put(&[7, 0, 0, 0]);
    // The one that waits is given to its queue first; and the third for a word of the second's.
    b.s.go(2, vec![Order::Wait { address: at[1], value: 3 }, b.copy(true, 2, 3)]);
    b.s.sent(2);
    b.s.go(1, vec![Order::Wait { address: at[0], value: 3 }, b.copy(true, 1, 2), Order::Write { address: at[1], value: 3 }]);
    b.s.sent(1);
    // (Their batches end before what they wait for is given to anybody.)
    let done: [Arc<Word>; 3] = Default::default();
    b.s.signal(1, &done[1], 12);
    b.s.signal(2, &done[2], 13);
    std::thread::sleep(Duration::from_millis(20));
    b.s.land();
    assert_eq!(words[1].load(Relaxed), 0, "it ran before what it waits for");
    assert!(done.iter().all(|d| d.now() == 0), "a batch is through that has not begun");
    b.s.go(0, vec![b.copy(false, 0, 1), Order::Write { address: at[0], value: 3 }, Order::Note { address: at[0] + 4, value: 9 }]);
    b.s.signal(0, &done[0], 11);
    b.until("the queues are not through", || done.iter().map(|d| d.now()).eq([11, 12, 13]));
    assert_eq!(b.has(4), [7; 4]);
    assert_eq!(words.each_ref().map(|w| w.load(Relaxed)), [3 | 9 << 32, 3], "what the processor finds in memory");
    // (Two were waited for before anybody was seen to write them; nothing is left of that.)
    let s = &b.s.signals;
    assert_eq!([&s.waits, &s.writes, &s.strange, &s.fell, &s.gone].map(|c| c.load(Relaxed)), [2, 2, 2, 0, 0]);
    b.until("words are late for ever", || !s.any_late());
    // Everything of a batch goes out in as few calls as its waits and writes allow.
    let before = b.s.counts.calls[0].load(Relaxed);
    b.s.go(0, vec![b.copy(false, 0, 1), b.copy(false, 1, 2)]);
    b.s.go(0, vec![b.copy(false, 2, 3), Order::Write { address: at[0], value: 4 }, b.copy(false, 0, 1)]);
    b.s.sent(0);
    assert_eq!(b.s.counts.calls[0].load(Relaxed), before + 2);
    b.s.signal(0, &done[0], 12);
    b.until("the second batch", || done[0].now() == 12);
    assert_eq!(words[0].load(Relaxed), 4 , "the whole word is written");
    b.quiet();
}

#[test]
fn a_queue_waits_for_what_the_processor_writes() {
    for which in [0, 3] {
        for_the_processor(which);
    }
}

fn for_the_processor(which: usize) {
    let Some(b) = Bench::new() else { return };
    let words = [AtomicU64::new(0), AtomicU64::new(0)];
    let at = words.each_ref().map(|w| w.as_ptr() as u64);
    b.put(&[5, 0]);
    let done: Arc<Word> = Arc::default();
    let waits = |address: u64, value| {
        b.s.go(which, vec![Order::Wait { address, value }, b.copy(which != 0, 0, 1)]);
        b.s.signal(which, &done, value);
        std::thread::sleep(Duration::from_millis(20));
        b.s.land();
        assert_ne!(done.now(), value, "it did not wait");
    };
    // We are told of the first word.
    waits(at[0], 1);
    words[0].store(1, Release);
    b.s.told(at[0], 1);
    b.until("the word was told", || done.now() == 1);
    waits(at[0], 2);
    b.s.told(at[0], 2);
    b.until("the word was told again", || done.now() == 2);
    // Of the second nobody says anything: it is looked at.
    waits(at[1], 3);
    assert!(b.s.signals.any_late());
    words[1].store(4, Release);
    b.until("the word was looked at", || done.now() == 3);
    assert_eq!(b.has(2), [5, 5]);
    // One that was reached long ago holds nobody up.
    b.s.go(which, vec![Order::Wait { address: at[1], value: 4 }, b.copy(which != 0, 0, 1)]);
    b.s.signal(which, &done, 4);
    b.until("a word that was there", || done.now() == 4);
    b.quiet();
}

/// The engine's words lie in a heap of more than a gigabyte. (Asked what is at such an address, Windows walks to the heap's end: a frame took
/// 110 ms instead of 20, two for every word.)
#[test]
fn a_word_in_a_large_heap_is_looked_at_in_no_time() {
    use windows::Win32::System::Memory::*;
    const BYTES: usize = 256 << 20;
    let Some(b) = Bench::new() else { return };
    // SAFETY: memory of our own, given back below; a word in it.
    let word = unsafe {
        let heap = VirtualAlloc(None, BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        assert!(!heap.is_null());
        for page in (0..BYTES).step_by(4096) {
            heap.cast::<u8>().add(page).write(1);
        }
        heap.cast::<u64>().write(0);
        AtomicU64::from_ptr(heap.cast())
    };
    let done: Arc<Word> = Arc::default();
    b.put(&[4, 0]);
    // For one that waits, and for one that the card wrote.
    b.s.go(0, vec![Order::Wait { address: word.as_ptr() as u64, value: 1 }, b.copy(false, 0, 1)]);
    b.s.signal(0, &done, 1);
    let best = |f: &dyn Fn()| {
        let took = |_| {
            let began = Instant::now();
            f();
            began.elapsed()
        };
        (0..20).map(took).min().unwrap()
    };
    let looks = best(&|| _ = b.s.land());
    assert!(looks < Duration::from_micros(150), "{looks:?} for a look at a word");
    word.store(1, Release);
    b.until("the word was looked at", || done.now() == 1);
    b.s.go(0, vec![Order::Write { address: word.as_ptr() as u64, value: 2 }]);
    b.s.signal(0, &done, 2);
    b.until("a batch that writes", || done.now() == 2);
    assert_eq!(word.load(Relaxed), 2);
    b.quiet();
    // SAFETY: nobody looks there any more.
    unsafe { VirtualFree(word.as_ptr().cast(), 0, MEM_RELEASE).unwrap() };
}

#[test]
fn lists_are_used_again_when_their_batch_is_through() {
    let Some(b) = Bench::new() else { return };
    let done: Arc<Word> = Arc::default();
    b.put(&[1, 2, 3]);
    for round in 1..=4 {
        b.s.go(0, (0..3).map(|_| b.copy(false, 0, 1)).collect());
        b.s.signal(0, &done, round);
        b.until("a round", || done.now() == round);
    }
    assert_eq!(lock(&b.s.pairs).len(), 3, "the lists of the first round do for all");
    // A list for dispatches does not go to the queue for graphics; one that is not to run is free again at once.
    b.s.go(0, vec![b.copy(true, 0, 1)]);
    b.s.forgotten(vec![b.copy(false, 0, 1), Order::Write { address: 0, value: 1 }]);
    b.s.waste(match b.copy(false, 0, 1) {
        Order::Run(o) => o,
        _ => unreachable!(),
    });
    // And one for a list of the engine's that is none of ours.
    let nobody = 5usize;
    match b.copy(false, 0, 1) {
        Order::Run(o) => b.s.send(o, std::ptr::from_ref(&nobody) as usize),
        _ => unreachable!(),
    }
    let c = &b.s.counts;
    assert_eq!([&c.wrong, &c.stale, &c.nowhere].map(|c| c.load(Relaxed)), [1, 1, 1]);
    assert_eq!(b.s.free.each_ref().map(|f| lock(f).len()), [3, 1]);
    assert!(b.s.line().contains("12+0+0+0+0+0+0 run in 4+0+0+0+0+0+0 calls"), "{}", b.s.line());
    b.quiet();
}

#[test]
fn who_sleeps_on_a_word_is_woken() {
    let waits = || super::WAITS.iter().map(|n| n.load(Relaxed)).collect::<Vec<_>>();
    let word: Arc<Word> = Arc::default();
    // (It counts in 56 bits: this is one before the count begins anew.)
    word.reached((1 << 56) - 1);
    let before = waits();
    word.wait((1 << 56) - 3);
    let sleeper = {
        let word = word.clone();
        std::thread::spawn(move || {
            let began = Instant::now();
            word.wait(1);
            began.elapsed()
        })
    };
    // (Not so long that it looks by itself.)
    std::thread::sleep(Duration::from_millis(10));
    word.reached(1 << 56);
    std::thread::sleep(Duration::from_millis(5));
    word.reached(1 << 56 | 1);
    let slept = sleeper.join().unwrap();
    assert!((Duration::from_millis(10)..Duration::from_millis(1000)).contains(&slept), "{slept:?}");
    let new: Vec<_> = waits().iter().zip(before).map(|(a, b)| a - b).collect();
    assert_eq!((new[0], new[1], new[2] + new[3]), (1, 0, 1), "{new:?}");
}

/// What lists use may go when none is begun that the card is not through with, and none is begun meanwhile.
#[test]
fn nothing_is_recorded_or_runs_while_something_goes() {
    let Some(b) = Bench::new() else { return };
    let still = |f: &mut dyn FnMut()| {
        let (began, mut ran) = (Instant::now(), 0);
        let how = b.s.still(&mut || {
            ran += 1;
            f();
        });
        assert_eq!(ran, usize::from(how.is_ok()));
        (how, began.elapsed())
    };
    b.put(&[7, 0]);
    assert_eq!(still(&mut || {}).0, Ok(()));
    // Not sent yet: another thread may be about to, but nobody waits for that for long.
    let list = b.copy(false, 0, 1);
    let (how, took) = still(&mut || {});
    assert!(how == Err([1, 0]) && (UNSENT..THROUGH / 2).contains(&took), "{how:?} {took:?}");
    // Sent, and behind a word that somebody writes in a while.
    let word = Box::leak(Box::new(AtomicU64::new(0)));
    let done: Arc<Word> = Arc::default();
    b.s.go(0, vec![Order::Wait { address: word.as_ptr() as u64, value: 1 }, list]);
    b.s.signal(0, &done, 1);
    let s = b.s.clone();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        word.store(1, Relaxed);
        s.told(word.as_ptr() as u64, 1);
        // (What the thread that follows the queues does.)
        while done.now() == 0 {
            s.land();
        }
    });
    // Who wants to begin one meanwhile has to wait.
    let (s, asks, has) = (b.s.clone(), Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let theirs = (asks.clone(), has.clone());
    let mut other = None;
    let (how, took) = still(&mut || {
        let (s, (asks, has)) = (s.clone(), theirs.clone());
        other = Some(std::thread::spawn(move || {
            asks.store(1, Release);
            let open = s.open(false).unwrap();
            has.store(1, Release);
            open
        }));
        while theirs.0.load(Acquire) == 0 {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(theirs.1.load(Acquire), 0, "a list was begun");
    });
    assert!(how == Ok(()) && took >= Duration::from_millis(40), "it was not through: {how:?} {took:?}");
    writer.join().unwrap();
    assert_eq!(b.has(2), [7, 7]);
    let open = other.expect("it ran").join().unwrap();
    assert_eq!((asks.load(Acquire), has.load(Acquire)), (1, 1));
    // That one counts from now on, until it is clear that it will not run.
    assert_eq!(still(&mut || {}).0, Err([1, 0]));
    b.s.waste(open);
    assert_eq!(still(&mut || {}).0, Ok(()));
    b.quiet();
}

/// Something a list may have in it goes when the card is through with all that were begun before that was taken away.
#[test]
fn it_is_known_when_all_lists_of_a_time_are_through() {
    let Some(b) = Bench::new() else { return };
    b.put(&[7, 0]);
    let early = Instant::now();
    let list = b.copy(false, 0, 1);
    let then = Instant::now();
    assert!(b.s.through(early) && !b.s.through(then));
    let done: Arc<Word> = Arc::default();
    b.s.go(0, vec![list]);
    b.s.signal(0, &done, 1);
    while done.now() == 0 {
        b.s.land();
    }
    assert!(b.s.through(then) && b.has(2) == [7, 7]);
    // Another in the same memory is another.
    let open = b.s.open(false).unwrap();
    assert!(open.number == 0 && b.s.through(then) && !b.s.through(Instant::now()));
    b.s.waste(open);
    assert!(b.s.through(Instant::now()));
    b.quiet();
}

/// With the thread that follows them.
#[test]
fn a_thread_follows_the_queues() {
    let Some(b) = Bench::new() else { return };
    let s = b.s.clone();
    // (It goes on until the test's process ends.)
    std::thread::spawn(move || s.work());
    let word = Box::leak(Box::new(AtomicU64::new(0)));
    let done: Arc<Word> = Arc::default();
    b.put(&[8, 0]);
    let began = Instant::now();
    for n in 1..=200u64 {
        b.s.go(1, vec![b.copy(true, 0, 1), Order::Write { address: word.as_ptr() as u64, value: n }]);
        b.s.signal(1, &done, n);
        while done.now() < n {
            assert!(began.elapsed() < Duration::from_secs(10), "batch {n}");
            std::hint::spin_loop();
        }
        assert_eq!(word.load(Relaxed), n, "a batch is through before a word it wrote is in memory");
    }
    println!("{:.0} us for a batch there and back", began.elapsed().as_micros() as f64 / 200.0);
    b.quiet();
}

/// A frame's end that does not get on: compute `Order::Alone` copies a number, and a list behind it copies that.
#[test]
fn the_next_frame_waits_for_the_end_of_the_last_only_where_they_meet() {
    let _overlap = overlap::test_guard();
    let Some(b) = Bench::new() else { return };
    overlap::is_ready(true);
    b.put(&[1, 2, 3, 4, 0, 0, 0, 0]);
    // SAFETY: a plain question.
    let va = unsafe { b.places.GetGPUVirtualAddress() };
    let copy = |compute: bool, from: u64, to: u64| {
        let Order::Run(mut open) = b.copy(compute, from, to) else { unreachable!() };
        let mut touch = Box::new(overlap::Touch { program: 7, ..Default::default() });
        touch.bytes(va + 4 * from, 4, false);
        touch.bytes(va + 4 * to, 4, true);
        open.touch = Some(touch);
        open
    };
    let done = Arc::new(Word::default());
    let word = AtomicU64::new(0);
    let at = word.as_ptr() as u64;
    // SAFETY: a plain creation, and a fence that lives as long as the test.
    let hold: ID3D12Fence = unsafe { b.gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
    // SAFETY: as above.
    unsafe { b.s.cards[LAST].queue.Wait(&hold, 1) }.unwrap();
    b.s.go(0, vec![b.copy(false, 0, 4), Order::Alone(copy(true, 4, 5)), Order::Run(copy(false, 5, 6)), Order::Write { address: at, value: 1 }]);
    b.s.signal(0, &done, 1);
    assert!(b.s.at_the_end());
    b.s.is_over(&[]);
    assert!(!b.s.at_the_end());
    // The next frame has begun, and is not told of before the last.
    // (It says the last's word again, which is no reason to wait.)
    b.s.go(0, vec![Order::Write { address: at, value: 2 }, Order::Run(copy(false, 1, 7))]);
    b.s.signal(0, &done, 2);
    b.until("the next frame waited", || b.has(8)[7] == 2);
    b.s.land();
    assert_eq!((b.has(8), done.now(), word.load(Relaxed)), (vec![1, 2, 3, 4, 1, 1, 0, 2], 0, 0));
    assert_eq!(b.s.overlaps.waited.load(Relaxed), 0);
    // One that reads what the end writes does wait, and one queue's wait is not another's.
    b.s.go(1, vec![Order::Run(copy(true, 6, 2))]);
    b.s.signal(1, &Arc::default(), 1);
    b.s.go(0, vec![Order::Run(copy(false, 6, 3)), Order::Run(copy(false, 3, 0)), Order::Write { address: at, value: 3 }]);
    b.s.signal(0, &done, 3);
    assert_eq!(b.s.overlaps.waited.load(Relaxed), 2);
    std::thread::sleep(Duration::from_millis(20));
    b.s.land();
    assert_eq!((done.now(), word.load(Relaxed)), (0, 0));
    // SAFETY: as above.
    unsafe { hold.Signal(1) }.unwrap();
    b.until("the frames", || done.now() == 3 && word.load(Relaxed) == 3);
    b.until("the other queue", || b.has(8)[2] == 1);
    assert_eq!(b.has(8), [1, 2, 1, 1, 1, 1, 1, 2]);
    // One that does not say what it touches waits; and an end without a present goes on as one queue would.
    b.s.go(0, vec![Order::Alone(copy(true, 1, 4)), Order::Run(copy(false, 4, 5))]);
    b.s.goes_on();
    assert!(!b.s.at_the_end());
    b.s.go(0, vec![Order::Run(copy(false, 5, 6))]);
    b.s.signal(0, &done, 4);
    b.until("the frame without a present", || done.now() == 4);
    assert_eq!(b.has(8), [1, 2, 1, 1, 2, 2, 2, 2]);
    b.s.goes_on();
    // Where the window is on another queue it all stays on one.
    overlap::is_ready(false);
    b.s.go(0, vec![Order::Alone(copy(true, 0, 4)), Order::Run(copy(false, 4, 5))]);
    assert!(!b.s.at_the_end());
    b.s.signal(0, &done, 5);
    b.until("the frame on one queue", || done.now() == 5);
    assert_eq!(b.has(6), [1, 2, 1, 1, 1, 1]);
    b.quiet();
}

/// What an end left in our own memory waits there for the next end, and goes to its place in a frame that has none.
#[test]
fn the_lights_measure_is_brought_when_a_frame_has_no_end() {
    let _overlap = overlap::test_guard();
    let Some(b) = Bench::new() else { return };
    overlap::is_ready(true);
    b.put(&[1, 0, 0, 0, 2, 0, 0, 0]);
    // SAFETY: a plain question.
    let va = unsafe { b.places.GetGPUVirtualAddress() };
    let heap = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, ..Default::default() };
    // SAFETY: a plain creation, and a plain question; the heap lives as long as the test.
    let heap: ID3D12DescriptorHeap = unsafe { b.gpu.device.CreateDescriptorHeap(&heap) }.unwrap();
    let at = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
    // (A list that says it writes the sixteen bytes at `to`, and copies a number elsewhere.)
    let measures = |to: u64| {
        let Order::Run(mut open) = b.copy(false, 0, 7) else { unreachable!() };
        let mut touch = Box::new(overlap::Touch { program: overlap::MEASURES, ..Default::default() });
        touch.bytes(va + to, 16, true);
        touch.later = Some(overlap::Later { buffer: b.places.clone(), from: to, va: va + to, place: 0, at });
        open.touch = Some(touch);
        Order::Run(open)
    };
    let begins = || {
        let Order::Run(mut open) = b.copy(false, 0, 6) else { unreachable!() };
        open.touch = Some(Box::default());
        Order::Alone(open)
    };
    let pending = || lock(&b.s.end).light.is_pending();
    let present = || {
        b.s.is_over(&[]);
        b.s.goes_on();
    };
    let done = Arc::new(Word::default());
    b.s.go(0, vec![measures(0), measures(16)]);
    present();
    b.s.go(0, vec![begins(), measures(0)]);
    present();
    assert!(pending());
    // The next frame has no end: its present brings the measure there, behind the last end.
    let waited = b.s.overlaps.waited.load(Relaxed);
    b.s.goes_on();
    assert!(!pending());
    b.s.signal(0, &done, 1);
    b.until("the frames", || done.now() == 1);
    assert!(b.s.overlaps.waited.load(Relaxed) - waited <= 1);
    overlap::is_ready(false);
    assert!(lock(&b.s.pairs).iter().all(|p| !p.begun), "a list was forgotten");
    b.quiet();
}

/// Textures that the end of a frame has nothing to do with go to the title's processor in front of it, and the frame's word is behind both.
#[test]
fn what_the_end_leaves_alone_goes_ahead_of_it() {
    let _overlap = overlap::test_guard();
    let Some(b) = Bench::new() else { return };
    overlap::is_ready(true);
    b.put(&[1, 2, 3, 4, 0, 0, 0, 0]);
    let copy = |compute: bool, from: u64, to: u64, reads: u32| {
        let Order::Run(mut open) = b.copy(compute, from, to) else { unreachable!() };
        let mut touch = Box::<overlap::Touch>::default();
        touch.reads(reads, overlap::By::Copy);
        open.touch = Some(touch);
        open
    };
    let done = Arc::new(Word::default());
    let word = AtomicU64::new(0);
    let at = word.as_ptr() as u64;
    // SAFETY: a plain creation, and fences that live as long as the test.
    let hold: ID3D12Fence = unsafe { b.gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
    // SAFETY: as above.
    unsafe { b.s.cards[LAST].queue.Wait(&hold, 1) }.unwrap();
    // (The end reads texture 9; uses Direct `Order::Alone` -> runs directly on `LAST`!)
    b.s.go(0, vec![Order::Alone(copy(false, 0, 4, 9)), Order::Run(copy(false, 1, 5, 8)), Order::Run(copy(false, 2, 6, 9)), Order::Write { address: at, value: 1 }]);
    b.s.is_over(&[]);
    b.s.signal(0, &done, 1);
    b.until("what goes ahead", || b.has(8)[5] == 2);
    // Who begins a frame goes on meanwhile when `DARNER_RUNS_ON` is enabled: nothing of the end is any of his business.
    if overlap::runs_on() {
        b.until("who begins the next frame but one", || {
            b.s.land();
            done.soon.load(Relaxed) == 1
        });
        done.wait_soon(1);
    }
    assert_eq!((b.has(8)[6], done.now(), word.load(Relaxed)), (0, 0, 0));
    // SAFETY: as above.
    unsafe { hold.Signal(1) }.unwrap();
    b.until("the end", || done.now() == 1 && word.load(Relaxed) == 1);
    assert_eq!(b.has(8), [1, 2, 3, 4, 1, 2, 3, 0]);
    // With the engine's queue held up, the end's word waits for what went ahead.
    // SAFETY: as above.
    unsafe { b.s.cards[0].queue.Wait(&hold, 2) }.unwrap();
    b.s.go(0, vec![Order::Alone(copy(false, 3, 4, 9)), Order::Run(copy(false, 0, 7, 8)), Order::Write { address: at, value: 2 }]);
    b.s.is_over(&[]);
    b.s.signal(0, &done, 2);
    std::thread::sleep(Duration::from_millis(20));
    b.s.land();
    assert_eq!((done.now(), word.load(Relaxed), done.soon.load(Relaxed)), (1, 1, 1));
    // SAFETY: as above.
    unsafe { hold.Signal(2) }.unwrap();
    b.until("the second end", || done.now() == 2 && word.load(Relaxed) == 2);
    assert_eq!(b.has(8), [1, 2, 3, 4, 4, 2, 3, 1]);
    // An end with an answer for the processor is waited for.
    let asks = Order::Run({
        let mut open = copy(false, 2, 6, 9);
        open.touch.as_mut().unwrap().asks = true;
        open
    });
    // SAFETY: as above.
    unsafe { b.s.cards[LAST].queue.Wait(&hold, 3) }.unwrap();
    b.s.go(0, vec![Order::Alone(copy(false, 0, 4, 9)), asks]);
    b.s.is_over(&[]);
    b.s.signal(0, &done, 3);
    std::thread::sleep(Duration::from_millis(20));
    b.s.land();
    assert_eq!((done.now(), done.soon.load(Relaxed)), (2, 2));
    // SAFETY: as above.
    unsafe { hold.Signal(3) }.unwrap();
    b.until("the third end", || done.now() == 3);
    // A frame without an end is not behind the end of the one before it: that is waited for.
    // SAFETY: as above.
    unsafe { b.s.cards[LAST].queue.Wait(&hold, 4) }.unwrap();
    b.s.go(0, vec![Order::Alone(copy(false, 0, 4, 9)), Order::Run(copy(false, 1, 5, 8))]);
    b.s.is_over(&[]);
    b.s.goes_on();
    b.s.signal(0, &done, 4);
    b.s.goes_on();
    b.s.signal(0, &done, 5);
    if overlap::runs_on() {
        b.until("the fourth frame", || {
            b.s.land();
            done.soon.load(Relaxed) == 4
        });
        std::thread::sleep(Duration::from_millis(20));
        b.s.land();
        assert_eq!((done.now(), done.soon.load(Relaxed)), (3, 4));
    }
    // SAFETY: as above.
    unsafe { hold.Signal(4) }.unwrap();
    b.until("the frame without an end", || done.now() == 5);
    overlap::is_ready(false);
    assert!(lock(&b.s.pairs).iter().all(|p| !p.begun), "a list was forgotten");
    b.quiet();
}

/// AMD RDNA 2 Direct-queue `Order::Alone` (`LAST`, zero `ALONE` hop) + `CopyOffload` hardware `COPY` queue readback
/// + `DIRECT_QUEUE_COMMON` home layout + `overlap::Twin` (`COMMON`) + `Light` exposure redirect + multi-frame
/// GPU wall-clock overlap proof under `HUSTLER_D3D_DEBUG=1`.
#[test]
fn amd_direct_queue_overlap_coexists_with_copy_offload_direct_home_twins_and_light() {
    use super::super::layouts;
    let _overlap = overlap::test_guard();
    let Some(b) = Bench::new() else { return };
    overlap::is_ready(true);

    // 1. Create a real engine texture at active `home_layout()` (`DIRECT_QUEUE_COMMON` when `DARNER_DIRECT_HOME=1`, `COMMON` when `=0`)
    //    and a matching `COMMON` twin texture, plus a CPU-visible readback destination buffer for `CopyOffload`.
    let dev10: ID3D12Device10 = b.gpu.device.cast().unwrap();
    let home = layouts::home_layout();
    let tex_desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: 64,
        Height: 64,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
        ..Default::default()
    };
    let default_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut engine_tex: Option<ID3D12Resource> = None;
    let mut twin_tex: Option<ID3D12Resource> = None;
    // SAFETY: plain texture creations at `home_layout()` and `COMMON`.
    unsafe {
        dev10.CreateCommittedResource3(&default_heap, D3D12_HEAP_FLAG_NONE, &tex_desc, home, None, None, None, &mut engine_tex).unwrap();
        dev10.CreateCommittedResource3(&default_heap, D3D12_HEAP_FLAG_NONE, &tex_desc, D3D12_BARRIER_LAYOUT_COMMON, None, None, None, &mut twin_tex).unwrap();
    }
    let (engine_tex, twin_tex) = (engine_tex.unwrap(), twin_tex.unwrap());
    let row_pitch = 256u32;
    let total_bytes = u64::from(row_pitch) * 64;
    let mut pattern = vec![0u8; total_bytes as usize];
    for y in 0..64usize {
        for x in 0..64usize {
            let i = y * row_pitch as usize + x * 4;
            pattern[i] = (x as u8).wrapping_mul(3).wrapping_add(17);
            pattern[i + 1] = (y as u8).wrapping_mul(5).wrapping_add(31);
            pattern[i + 2] = ((x ^ y) as u8).wrapping_add(7);
            pattern[i + 3] = 0xFF;
        }
    }
    let upload = super::super::testgpu::committed(&b.gpu.device, D3D12_HEAP_TYPE_UPLOAD, total_bytes, D3D12_RESOURCE_FLAG_NONE);
    let readback = super::super::testgpu::committed(&b.gpu.device, D3D12_HEAP_TYPE_READBACK, total_bytes, D3D12_RESOURCE_FLAG_NONE);
    // SAFETY: upload buffer stays alive for the test; mapped and unmapped cleanly.
    unsafe {
        let mut p = std::ptr::null_mut();
        upload.Map(0, None, Some(&mut p)).unwrap();
        std::ptr::copy_nonoverlapping(pattern.as_ptr(), p.cast::<u8>(), pattern.len());
        upload.Unmap(0, None);
    }
    let fp = D3D12_SUBRESOURCE_FOOTPRINT {
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
        Width: 64,
        Height: 64,
        Depth: 1,
        RowPitch: row_pitch,
    };
    let tex_barrier = |list: &ID3D12GraphicsCommandList7, res: &ID3D12Resource, before: D3D12_BARRIER_LAYOUT, after: D3D12_BARRIER_LAYOUT| {
        if before == after {
            return;
        }
        let bar = [D3D12_TEXTURE_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
            AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
            LayoutBefore: before,
            LayoutAfter: after,
            // SAFETY: borrowed COM pointer live for the test.
            pResource: unsafe { std::mem::transmute_copy(res) },
            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE { IndexOrFirstMipLevel: u32::MAX, ..Default::default() },
            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
        }];
        let grp = [D3D12_BARRIER_GROUP { Type: D3D12_BARRIER_TYPE_TEXTURE, NumBarriers: 1, Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: bar.as_ptr() } }];
        // SAFETY: valid open Direct list and texture.
        unsafe { list.Barrier(&grp) };
    };

    // Frame 1 on `queue[0]`: populate `engine_tex` (`home_layout()`), bridge `home -> COMMON`, copy to `twin_tex`, bridge `COMMON -> home`.
    let mut prep = b.s.open(false).unwrap();
    prep.name = 101;
    prep.touch = Some(Box::new(overlap::Touch { ours: true, ..Default::default() }));
    // SAFETY: live Direct list and textures.
    unsafe {
        let src_buf = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&upload),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: fp } },
        };
        let dst_eng = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&engine_tex),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let dst_twin = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&twin_tex),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let copy_flush = [D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_COPY,
            SyncAfter: D3D12_BARRIER_SYNC_COPY,
            AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
            AccessAfter: D3D12_BARRIER_ACCESS_COPY_SOURCE,
        }];
        let flush_grp = [D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: copy_flush.as_ptr() },
        }];
        tex_barrier(&prep.list, &engine_tex, home, D3D12_BARRIER_LAYOUT_COMMON);
        prep.list.CopyTextureRegion(&dst_eng, 0, 0, 0, &src_buf, None);
        prep.list.Barrier(&flush_grp);
        prep.list.CopyTextureRegion(&dst_twin, 0, 0, 0, &dst_eng, None);
        tex_barrier(&prep.list, &engine_tex, D3D12_BARRIER_LAYOUT_COMMON, home);
        prep.list.Close().unwrap();
    }

    // Frame 1 Direct-queue `Order::Alone` (AMD FSR path -> executes directly on `LAST`!) reading `twin_tex` (`COMMON`) and writing `engine_tex` (`home_layout()`).
    let mut alone_direct = b.s.open(false).unwrap();
    alone_direct.name = 102;
    let mut t_alone = Box::<overlap::Touch>::default();
    t_alone.writes.push(42);
    alone_direct.touch = Some(t_alone);
    // SAFETY: live Direct list on `LAST`; bridges `engine_tex` `home -> COMMON -> home` cleanly.
    unsafe {
        tex_barrier(&alone_direct.list, &engine_tex, home, D3D12_BARRIER_LAYOUT_COMMON);
        let src_twin = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&twin_tex),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let dst_eng = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&engine_tex),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        alone_direct.list.CopyTextureRegion(&dst_eng, 0, 0, 0, &src_twin, None);
        tex_barrier(&alone_direct.list, &engine_tex, D3D12_BARRIER_LAYOUT_COMMON, home);
        alone_direct.list.Close().unwrap();
    }

    // Frame 1 readback list on `LAST` (or hoisted ahead if independent): stages into `CopyOffload` VRAM shelf -> hardware `COPY` queue DMA to `readback`!
    let mut rb_list = b.s.open(false).unwrap();
    rb_list.name = 103;
    let mut t_rb = Box::<overlap::Touch>::default();
    t_rb.reads(42, overlap::By::Copy);
    rb_list.touch = Some(t_rb);
    let rb_key = (rb_list.number, rb_list.name);
    let used_offload = if copy_queue_readback_enabled()
        && let Some(offload) = b.s.copy_offload()
        && let Some((vram_buf, src_offset)) = offload.stage_readback(rb_key, readback.clone(), 0, total_bytes)
    {
        // SAFETY: `engine_tex` (`home_layout()`) -> `vram_buf` (`DEFAULT`/`COMMON`) on `LAST`, then hardware `COPY` queue -> `readback`.
        unsafe {
            let src_eng = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&engine_tex),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let dst_vram = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&vram_buf),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: src_offset, Footprint: fp } },
            };
            rb_list.list.CopyTextureRegion(&dst_vram, 0, 0, 0, &src_eng, None);
            rb_list.list.Close().unwrap();
        }
        true
    } else {
        // SAFETY: fallback direct readback when `DARNER_COPY_QUEUE_READBACK=0`.
        unsafe {
            let src_eng = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&engine_tex),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let dst_rb = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&readback),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: 0, Footprint: fp } },
            };
            rb_list.list.CopyTextureRegion(&dst_rb, 0, 0, 0, &src_eng, None);
            rb_list.list.Close().unwrap();
        }
        false
    };

    let done = Arc::new(Word::default());
    let ran_alone_before = b.s.counts.ran[ALONE].load(Relaxed);
    let ran_last_before = b.s.counts.ran[LAST].load(Relaxed);
    b.s.go(0, vec![Order::Run(prep), Order::Alone(alone_direct), Order::Run(rb_list)]);
    assert!(b.s.at_the_end(), "Direct-queue Order::Alone must enter LAST end-of-frame mode");
    b.s.is_over(&[42]);
    b.s.goes_on();
    b.s.signal(0, &done, 1);
    b.until("Direct-queue overlap + CopyOffload batch", || done.now() == 1);

    // Verify Direct `Order::Alone` went straight to `LAST` with ZERO `ALONE` compute hops!
    assert_eq!(b.s.counts.ran[ALONE].load(Relaxed), ran_alone_before, "Direct Order::Alone must skip ALONE compute queue");
    assert!(b.s.counts.ran[LAST].load(Relaxed) >= ran_last_before + 2, "Direct Order::Alone + readback must execute on LAST");

    // Verify CPU readback buffer received bit-exact pixels BEFORE `done.now() == 1` returned!
    let mut got = vec![0u8; total_bytes as usize];
    // SAFETY: `done.now() == 1` waited for both `LAST` AND `CopyOffload` DMA completion.
    unsafe {
        let mut p = std::ptr::null_mut();
        readback.Map(0, None, Some(&mut p)).unwrap();
        std::ptr::copy_nonoverlapping(p.cast::<u8>(), got.as_mut_ptr(), got.len());
        readback.Unmap(0, None);
    }
    assert_eq!(got, pattern, "bit-exact readback mismatch (direct_home={}, copy_offload={used_offload})", layouts::direct_home());

    // 2. Multi-frame RX 6950 XT GPU overlap wall-clock timing proof:
    //    Independent 48 MiB VRAM copies on `queue[0]` (Frame N+1 G-buffer) vs `LAST` (Frame N FSR+PostFX).
    const WORK_BYTES: u64 = 48 << 20;
    const FRAMES: u64 = 12;
    let [q0_src, q0_dst, last_src, last_dst] = [(); 4].map(|()| own_buffer(&b.gpu.device, WORK_BYTES).unwrap());
    let run_heavy = |overlapped: bool| -> Duration {
        overlap::is_ready(overlapped);
        let done = Arc::new(Word::default());
        let began = Instant::now();
        for f in 1..=FRAMES {
            let mut gbuf = b.s.open(false).unwrap();
            let mut t0 = Box::<overlap::Touch>::default();
            t0.reads(100, overlap::By::View(1));
            t0.writes.push(101);
            gbuf.touch = Some(t0);
            // SAFETY: distinct 48 MiB VRAM buffers for queue[0].
            unsafe {
                gbuf.list.CopyBufferRegion(&q0_dst, 0, &q0_src, 0, WORK_BYTES);
                gbuf.list.Close().unwrap();
            }
            let mut end_work = b.s.open(false).unwrap();
            let mut t1 = Box::<overlap::Touch>::default();
            t1.reads(200, overlap::By::View(overlap::RAYS));
            t1.writes.push(201);
            end_work.touch = Some(t1);
            // SAFETY: distinct 48 MiB VRAM buffers for LAST.
            unsafe {
                end_work.list.CopyBufferRegion(&last_dst, 0, &last_src, 0, WORK_BYTES);
                end_work.list.Close().unwrap();
            }
            b.s.go(0, vec![Order::Run(gbuf), Order::Alone(end_work)]);
            if overlapped {
                b.s.is_over(&[201]);
                b.s.goes_on();
            }
            b.s.signal(0, &done, f);
            // Pipeline up to 2 frames in flight so Frame N's `LAST` overlaps Frame N+1's `queue[0]`.
            if f >= 2 {
                b.until("pipelined frame", || done.now() >= f - 1);
            }
        }
        b.until("all benchmark frames", || done.now() == FRAMES);
        began.elapsed()
    };
    let serial = run_heavy(false);
    let overlapped = run_heavy(true);
    println!(
        "RX6950XT OVERLAP BENCH ({FRAMES} frames x 48 MiB+48 MiB, direct_home={}, copy_offload={used_offload}, runs_on={}): serial={:.2} ms ({:.3} ms/f), overlapped={:.2} ms ({:.3} ms/f), ends={}, free={}, waited={}, soon={}",
        layouts::direct_home(),
        overlap::runs_on(),
        serial.as_secs_f64() * 1000.0,
        serial.as_secs_f64() * 1000.0 / FRAMES as f64,
        overlapped.as_secs_f64() * 1000.0,
        overlapped.as_secs_f64() * 1000.0 / FRAMES as f64,
        b.s.overlaps.ends.load(Relaxed),
        b.s.overlaps.free.load(Relaxed),
        b.s.overlaps.waited.load(Relaxed),
        b.s.counts.soon.load(Relaxed),
    );
    assert!(b.s.overlaps.ends.load(Relaxed) >= FRAMES, "all overlapped frames must complete through LAST");
    assert_eq!(b.s.overlaps.waited.load(Relaxed), 0, "disjoint queue[0] and LAST buffers must overlap with 0 waits");
    overlap::is_ready(false);
    b.quiet();
}
