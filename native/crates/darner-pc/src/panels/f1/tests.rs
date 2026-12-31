use super::*;

/// One picture as a PNG file, over a grey that stands for the game.
fn png(path: &Path, output: [u32; 2], pane: &crate::panels::Pane) {
    let [w, h] = output;
    let mut rows = Vec::new();
    for y in 0..h {
        rows.push(0u8);
        for x in 0..w {
            let (px, py) = (x.wrapping_sub(pane.at[0]), y.wrapping_sub(pane.at[1]));
            let texel = if px < pane.size[0] && py < pane.size[1] { pane.texels[(py * pane.size[0] + px) as usize] } else { 0 };
            let under = 96 * (255 - (texel >> 24)) / 255;
            rows.extend([16, 8, 0].map(|at| ((texel >> at & 255) + under).min(255) as u8));
        }
    }
    let crc = |bytes: &[u8]| {
        !bytes.iter().fold(!0u32, |c, &b| (0..8).fold(c ^ u32::from(b), |c, _| if c & 1 != 0 { c >> 1 ^ 0xedb8_8320 } else { c >> 1 }))
    };
    let (a, b) = rows.iter().fold((1u32, 0u32), |(a, b), &v| ((a + u32::from(v)) % 65521, (b + (a + u32::from(v)) % 65521) % 65521));
    let mut packed = vec![0x78, 1];
    let last = rows.chunks(65535).count() - 1;
    for (i, part) in rows.chunks(65535).enumerate() {
        packed.push(u8::from(i == last));
        packed.extend((part.len() as u16).to_le_bytes());
        packed.extend((!(part.len() as u16)).to_le_bytes());
        packed.extend(part);
    }
    packed.extend((b << 16 | a).to_be_bytes());
    let mut file = b"\x89PNG\r\n\x1a\n".to_vec();
    let head = [&w.to_be_bytes()[..], &h.to_be_bytes(), &[8, 2, 0, 0, 0]].concat();
    for (kind, data) in [(b"IHDR", head), (b"IDAT", packed), (b"IEND", Vec::new())] {
        let chunk = [&kind[..], &data].concat();
        file.extend((data.len() as u32).to_be_bytes());
        file.extend(&chunk);
        file.extend(crc(&chunk).to_be_bytes());
    }
    std::fs::write(path, file).unwrap();
}

#[test]
fn the_pacing_row_shows_what_the_variable_makes_the_program_do() {
    let row = &extra::STARTS[extra::start("fg_backend").unwrap()];
    let shows = |variable, kept| row.values[extra::shown_of(row, variable, kept)].0;
    assert_eq!(["ngx", "darner", "sl", "Streamline"].map(|v| shows(Some(v), 0)), ["darner", "darner", "streamline", "streamline"]);
    // Whatever else is said there leaves it to the program, also over what is kept.
    assert_eq!(["auto", "x"].map(|v| shows(Some(v), 2)), ["auto", "auto"]);
    assert_eq!([0, 1, 2].map(|kept| shows(None, kept)), ["auto", "darner", "streamline"]);
}

/// Nothing chosen is DLSS here, and nothing else.
#[test]
fn the_frame_generator_by_itself_is_named() {
    i18n::initialize(Some("en"));
    let opt = |key| Opt { def: SETTINGS.iter().find(|def| def.key == key).unwrap(), wanted: None, running: None, title: None, env: None, ready: true };
    let text = opt("frame_generator").display_text(None).to_lowercase();
    assert!(text.contains("dlss") && !text.contains("fsr"), "{text}");
    assert!(opt("upscaler").display_text(None).to_lowercase().contains("fsr"));
    assert_eq!(opt("frame_generation").def.target.layer_default(), Some("off"));
}

