use super::*;

#[test]
fn switch_defaults_on_and_honors_alias() {
    assert!(enabled_for(None, None));
    assert!(enabled_for(Some("1"), None));
    assert!(enabled_for(Some("on"), None));
    assert!(!enabled_for(Some("0"), None));
    assert!(!enabled_for(Some("off"), None));
    assert!(!enabled_for(None, Some("0")));
    assert!(enabled_for(Some("1"), Some("0")));
}

#[test]
fn only_idle_visible_account_is_confirmed() {
    assert!(confirm(1, 0, 0));
    assert!(!confirm(0, 0, 0));
    assert!(!confirm(1, 1, 0));
    assert!(!confirm(1, 0, 0x1234));
}

#[test]
fn only_file_waits_are_shortened() {
    for place in POLLS {
        assert!(polling(place, 1));
        assert!(polling(place, 2));
        assert!(!polling(place, 0));
        assert!(!polling(place, 33));
    }
    for place in [0x23CA9F9, 0x23CEF51, 0x23CF729, 0x21B70A5, 0x21B7220, 0x21B7606] {
        assert!(!polling(place, 1));
    }
}

#[test]
fn search_returns_last_nonzero_name_and_ignores_payload() {
    let entries = [[5, 0, 0], [0, 5, 5], [5, 1, 2], [7, 5, 5]];
    assert_eq!(last_named(&entries, 5), Some(2));
    assert_eq!(last_named(&entries, 0), None);
    assert_eq!(last_named(&entries, 2), None);
    assert_eq!(last_named(&[], 5), None);
}

#[test]
fn mismatch_prevents_all_writes_and_late_failure_rolls_back() {
    let mut code = [0x90u8; 24];
    let base = code.as_mut_ptr() as usize;
    let sites = [0, 8, 16].map(|rva| Hook {
        rva,
        entry: &[0x90; 8],
        to: 0,
        original: &UPDATE,
    });
    for i in 0..24 {
        code[i] ^= 1;
        // SAFETY: private, idle test storage.
        assert!(!unsafe { apply(base, &sites, |_| panic!("wrote before checking all sites")) }.unwrap());
        code[i] ^= 1;
    }
    for failed in [0, 8, 16] {
        // SAFETY: private, idle test storage.
        let result = unsafe {
            apply(base, &sites, |h| {
                if h.rva == failed {
                    return Err("allocation failure".into());
                }
                (base.wrapping_add(h.rva) as *mut u8).write(0xE9);
                Ok(())
            })
        };
        assert_eq!(result, Ok(false));
        assert_eq!(code, [0x90; 24]);
    }
}

#[test]
fn accelerated_reverse_search_matches_scalar_at_all_block_boundaries() {
    for n in 0..70 {
        let all: Vec<_> = (0..n).map(|i| [i % 17, 17, 18]).collect();
        for name in 0..20 {
            assert_eq!(
                last_named(&all, name),
                all.iter().rposition(|item| name != 0 && item[0] == name)
            );
        }
    }
}

#[test]
fn upload_guard_only_covers_startup_without_frame_memory() {
    for phase in [OFF, ACCOUNT, PASSED] {
        assert_eq!(missing_room(phase, 1, 0, 0), phase != OFF);
        assert!(!missing_room(phase, 0, 0, 0));
        assert!(!missing_room(phase, 1, 1, 0));
        assert!(!missing_room(phase, 1, 0, 1024));
    }
}

#[test]
fn only_the_controller_modal_is_answered_between_account_and_world() {
    extern "system" fn disconnected(_: usize, _: i32) -> u8 {
        0
    }
    scripthook::pretend(base());
    let was = READY.swap(disconnected as *const () as usize, AcqRel);
    let caller = base() + LOST;
    for phase in [ACCOUNT, PASSED, OFF] {
        PHASE.store(phase, Release);
        assert_eq!(check_device(0, 0, caller), u8::from(phase == PASSED));
        assert_eq!(check_device(0, 0, caller + 1), 0);
    }
    PHASE.store(OFF, Release);
    READY.store(was, Release);
}

#[test]
fn startup_idle_waits_are_limited_to_checked_device_calls() {
    for from in [0x21B_7097, 0x21B_75BD, 0x27E_906C] {
        assert!(idle_wait(from));
        assert!(
            CHECKS
                .iter()
                .any(|&(site, bytes)| site + 5 == from && darner_loader::callhook::is_call_to(bytes, site, 0x41_E8C0))
        );
    }
    assert!(!idle_wait(LOST));
    assert!(!idle_wait(0x41_E838));
}

#[test]
#[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM), never executes title code"]
fn retail_fast_startup_layout_and_prologues_match_pe() {
    let file = std::fs::read(std::env::var("HUSTLER_TEST_PROGRAM").expect("HUSTLER_TEST_PROGRAM")).unwrap();
    let info = darner_pe::ImageInfo::parse(&file).unwrap();
    assert_eq!(info.size_of_image as usize, IMAGE_BYTES);
    let mut image = vec![0u8; info.size_of_image as usize];
    image[..0x1000].copy_from_slice(&file[..0x1000]);
    for section in &info.sections {
        let (from, len) = (section.file_offset as usize, section.file_size.min(section.virtual_size) as usize);
        let len = len.min(file.len().saturating_sub(from));
        if len > 0 {
            image[section.rva as usize..][..len].copy_from_slice(&file[from..][..len]);
        }
    }
    let base = image.as_mut_ptr() as usize;
    let size = info.size_of_image as usize;

    assert_eq!(checked_image_size(base), Some(IMAGE_BYTES));
    assert!(image_matches(base, UPDATE_ALL, &UPDATE_ALL_PROLOGUE));
    assert!(!verified("wrong", size, base));
    assert!(!verified(title::BUILD, size - 1, base));
    assert!(verified(title::BUILD, size, base));

    // Every single check site must fail closed if even 1 bit differs.
    for &(at, _) in CHECKS {
        image[at] ^= 1;
        assert!(!verified(title::BUILD, size, base), "mismatch at +{at:#x} must reject");
        image[at] ^= 1;
    }

    // All 7 detour prologues must match retail 1.0.2.1 byte-for-byte.
    for h in hooks() {
        assert!(image_matches(base, h.rva, h.entry), "hook prologue mismatch at +{:#x}", h.rva);
    }

    // Exercise the opening-scene duration shortening & quiet-frame clock advance on the private copy.
    // SAFETY: private mapped copy of retail 1.0.2.1, never executed.
    unsafe { flight::exercise_initial_load(base) };
}