/// (The menu and its settings are there once in a program, so all of it is one test.)
#[test]
fn the_menu_opens_changes_what_it_shows_and_closes() {
    let folder = std::env::temp_dir().join(format!("hustler-menu-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("menu_style.ini"), "language = en\n").unwrap();
    let file = folder.join("settings.ini");
    crate::settings::load(file.clone());
    load(file.clone());
    let output = [2560, 1440];
    let press = |what| {
        input_with_state(what, 0, &[]);
        input_with_state(0, 0, &[])
    };
    assert!(!input_with_state(0, 0, &[]) && overlay::painted((output[0], output[1])).is_none());
    assert!(press(TOGGLE) && menu_open());

    let pictures = std::env::var_os("DARNER_TEST_PICTURES").map(PathBuf::from);
    for page in 0..12 {
        let pane = overlay::painted((output[0], output[1])).expect("the menu can be painted");
        assert!(pane.texels.iter().any(|t| t >> 24 == 255) && pane.at[0] + pane.size[0] <= output[0] && pane.at[1] + pane.size[1] <= output[1]);
        if let Some(to) = &pictures {
            png(&to.join(format!("menu-{page:02}.png")), output, &pane);
        }
        press(NEXT_PAGE);
    }

    // A key that goes down and up at once counts once, however long nobody looks.
    let mut panels = crate::panels::Panels::default();
    let mut key = |vk, down| panels.turn(Some(crate::panels::Event::Key { vk, down }), std::time::Instant::now());
    let page = || look::page_now(state().as_ref().unwrap());
    let before = page();
    key(0x22, true);
    key(0x22, false);
    assert_eq!(page(), before + 1);
    key(0x21, true);
    key(0x21, false);
    assert_eq!(page(), before);

    // What is chosen in it is in the settings, and in their file.
    let option = |key: &str| state().as_ref().unwrap().opts.iter().position(|o| o.def.key == key).unwrap();
    let kept = || std::fs::read_to_string(&file).unwrap();
    let crowd = option("crowd_density");
    menu::change(state().as_mut().unwrap(), crowd, Some(0));
    let word = SETTINGS[crowd].choices[0].text;
    assert!(kept().contains(&format!("crowd_density = {word}")), "{}", kept());
    let row = extra::start("vignette").unwrap();
    let before = extra::current(state().as_ref().unwrap(), row);
    extra::set(state().as_mut().unwrap(), row, 1 - before);
    assert_eq!(extra::current(state().as_ref().unwrap(), row), 1 - before);
    for (page, row, why) in look::dim_rows(state().as_ref().unwrap()) {
        println!("dim: {page} / {row}: {why}");
    }
    // The words for a changed view: there by themselves, gone at once and at the next start if the player wants none, and there again.
    let words = || [true, false].map(crate::settings::words_for_the_view);
    let notice = extra::start("view_notice").unwrap();
    assert!(base::ready::not_ready(state().as_ref().unwrap(), look::Item::Start(notice)).is_none());
    let menus = || std::fs::read_to_string(folder.join("menu_style.ini")).unwrap();
    base::begin::rows(&file);
    assert_eq!(words(), [Some("First person"), Some("Third person")]);
    extra::set(state().as_mut().unwrap(), notice, 1);
    assert!(words() == [None; 2] && menus().contains("view_notice = 0"), "{}", menus());
    crate::settings::say_the_view(true);
    base::begin::rows(&file);
    assert_eq!(words(), [None; 2]);
    extra::set(state().as_mut().unwrap(), notice, 0);
    assert!(words()[0].is_some());
    base::begin::rows(&file);
    assert!(words()[0].is_some());
    // The language of its texts is chosen in it, and kept.
    let language = option("language");
    let german = SETTINGS[language].choices.iter().position(|c| c.text == "de");
    menu::change(state().as_mut().unwrap(), language, german);
    assert_eq!(i18n::language(), "de");
    assert!(std::fs::read_to_string(folder.join("menu_style.ini")).unwrap().contains("language = de"));
    let english = SETTINGS[language].choices.iter().position(|c| c.text == "en");
    menu::change(state().as_mut().unwrap(), language, english);
    // The trainer's rows are the trainer's.
    let trainer = crate::trainer::action_index("invincible_vehicle").unwrap();
    assert!(base::ready::not_ready(state().as_ref().unwrap(), look::Item::Trainer(trainer)).is_none());
    trainer::set(&file, trainer, true);
    assert!(crate::trainer::is_on(trainer));
    trainer::set(&file, trainer, false);

    // PR #1217 & PR #1209: F1 mouse click row selection, left/right value stepping, right-pane
    // direct value click, scrollbar jump, wheel scroll & 4-way FOV presence in Controls -> Camera.
    {
        let mut guard = state();
        let s = guard.as_mut().unwrap();
        if !s.menu.look.expert {
            look::toggle_expert(s);
        }
        // Navigate to the Picture tab (index 1, overflowing list with choice rows).
        look::test_click(s, overlay::dmenu::Hit::Tab(1), None);
        assert_eq!(look::page_now(s), 1);
        let initial_row = look::row_now(s);
        // Clicking an unselected row's label focuses that row without mutating it.
        // Line 0 is a heading, line 1 is row 0 (picture_preset), line 2 is row 1 (graphics_preset).
        look::test_click(
            s,
            overlay::dmenu::Hit::Row { row: 2, back: false, control: false, tag: false },
            Some(initial_row),
        );
        assert_eq!(look::row_now(s), 1, "label click on unselected row must select it");
        // Mouse wheel down scrolls the overflowing Picture tab cleanly.
        let scrolled = look::test_wheel(s, -1);
        assert!(scrolled, "wheel down on overflowing tab must scroll");
        assert!(look::top_now(s).is_some_and(|(t, top, free)| t == 1 && top >= 3 && free));
        // Scrollbar bottom click jumps to the bottom of the list.
        look::test_click(s, overlay::dmenu::Hit::Scrollbar(1000), Some(1));
        let bottom_top = look::top_now(s).map(|(_, top, _)| top).unwrap_or(0);
        assert!(bottom_top > 3, "scrollbar click at bottom must jump past first notch");
        // Scrollbar top click returns to top cleanly.
        look::test_click(s, overlay::dmenu::Hit::Scrollbar(0), Some(1));
        assert!(look::top_now(s).is_some_and(|(t, top, _)| t == 1 && top == 0));

        // Verify all 4+1 FOV rows are live, ready, and step cleanly via mouse clicks & right-pane value clicks.
        let fpv_idx = extra::start("first_person_vehicle_fov").unwrap();
        assert!(base::ready::not_ready(s, look::Item::Start(fpv_idx)).is_none());
        let fp_opt = s.opts.iter().position(|o| o.def.key == "first_person_fov").unwrap();
        assert!(base::ready::not_ready(s, look::Item::Opt(fp_opt)).is_none());
        // Switch to Controls tab (where Camera & 4-way FOV live) and exercise direct value click & left/right stepping on `first_person_vehicle_fov`.
        let controls_tab = look::find_item_tab_and_line(s, look::Item::Start(fpv_idx))
            .expect("first_person_vehicle_fov must be visible in Controls -> Camera");
        look::test_click(s, overlay::dmenu::Hit::Tab(controls_tab.0), None);
        assert_eq!(look::page_now(s), controls_tab.0);
        // Unselected label click focuses the row without mutating its value (still index 0 = Default).
        let prev_val = extra::current(s, fpv_idx);
        look::test_click(
            s,
            overlay::dmenu::Hit::Row { row: controls_tab.1, back: false, control: false, tag: false },
            Some(usize::MAX),
        );
        assert_eq!(extra::current(s, fpv_idx), prev_val, "label click on unselected row must not mutate value");
        // Already-selected row click steps forward.
        let focused = look::row_now(s);
        look::test_click(
            s,
            overlay::dmenu::Hit::Row { row: controls_tab.1, back: false, control: false, tag: false },
            Some(focused),
        );
        assert_eq!(extra::current(s, fpv_idx), prev_val + 1, "clicking already-selected row must step forward");
        // Direct click on left half / `<` arrow steps backward even without prior selection.
        look::test_click(
            s,
            overlay::dmenu::Hit::Row { row: controls_tab.1, back: true, control: true, tag: false },
            Some(usize::MAX),
        );
        assert_eq!(extra::current(s, fpv_idx), prev_val, "clicking left value half / `<` must step backward");
        // Direct click on right-pane value index 5 ("90°") selects it immediately.
        look::test_click(s, overlay::dmenu::Hit::Value(5), Some(focused));
        assert_eq!(extra::current(s, fpv_idx), 5, "right-pane value click must select exact value");
        assert_eq!(crate::engine::view_angle::first_person_vehicle_target(), Some(90.0));
        // Reset back to Default via right-pane value click 0.
        look::test_click(s, overlay::dmenu::Hit::Value(0), Some(focused));
        assert_eq!(extra::current(s, fpv_idx), 0);
        assert_eq!(crate::engine::view_angle::first_person_vehicle_target(), None);

        // Wave 9 world-engine F1 wiring: car_detail_distance, tree_lod_scale, and native_first_person.
        let car_opt = s.opts.iter().position(|o| o.def.key == "car_detail_distance").expect("car_detail_distance opt");
        assert!(base::ready::not_ready(s, look::Item::Opt(car_opt)).is_none());
        let max_car = s.opts[car_opt].def.choices.len() - 1; // 2.5x
        menu::change(s, car_opt, Some(max_car));
        assert!((crate::engine::car_detail::scale() - 2.5).abs() < 1e-4);
        menu::change(s, car_opt, None);
        assert!((crate::engine::car_detail::scale() - crate::engine::car_detail::DEFAULT).abs() < 1e-4);

        let tree_opt = s.opts.iter().position(|o| o.def.key == "tree_lod_scale").expect("tree_lod_scale opt");
        assert!(base::ready::not_ready(s, look::Item::Opt(tree_opt)).is_none());
        let max_tree = s.opts[tree_opt].def.choices.len() - 1; // 2.0x
        menu::change(s, tree_opt, Some(max_tree));
        assert!((crate::engine::trees::scale() - 2.0).abs() < 1e-4);
        menu::change(s, tree_opt, None);
        assert!((crate::engine::trees::scale() - crate::engine::trees::DEFAULT).abs() < 1e-4);

        let nfp_idx = extra::start("native_first_person").expect("native_first_person start");
        assert!(base::ready::not_ready(s, look::Item::Start(nfp_idx)).is_none());
        extra::set(s, nfp_idx, 1); // Off (legacy fallback)
        assert!(!crate::engine::first_person::native_enabled());
        extra::set(s, nfp_idx, 0); // On (native PR #1208)
        assert!(crate::engine::first_person::native_enabled());

        // Wave 10 beyond-Series-X F1 Picture wiring: all 5 knobs visible in Picture & live-synced.
        let rt_dist = s.opts.iter().position(|o| o.def.key == "rt_reflection_distance").expect("rt_reflection_distance opt");
        let rt_rough = s.opts.iter().position(|o| o.def.key == "rt_reflection_roughness").expect("rt_reflection_roughness opt");
        let sharpen = s.opts.iter().position(|o| o.def.key == "postfx_sharpen").expect("postfx_sharpen opt");
        let bloom = s.opts.iter().position(|o| o.def.key == "bloom_intensity").expect("bloom_intensity opt");
        let shadow_res = s.opts.iter().position(|o| o.def.key == "shadow_cascade_res").expect("shadow_cascade_res opt");
        for opt_idx in [rt_dist, rt_rough, sharpen, bloom, shadow_res] {
            assert!(base::ready::not_ready(s, look::Item::Opt(opt_idx)).is_none(), "{}", s.opts[opt_idx].def.key);
            assert!(
                look::find_item_tab_and_line(s, look::Item::Opt(opt_idx)).is_some(),
                "{} must be visible in F1 Picture",
                s.opts[opt_idx].def.key
            );
        }
        let max_dist = s.opts[rt_dist].def.choices.len() - 1; // 150m
        menu::change(s, rt_dist, Some(max_dist));
        assert!((crate::engine::rt_ultra::reflection_distance() - 150.0).abs() < 1e-4);
        menu::change(s, rt_dist, None);
        assert!((crate::engine::rt_ultra::reflection_distance() - crate::engine::rt_ultra::STOCK_DISTANCE).abs() < 1e-4);

        let max_rough = s.opts[rt_rough].def.choices.len() - 1; // +0.50
        menu::change(s, rt_rough, Some(max_rough));
        assert!((crate::engine::rt_ultra::roughness_boost() - 0.50).abs() < 1e-4);
        menu::change(s, rt_rough, None);
        assert!((crate::engine::rt_ultra::roughness_boost() - crate::engine::rt_ultra::STOCK_ROUGHNESS_BOOST).abs() < 1e-4);

        menu::change(s, sharpen, Some(0)); // 0%
        assert!(crate::engine::postfx_purity::postfx_sharpen().abs() < 1e-4);
        menu::change(s, sharpen, None);
        assert!((crate::engine::postfx_purity::postfx_sharpen() - crate::engine::postfx_purity::STOCK_SHARPEN).abs() < 1e-4);

        menu::change(s, bloom, Some(2)); // 50%
        assert!((crate::engine::postfx_purity::bloom_intensity() - 0.50).abs() < 1e-4);
        menu::change(s, bloom, None);
        assert!((crate::engine::postfx_purity::bloom_intensity() - crate::engine::postfx_purity::STOCK_BLOOM).abs() < 1e-4);

        let max_shadow = s.opts[shadow_res].def.choices.len() - 1; // 4096
        menu::change(s, shadow_res, Some(max_shadow));
        assert_eq!(crate::engine::shadows_ultra::cascade_resolution(), 4096);
        assert_ne!(s.opts[shadow_res].running, s.opts[shadow_res].wanted, "When::Start keeps restart badge");
        menu::change(s, shadow_res, None);
        assert_eq!(crate::engine::shadows_ultra::cascade_resolution(), crate::engine::shadows_ultra::STOCK);
    }

    assert!(!press(TOGGLE) && !menu_open() && overlay::painted((output[0], output[1])).is_none());
    // (That the menu is closed is known to the window too.)
    key(0x21, false);
    assert!(!crate::panels::open());
    std::fs::remove_dir_all(&folder).unwrap();
}

#[test]
fn a_small_card_starts_as_the_smaller_console_unless_the_player_chose() {
    let of = |kept: Option<&str>, mib: u64| console_of(kept.map(str::to_owned), mib << 20);
    // (8 GB as Windows says it, a little less, and 6.)
    for small in [8192, 7957, 6144] {
        assert_eq!(of(None, small).as_deref(), Some("series-s"));
        assert_eq!(of(Some("series-x"), small).as_deref(), Some("series-x"));
    }
    assert_eq!(of(None, 10240), None);
    assert_eq!(of(None, 0), None);
    assert_eq!(of(Some("series-s"), 24576).as_deref(), Some("series-s"));
}

#[test]
fn transactional_draft_presets_vram_bar_and_15s_safety_revert() {
    let folder = std::env::temp_dir().join(format!("darner-w26-f1-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("menu_style.ini"), "language = en\n").unwrap();
    let file = folder.join("settings.ini");
    std::fs::write(
        &file,
        "[picture]\nresolution = 2560x1440\nupscaler = fsr\nupscaler_mode = quality\nframe_generation = off\nframe_rate = 60\n",
    )
    .unwrap();
    crate::settings::load(file.clone());
    load(file.clone());

    let output = [2560, 1440];
    let press = |what| {
        input_with_state(what, 0, &[]);
        input_with_state(0, 0, &[])
    };
    if !menu_open() {
        assert!(press(TOGGLE) && menu_open());
    }

    // 1. Ensure Quick tab (simple mode) shows the 5 primary preset pills + 16.00 GiB VRAM Budget card.
    {
        let mut guard = state();
        let s = guard.as_mut().unwrap();
        if s.menu.look.expert {
            look::toggle_expert(s);
        }
        look::test_click(s, overlay::dmenu::Hit::Tab(0), None);
        let mv = look::test_render_view(s);
        let (_, names) = mv.presets.as_ref().expect("Quick tab must render preset strip");
        assert_eq!(
            names,
            &["Custom", "Xbox Series S", "Xbox Series X", "PS5 Pro", "Solstice Ultra RT"]
        );
        let vram = mv.vram.as_ref().expect("Quick tab must expose 16.00 GiB VRAM Budget bar");
        assert!((vram.budget_gib - 16.0).abs() < 0.5, "expected ~16.00 GiB budget, got {}", vram.budget_gib);

        // 2. Click `Solstice Ultra RT` (Preset index 4): stages into PendingDraft without touching settings.ini!
        look::test_click(s, overlay::dmenu::Hit::Preset(4), None);
        assert!(look::draft_len(s) >= 5, "staging Solstice Ultra RT must populate PendingDraft");
        let disk_before = std::fs::read_to_string(&file).unwrap();
        assert!(!disk_before.contains("85%"), "staged draft must not write settings.ini before Apply");

        let staged_mv = look::test_render_view(s);
        let staged_vram = staged_mv.vram.as_ref().unwrap();
        assert!(staged_vram.delta_mib > 0, "Solstice Ultra RT over Series X stock must predict +MiB VRAM delta");
        let bar = staged_mv.bar.as_ref().unwrap();
        assert_eq!(bar.close, "Revert Draft");
        assert!(bar.save.starts_with("Apply ("), "expected Apply (N), got {}", bar.save);
        assert!(look::show(s));
    }

    // Optional visual snapshot #1: Quick tab with staged Solstice Ultra RT, VRAM delta bar & Apply (N) / Revert Draft.
    if let Some(shot_path) = std::env::var_os("DARNER_W26_PNG").map(PathBuf::from) {
        let pane = overlay::painted((output[0], output[1])).expect("staged F1 paints cleanly");
        if let Some(parent) = shot_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        png(&shot_path, output, &pane);
    }

    // 3. Click `Revert Draft` (BarSpot::Close while draft is dirty): discards draft without closing F1.
    {
        let mut guard = state();
        let s = guard.as_mut().unwrap();
        look::test_click(s, overlay::dmenu::Hit::Bar(overlay::dmenu::BarSpot::Close), None);
        assert_eq!(look::draft_len(s), 0, "Revert Draft must clear all staged changes");
    }
    assert!(menu_open(), "Revert Draft must keep F1 open");

    // 4. Stage `Solstice Ultra RT` again (even if fast_simulation_v2 was previously ON) and click
    //    `Apply (N)` (BarSpot::Save): commits in one atomic batch, forces fast_simulation_v2 OFF,
    //    opens 15s Keep/Revert safety modal, and queues restart items!
    {
        let mut guard = state();
        let s = guard.as_mut().unwrap();
        let fs_idx = extra::start("fast_simulation").expect("fast_simulation row");
        extra::set(s, fs_idx, 1);
        assert!(crate::engine::jobs::fast_simulation());

        look::test_click(s, overlay::dmenu::Hit::Preset(4), None);
        assert!(look::draft_len(s) >= 5);
        look::test_click(s, overlay::dmenu::Hit::Bar(overlay::dmenu::BarSpot::Save), None);
        assert_eq!(look::draft_len(s), 0);
        assert!(look::safety_active(s), "Apply must activate 15s Keep/Revert safety confirmation");

        let disk_applied = std::fs::read_to_string(&file).unwrap();
        let expected_res = crate::settings::best_resolution_for_monitor(crate::settings::primary_monitor_resolution(), None);
        assert!(disk_applied.contains(&format!("resolution = {expected_res}")), "{disk_applied}");
        assert!(disk_applied.contains("upscaler_mode = 85%"), "{disk_applied}");
        assert!(disk_applied.contains("frame_generation = 2x"), "{disk_applied}");
        assert!(disk_applied.contains("frame_rate = 162"), "{disk_applied}");
        assert!(disk_applied.contains("shadow_cascade_res = 3072"), "{disk_applied}");
        assert!(!crate::engine::jobs::fast_simulation(), "preset must force live fast_simulation OFF");
        let menu_applied = std::fs::read_to_string(folder.join("menu_style.ini")).unwrap();
        assert!(!menu_applied.contains("fast_simulation_v2 = 1"), "preset must clear fast_simulation_v2 = 1: {menu_applied}");

        let confirm_mv = look::test_render_view(s);
        let q = confirm_mv.question.as_ref().expect("15s safety modal must render");
        assert_eq!(q.title, "KEEP GRAPHICS CHANGES?");
        assert!(q.no.contains("REVERT ("), "countdown missing in `{}`", q.no);
        let waiting = confirm_mv.waiting.as_ref().expect("When::Start edits must populate queued restart card");
        assert!(waiting.title.contains("QUEUED"), "{}", waiting.title);
        assert_eq!(waiting.how, "Restart Now / Keep Playing");
        assert!(look::show(s));
    }

    if let Some(confirm_path) = std::env::var_os("DARNER_W26_CONFIRM_PNG").map(PathBuf::from) {
        let pane = overlay::painted((output[0], output[1])).expect("15s Keep/Revert modal paints cleanly");
        if let Some(parent) = confirm_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        png(&confirm_path, output, &pane);
    }

    // 5. Simulate 15-second timeout expiry -> must atomically revert every setting & settings.ini!
    {
        let mut guard = state();
        let s = guard.as_mut().unwrap();
        look::tick_safety(s, std::time::Instant::now() + std::time::Duration::from_secs(16));
        assert!(!look::safety_active(s), "15s timeout must dismiss modal and auto-revert");
        let disk_reverted = std::fs::read_to_string(&file).unwrap();
        assert!(disk_reverted.contains("upscaler_mode = quality"), "{disk_reverted}");
        assert!(disk_reverted.contains("frame_generation = off"), "{disk_reverted}");
        assert!(disk_reverted.contains("frame_rate = 60"), "{disk_reverted}");
    }

    // 6. Stage `PS5 Pro` (index 3), Apply, and confirm `Keep Changes` (Answer(true)) -> locks in permanently!
    {
        let mut guard = state();
        let s = guard.as_mut().unwrap();
        look::test_click(s, overlay::dmenu::Hit::Preset(3), None);
        look::test_click(s, overlay::dmenu::Hit::Bar(overlay::dmenu::BarSpot::Save), None);
        assert!(look::safety_active(s));
        look::test_click(s, overlay::dmenu::Hit::Answer(true), None);
        assert!(!look::safety_active(s));
        let disk_kept = std::fs::read_to_string(&file).unwrap();
        assert!(disk_kept.contains("upscaler_mode = ultra quality"), "{disk_kept}");
    }

    if menu_open() {
        let _ = press(TOGGLE);
    }
    let _ = std::fs::remove_dir_all(&folder);
}
