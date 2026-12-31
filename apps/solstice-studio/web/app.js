/* Solstice Studio — Windows launcher (vanilla JS, zero external dependencies). */
(() => {
  "use strict";

  const icon = window.solsticeIcon;
  const THEMES = [
    { id: "obsidian", name: "Solstice Obsidian", sub: "Solar Gold", swatch: "linear-gradient(135deg, #07080a 48%, #e0b05c 48%)" },
    { id: "leonida", name: "Leonida Sunset", sub: "Sunset Coral", swatch: "linear-gradient(135deg, #11090d 48%, #ff8f4c 48%)" },
    { id: "vice", name: "Vice Neon", sub: "Magenta & Mint", swatch: "linear-gradient(135deg, #ff4d8d 50%, #2ee6c5 50%)" },
    { id: "ocean", name: "Miami Ocean", sub: "Atlantic Cyan", swatch: "linear-gradient(135deg, #041019 48%, #22d3ee 48%)" },
    { id: "crimson", name: "Radeon Crimson", sub: "RDNA Ruby", swatch: "linear-gradient(135deg, #0c080a 48%, #f43f5e 48%)" },
    { id: "daylight", name: "Daylight Studio", sub: "Warm Stone", swatch: "linear-gradient(135deg, #f6f5f1 48%, #b86e14 48%)" },
  ];

  const PRESET_SHORT = {
    xbox_series_s: "1080p FSR Quality · RT Low · 1 Level Down · Fast Sim OFF",
    xbox_series_x: "Display-Matched FSR Quality · Stock RT · 2048 Cascades · Fast Sim OFF",
    ps5_pro: "Display-Matched FSR 0.77x · Enhanced RT · 110% Draw · Fast Sim OFF",
    solstice_ultra_rt: "Display-Matched Native AA / 85% + 2x FG · 162 Hz VRR · Full Tex · Fast Sim OFF",
    high_fps_rt: "Xbox 1.0.2.1 · High RT · No FG",
    high_fps_rt_balanced: "FSR 4.1.2 Balanced · High RT",
    solstice_ultra_60: "Ultra RT · FSR 2x FG · 158 cap",
    solstice_quality: "Balanced No-FG · Series X+ RT",
    native_80_nofg: "Zero-Ghosting · FSR Balanced",
    native_aa_sharp: "1080p 1.0x Native AA · Ultra RT",
    safe_bisect: "A/B Diagnostic Baseline",
  };

  const SETTING_META = {
    "pic.resolution": { label: "Resolution", mode: "restart" },
    "menu.console_profile": { label: "Console Profile", mode: "restart" },
    "menu.display_mode": { label: "Display Mode", mode: "live" },
    "pic.upscaler": { label: "Upscaler", mode: "live" },
    "pic.upscaler_mode": { label: "Upscaler Quality", mode: "live" },
    "eng.fsr_version": { label: "FSR Engine", mode: "restart" },
    "eng.fsr4_int8": { label: "FSR 4 / INT8 Upscaler", mode: "restart" },
    "pic.frame_generation": { label: "Frame Generation", mode: "live" },
    "pic.frame_rate": { label: "Frame Rate Cap", mode: "live" },
    "pic.upscaler_sharpening": { label: "RCAS Sharpening", mode: "live" },
    "pic.ray_tracing": { label: "Ray Tracing", mode: "restart" },
    "pic.texture_detail": { label: "Texture Detail", mode: "restart" },
    "pic.shadow_cascade_res": { label: "Shadow Cascade Res", mode: "restart" },
    "unt.texture_streaming_quality": { label: "Texture Streaming", mode: "live" },
    "unt.global_illumination_quality": { label: "Global Illumination", mode: "live" },
    "unt.reflection_quality": { label: "Reflections", mode: "live" },
    "unt.bvh_quality": { label: "RT BVH Quality", mode: "live" },
    "unt.rt_directional_shadows": { label: "RT Sun Shadows", mode: "live" },
    "unt.rt_local_shadows": { label: "RT Local Shadows", mode: "restart" },
    "pic.distant_rt_shadows": { label: "Distant RT Shadows", mode: "live" },
    "pic.draw_distance": { label: "Draw Distance", mode: "live" },
    "pic.crowd_density": { label: "Crowd Density", mode: "live" },
    "pic.traffic_density": { label: "Traffic Density", mode: "live" },
    "menu.perf_overlay": { label: "HUD Overlay", mode: "live" },
    "eng.fg_earlier_depth": { label: "FG Earlier-Depth", mode: "restart" },
    "eng.fg_car_fix": { label: "FG Car-Rear Mask", mode: "restart" },
    "eng.fg_edge_fix": { label: "FG Edge Override", mode: "restart" },
    "eng.fast_simulation": { label: "Fast Simulation", mode: "live" },
    "eng.mesh_multidraw": { label: "RDNA 2 Mesh Multidraw", mode: "restart" },
    "eng.char_graph": { label: "Character Graph", mode: "restart" },
    "eng.async_compute": { label: "Async Compute (ACE)", mode: "restart" },
    "eng.fsr_rtao": { label: "Standalone FSR RTAO", mode: "restart" },
    "eng.aniso_all": { label: "16x Anisotropic All", mode: "restart" },
    "eng.waitable_swapchain": { label: "1-Frame Waitable Cap", mode: "restart" },
    "eng.exact_fp": { label: "Exact Floating-Point", mode: "restart" },
    "eng.gpu_profile": { label: "GPU Pass Profiler", mode: "restart" },
    "menu.recording_threads": { label: "Recording Threads", mode: "restart" },
    "menu.aniso": { label: "Anisotropic Level", mode: "live" },
    "menu.hdr_bool": { label: "HDR10 Output", mode: "restart" },
    "aud.hdr10_peak_nits": { label: "HDR10 Peak Nits", mode: "live" },
    "aud.spatial_mode": { label: "Spatial Audio", mode: "restart" },
    "menu.skip_intro_bool": { label: "Skip Intro Videos", mode: "restart" },
    "menu.tearing_bool": { label: "FreeSync / VRR Tearing", mode: "live" },
  };

  const DEFAULT_CONTROLS_STATE = {
    controls: {
      sensitivity: "1",
      aim_sensitivity: "0.7",
      scope_sensitivity: "0.5",
      vehicle_sensitivity: "1",
      vertical_sensitivity: "1",
      mouse_linear_look: "1",
      invert_y: "0",
      zoom_scale: "1",
      vehicle_auto_center: "1",
      tk_steer_ramp_ms: "120",
      tk_walk_scale: "0.38",
      tk_wheel_sensitivity: "1",
      phone_navigation_sensitivity: "1",
      tk_map_pan_speed: "300",
      tk_map_edge_pan_speed: "450",
      lt_strength: "100",
      rt_strength: "100",
      lmb_melee: "1",
    },
    camera: {
      pc_controls: "truekeys",
      prompts: "auto",
      native_first_person: "1",
      third_person_fov: "+10",
      vehicle_fov: "+18",
      first_person_vehicle_fov: "0",
      vehicle_speed_fov: "6",
    },
    shortcuts: [
      { keys: "F1", action: "Open Solstice In-Game Settings & Live Renderer HUD" },
      { keys: "F3", action: "Cycle Performance & Frame-Time Telemetry Overlay" },
      { keys: "F4", action: "Open Solstice VI Native Trainer & Kinetic Powers" },
      { keys: "F11", action: "Capture 12-Frame Visual Forensics Burst & Heatmap" },
      { keys: "V", action: "Cycle Camera Distance / True 1st-Person View" },
      { keys: "Ctrl + K", action: "Launcher Command Palette" },
    ],
  };

  const state = {
    theme: document.documentElement.dataset.theme || "obsidian",
    activeTab: "play",
    activeSubTab: "display",
    running: false,
    launching: false,
    pendingPreset: null,
    activePane: {},
    settingsDirty: false,
    controlsSaved: null,
    requestEpoch: {},
    presetScope: "reference",
    health: null,
    telemetry: null,
    benchmarks: { total_playtime_seconds: 0, total_sessions: 0, best_avg_fps: 0, last_played_iso: null, runs: [] },
    selectedRunId: null,
    crashDoctor: { has_recent_crash: false, latest: null },
    vram: null,
    presets: [],
    referenceIds: [],
    activePreset: "solstice_ultra_rt",
    settings: { settings: {}, menu_style: {}, profile: {} },
    savedForm: {},
    stagedPresetId: null,
    settingsSearch: "",
    settingsChangedOnly: false,
    revertTimerId: null,
    revertSecondsLeft: 0,
    revertSnapshot: null,
    controlsData: JSON.parse(JSON.stringify(DEFAULT_CONTROLS_STATE)),
    controlsDirty: false,
    savesData: { saves_dir: "saves", backup_dir: "saves_backups", slots: [], total_files: 0, total_bytes: 0, backups: [], external_sources: [] },
    pendingRestoreBackup: null,
    debugSwitches: { switches: [], categories: ["All", "Modified"], overrides: {}, modified_count: 0 },
    debugSearch: "",
    debugCategory: "All",
    captures: [],
    selectedBurst: null,
    selectedFrameIdx: 0,
    modsData: { mods: [], count: 0, installed_count: 0, enabled_count: 0 },
    vicerpf: null,
    rpf9: null,
    modCategory: "All",
    modSearch: "",
    modFilterMode: "all",
    garage: [],
    bookmarks: [],
    trainerSaved: {},
    credits: null,
    creditsOpen: false,
    logLines: [],
    replacerOpen: false,
    cmdItems: [],
    cmdSelected: 0,
    sse: null,
  };

  const $ = (sel) => document.querySelector(sel);
  const $$ = (sel) => Array.from(document.querySelectorAll(sel));

  function esc(str) {
    return String(str ?? "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function toast(msg, kind = "info") {
    const stack = $("#toast-stack");
    if (!stack) return;
    const el = document.createElement("div");
    el.className = `toast ${kind}`;
    el.textContent = msg;
    stack.replaceChildren(el);
    if (stack.showPopover && !stack.matches(":popover-open")) stack.showPopover();
    setTimeout(() => {
      el.remove();
      if (!stack.childElementCount) stack.hidePopover?.();
    }, kind === "err" ? 6500 : 3200);
  }

  async function api(path, opts = {}) {
    const res = await fetch(path, opts);
    const data = await res.json().catch(() => ({}));
    if (!res.ok || data.ok===false) throw new Error(data.error || `Request failed (HTTP ${res.status})`);
    return data;
  }

  function formatBytes(bytes) {
    const n = Number(bytes || 0);
    if (n >= 1024 * 1024 * 1024) return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GiB`;
    if (n >= 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MiB`;
    if (n >= 1024) return `${(n / 1024).toFixed(1)} KiB`;
    return `${n} B`;
  }

  function formatPlaytime(totalSeconds) {
    const sec = Math.max(0, Math.round(Number(totalSeconds || 0)));
    if (sec < 60) return sec > 0 ? `${sec}s` : "0m";
    const mins = Math.floor(sec / 60);
    if (mins < 60) return `${mins}m`;
    const hrs = Math.floor(mins / 60);
    const rem = mins % 60;
    return rem > 0 ? `${hrs}h ${rem}m` : `${hrs}h`;
  }

  function formatIsoShort(iso) {
    if (!iso) return "—";
    try {
      const d = new Date(iso);
      if (Number.isNaN(d.getTime())) return String(iso);
      return d.toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
    } catch {
      return String(iso);
    }
  }

  // ---- Native Frameless Desktop Bridge (Solstice-Launcher.exe WebView2 IPC) ----
  function isNativeDesktop() {
    return Boolean(window.__SOLSTICE_DESKTOP__ && window.__SOLSTICE_DESKTOP__.isNative);
  }

  function syncDesktopShellState() {
    const native = isNativeDesktop();
    if (native) {
      document.documentElement.dataset.solsticeDesktop = "true";
      document.documentElement.classList.add("is-solstice-desktop");
    }
    const modeEl = $("#folders-bridge-mode");
    if (modeEl) modeEl.textContent = native ? "Explorer" : "Copy Path";
  }

  function fallbackPathForKind(kind) {
    const root = state.health?.runtime_dir || "darner-run";
    if (kind === "saves") return state.savesData?.saves_dir || `${root}\\saves`;
    if (kind === "mods") return state.vicerpf?.mods_dir || `${root}\\mods`;
    if (kind === "captures") return `${root}\\captures`;
    if (kind === "logs") return `${root}\\logs`;
    return root;
  }

  async function openStudioPath(kind) {
    closeAllPopovers();
    if (isNativeDesktop() && typeof window.__SOLSTICE_DESKTOP__.openPath === "function") {
      window.__SOLSTICE_DESKTOP__.openPath(kind);
      return;
    }
    const resolved = fallbackPathForKind(kind);
    try {
      await navigator.clipboard?.writeText(resolved);
      toast(`Path copied: ${resolved}`, "ok");
    } catch {
      toast(`Folder: ${resolved}`, "info");
    }
  }

  function initDesktopBridge() {
    syncDesktopShellState();
    window.addEventListener("solstice:desktop-ready", syncDesktopShellState);

    $("#win-btn-min")?.addEventListener("click", () => window.__SOLSTICE_DESKTOP__?.minimize?.());
    $("#win-btn-max")?.addEventListener("click", () => window.__SOLSTICE_DESKTOP__?.toggleMaximize?.());
    $("#win-btn-close")?.addEventListener("click", () => window.__SOLSTICE_DESKTOP__?.close?.());

    $$("[data-open-path]").forEach((btn) => {
      btn.addEventListener("click", () => openStudioPath(btn.dataset.openPath));
    });
  }

  function applyTheme(themeId, announce = false) {
    const found = THEMES.find((t) => t.id === themeId) || THEMES[0];
    state.theme = found.id;
    document.documentElement.dataset.theme = found.id;
    try {
      localStorage.setItem("solstice_theme", found.id);
    } catch {}
    const lbl = $("#theme-active-name");
    if (lbl) lbl.textContent = found.name;
    $$("[data-theme-pick]").forEach((btn) => {
      btn.classList.toggle("active", btn.dataset.themePick === found.id);
      btn.setAttribute("aria-pressed", String(btn.dataset.themePick === found.id));
    });
    window.SolsticeLeonidaCanvas?.refreshTheme?.();
    if (announce) toast(found.name, "info");
  }

  function renderThemePalettes() {
    const html = THEMES.map(
      (t) => `
        <button class="theme-chip ${t.id === state.theme ? "active" : ""}" data-theme-pick="${esc(t.id)}" type="button">
          <span class="theme-swatch" style="background:${esc(t.swatch)}" aria-hidden="true"></span>
          <span>${esc(t.name)}</span>
        </button>`,
    ).join("");
    if ($("#theme-popover-grid")) $("#theme-popover-grid").innerHTML = html;
    if ($("#settings-theme-strip")) $("#settings-theme-strip").innerHTML = html;

    const current = THEMES.find((t) => t.id === state.theme) || THEMES[0];
    if ($("#theme-active-name")) $("#theme-active-name").textContent = current.name;

    $$("[data-theme-pick]").forEach((btn) => {
      btn.addEventListener("click", () => applyTheme(btn.dataset.themePick, false));
    });
  }

  // ---- Compositor-Driven Sliding Tab Indicators & Popovers ----
  function syncIndicator(containerSel, activeBtnSel, indicatorSel) {
    const container = $(containerSel);
    const ind = $(indicatorSel);
    const active = container?.querySelector(activeBtnSel);
    if (!container || !ind || !active) return;
    const x = active.offsetLeft;
    const w = active.offsetWidth;
    if (w <= 0) return;
    ind.style.width = `${w}px`;
    ind.style.transform = `translate3d(${x}px, 0, 0)`;
    ind.classList.add("ready");
  }

  function syncAllIndicators() {
    syncIndicator("#main-nav", ".seg-btn.active", "#nav-indicator");
    $("#nav-indicator")?.classList.toggle("hidden", !$(".seg-btn.active"));
  }

  // Native light-dismiss and keyboard behavior, with a fallback for older WebViews.
  const popovers = new Map();
  function placePopover(pop,anchor) {
    const rect=anchor.getBoundingClientRect();
    const w=pop.offsetWidth, h=pop.offsetHeight;
    const toLeft=rect.left>innerWidth*.57;
    let x=toLeft?rect.right-w:rect.left;
    let y=rect.bottom+7;
    if (anchor.closest(".topbar")) y=$(".topbar").offsetHeight+3;
    if (y+h>innerHeight-10 && rect.top>h+10) y=rect.top-h-8;
    pop.style.left=`${Math.max(10,Math.min(x,innerWidth-w-10))}px`;
    pop.style.top=`${Math.max(7,Math.min(y,innerHeight-h-9))}px`;
  }

  function closeAllPopovers() {
    for (const [pop,btn] of popovers) {
      if (pop.hidePopover && pop.matches(":popover-open")) pop.hidePopover();
      pop.classList.add("hidden");
      btn.setAttribute("aria-expanded","false");
    }
  }

  function wirePopoverToggle(btnSel, popSel) {
    const btn=$(btnSel),pop=$(popSel);
    if (!btn||!pop) return;
    popovers.set(pop,btn);
    if(pop.showPopover) {
      pop.setAttribute("popover","auto");
      pop.addEventListener("toggle",()=>{
        const open=pop.matches(":popover-open");
        btn.setAttribute("aria-expanded",String(open));
        if(!open)pop.classList.add("hidden");
      });
    }
    const anchor=btn.id==="btn-folders-popover"?$("#btn-tools"):btn;
    btn.addEventListener("click",e=>{
      e.stopPropagation();
      const open=btn.getAttribute("aria-expanded")==="true";
      closeAllPopovers();
      if(open)return;
      pop.classList.remove("hidden");
      pop.showPopover?.({source:anchor});
      btn.setAttribute("aria-expanded","true");
      placePopover(pop,anchor);
      if(!e.detail)pop.querySelector("button.active, button:not(:disabled)")?.focus({preventScroll:true});
    });
    pop.addEventListener("keydown",e=>{
      if(e.key==="Escape"){
        e.preventDefault();
        closeAllPopovers();
        anchor.focus();
      }else if(["ArrowDown","ArrowUp","ArrowRight","ArrowLeft"].includes(e.key)){
        e.preventDefault();
        const items=[...pop.querySelectorAll("button:not(:disabled)")];
        const step=e.key==="ArrowDown"||e.key==="ArrowRight"?1:-1;
        items[(items.indexOf(document.activeElement)+step+items.length)%items.length]?.focus();
      }
    });
  }

  function confirmAction(title,description,action) {
    const dialog=$("#confirm-dialog");
    if(dialog.open)return Promise.resolve(false);
    $("#confirm-title").textContent=title;
    $("#confirm-description").textContent=description;
    $("#confirm-yes").textContent=action;
    dialog.returnValue="";
    dialog.showModal();
    return new Promise(resolve=>dialog.addEventListener("close",()=>resolve(dialog.returnValue==="ok"),{once:true}));
  }

  function toggleDetails(btn,target) {
    const expanded=target.hidden;
    target.hidden=!expanded;
    btn.setAttribute("aria-expanded",String(expanded));
  }

  function showPane(key) {
    const view=$(".view.active");
    const panel=view?.querySelector(`[data-panel="${key}"]`);
    if(!panel)return;
    if(state.jump?.pane && state.jump.pane!==key)state.jump=null;
    state.activePane[state.activeTab]=key;
    for(const p of view.querySelectorAll("[data-panel]"))p.hidden=p!==panel;
    for(const b of view.querySelectorAll("[data-pane]"))b.setAttribute("aria-pressed",String(b.dataset.pane===key));
    view.scrollTop=0;
    if(key==="trainer")loadGarageAndBookmarks();
    if(key==="about"&&!state.creditsOpen)setCreditsDrawer(true);
    if(key==="captures"&&!state.captures.length)loadCaptures();
    if(key==="logs")renderLogs();
    if(key==="gpu")loadTelemetry();
  }

  function tabKeys(list, selector, vertical=false) {
    const tabs=[...list.querySelectorAll(selector)];
    for(const [index,btn] of tabs.entries()){
      const target=btn.dataset.tab?`tab-${btn.dataset.tab}`:`sub-${btn.dataset.sub}`;
      btn.id=`go-${target}`;
      btn.setAttribute("aria-controls",target);
      document.getElementById(target)?.setAttribute("aria-labelledby",btn.id);
      btn.tabIndex=index===0?0:-1;
      btn.addEventListener("keydown",e=>{
        const prev=vertical?"ArrowUp":"ArrowLeft",next=vertical?"ArrowDown":"ArrowRight";
        if(![prev,next,"Home","End"].includes(e.key))return;
        e.preventDefault();
        const i=e.key==="Home"?0:e.key==="End"?tabs.length-1:(index+(e.key===next?1:-1)+tabs.length)%tabs.length;
        tabs[i].focus(); tabs[i].click();
      });
    }
  }

  function openPresets(presetId){
    state.pendingPreset=typeof presetId==="string"?presetId:state.activePreset;
    state.presetScope=state.referenceIds.includes(state.pendingPreset)?"reference":"all";
    renderPresets();
    $("#preset-dialog").showModal();
    $("#preset-grid .active")?.scrollIntoView({block:"nearest"});
  }

  function initWorkspace() {
    tabKeys($("#main-nav"),".seg-btn");
    tabKeys($("#settings-subtabs"),".sub-btn",true);
    for (const button of $$("[data-pane]"))button.addEventListener("click",()=>showPane(button.dataset.pane));
    for (const button of $$("[data-destination]"))button.addEventListener("click",()=>switchTab(button.dataset.destination));
    for (const button of $$("[data-close]"))button.addEventListener("click",()=>button.closest("dialog").close());
    for(const dialog of $$("dialog.modal-dialog:not(#keep-revert-dialog)")){
      dialog.addEventListener("click",e=>{if(e.target===dialog)dialog.close("cancel");});
    }
    $("#open-presets").addEventListener("click",openPresets);
    $("#open-session").addEventListener("click",()=>switchTab("benchmark","history"));
    $("#btn-apply-preset").addEventListener("click",()=>applyPreset(state.pendingPreset));
    $("#btn-customize").addEventListener("click",()=>{
      $("#preset-dialog").close();
      switchTab("settings");
    });
    $("#crash-doctor-card").addEventListener("click",()=>$("#crash-dialog").showModal());
    $("#preview-launch").addEventListener("click",runDryRunPreview);
    $("#open-hotkeys").addEventListener("click",()=>switchTab("controls","shortcuts"));
    $("#open-profile").addEventListener("click",()=>{switchTab("settings");switchSettingsSubTab("quality");});
    $("#vram-more").addEventListener("click",()=>$("#vram-dialog").showModal());
    $("#clear-settings").addEventListener("click",()=>{
      clearFilters();
      $("#settings-search").focus();
    });
    $("#settings-camera").addEventListener("click",()=>switchTab("controls","camera"));
    $("#stock-fov").addEventListener("click",()=>{
      if(!state.controlsSaved)return;
      const cam=state.controlsData.camera;
      Object.assign(cam,{third_person_fov:"0",vehicle_fov:"0",vehicle_speed_fov:"0",first_person_vehicle_fov:"0"});
      renderControlsView();
    });
    $("#review-draft").addEventListener("click",e=>{
      toggleDetails(e.currentTarget,$("#draft-diffs"));
      $("#draft-bar").scrollIntoView({block:"nearest"});
    });
    $("#forge-filter-btn").addEventListener("click",e=>toggleDetails(e.currentTarget,$("#forge-filters")));
    $("#manual-install").addEventListener("click",()=>$("#file-dialog").showModal());
    $("#add-vehicle").addEventListener("click",()=>$("#vehicle-dialog").showModal());
    $("#btn-controls-cancel").addEventListener("click",discardControls);
    wirePopoverToggle("#btn-tools","#tools-popover");
    wirePopoverToggle("#btn-launch-options","#launch-popover");
    window.addEventListener("resize",closeAllPopovers);
    document.addEventListener("keydown",e=>{
      if(e.key==="Escape"&&!$("dialog[open]"))closeAllPopovers();
    });
  }

  function clearFilters() {
    state.settingsSearch="";
    $("#settings-search").value="";
    state.settingsChangedOnly=false;
    applySettingsFilter();
  }

  function switchTab(target,pane) {
    if(!document.getElementById(`tab-${target}`))return;
    if(state.jump && state.jump.tab!==target)state.jump=null;
    state.activeTab=target;
    closeAllPopovers();
    const tool=["benchmark","system"].includes(target);
    $("#btn-tools").classList.toggle("active",tool);
    $("#tools-label").textContent=tool?(target==="benchmark"?"Benchmark":"System"):"Tools";
    for(const b of $$(".seg-btn")){
      const on=b.dataset.tab===target;
      b.classList.toggle("active",on);
      b.setAttribute("aria-selected",String(on));
      b.tabIndex=on||(tool&&b.dataset.tab==="play")?0:-1;
    }
    for(const v of $$(".view"))v.classList.toggle("active",v.id===`tab-${target}`);
    const destination=pane||state.activePane[target]||$(".view.active [data-pane]")?.dataset.pane;
    if(destination)showPane(destination);
    window.SolsticeLeonidaCanvas?.setActiveTab?.(target);
    syncAllIndicators();
    if(target==="play"){
      if(!state.running){loadCrashDoctor();loadBenchmarks();}
    }else if(target==="settings"){
      if(!state.settingsDirty&&!state.savingSettings)loadSettings();
    }else if(target==="controls"){
      if(!state.controlsDirty&&!state.savingControls)loadControls();
    }else if(target==="saves"){
      loadSaves();
    }else if(target==="mods"){
      loadMods();loadViceRpf();loadRpf9();
    }else if(target==="benchmark"){
      loadBenchmarks();
    }else if(target==="system"){
      loadHealth(false);loadDebugSwitches();
    }
  }

  function switchSettingsSubTab(sub) {
    state.jump=null;
    state.activeSubTab = sub;
    clearFilters();
    $("#tab-settings").scrollTop=0;
    $$("#settings-subtabs .sub-btn").forEach((b) => {
      const on = b.dataset.sub === sub;
      b.tabIndex=on?0:-1;
      b.classList.toggle("active", on);
      b.setAttribute("aria-selected", String(on));
    });
    $$("#tab-settings .subpanel").forEach((p) => p.classList.toggle("active", p.id === `sub-${sub}`));
    applySettingsFilter();
    requestAnimationFrame(() => syncIndicator("#settings-subtabs", ".sub-btn.active", "#settings-indicator"));
  }

  function setReplacerDrawer(open) {
    state.replacerOpen = open;
    $("#replacer-drawer")?.classList.toggle("open", open);
    $("#replacer-drawer-shell")?.classList.toggle("open", open);
    $("#btn-replacer-toggle")?.setAttribute("aria-expanded", String(open));
  }

  function setCreditsDrawer(open) {
    state.creditsOpen = open;
    $("#credits-drawer")?.classList.toggle("open", open);
    $("#credits-shell")?.classList.toggle("open", open);
    $("#btn-credits-toggle")?.setAttribute("aria-expanded", String(open));
    if (open) loadCredits();
  }

  function initNavigation() {
    $$(".seg-btn").forEach((btn) => btn.addEventListener("click", () => switchTab(btn.dataset.tab)));
    $("#brand-home")?.addEventListener("click", () => switchTab("play"));
    $$("#settings-subtabs .sub-btn").forEach((btn) => {
      btn.addEventListener("click", () => switchSettingsSubTab(btn.dataset.sub));
    });

    if (typeof ResizeObserver !== "undefined") {
      const ro = new ResizeObserver(() => syncAllIndicators());
      if ($("#main-nav")) ro.observe($("#main-nav"));
      if ($("#settings-subtabs")) ro.observe($("#settings-subtabs"));
    }
    window.addEventListener("resize", syncAllIndicators);
    requestAnimationFrame(syncAllIndicators);

    wirePopoverToggle("#btn-hw-popover", "#hw-popover");
    wirePopoverToggle("#btn-folders-popover", "#folders-popover");
    wirePopoverToggle("#btn-theme-popover", "#theme-popover");

    document.addEventListener("click", (e)=>{
      if(!e.target.closest(".popover,[aria-controls$='-popover']"))closeAllPopovers();
    });
    $("#btn-hw-goto-system").addEventListener("click",()=>switchTab("system","health"));
    initWorkspace();

    // Preset tier filter (Reference 4 vs All 11)
    $$("[data-preset-scope]").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.presetScope = btn.dataset.presetScope || "reference";
        $$("[data-preset-scope]").forEach((b) => b.classList.toggle("active", b === btn));
        renderPresets();
      });
    });

    // Collapsible drawers
    $("#btn-replacer-toggle")?.addEventListener("click", () => setReplacerDrawer(!state.replacerOpen));
    $("#btn-credits-toggle")?.addEventListener("click", () => setCreditsDrawer(!state.creditsOpen));

  }

  function shortGpuName(raw) {
    if(!raw || raw.includes("/ DirectX"))return "Graphics card";
    return String(raw)
      .replace(/^AMD Radeon\(TM\)\s*/i, "")
      .replace(/^AMD Radeon\s*/i, "")
      .replace(/^NVIDIA GeForce\s*/i, "")
      .trim();
  }

  function shortSemver(raw) {
    const m = String(raw || "").match(/(\d+\.\d+)/);
    return m ? m[1] : String(raw || "").trim();
  }

  function computeReadinessChecks() {
    const h = state.health || {};
    const gpu = h.gpu || {};
    const pack = h.pack || {};
    const comp = h.components || {};
    const rtv = h.runtime_versions || {};
    const drives = h.drives_free_gb || {};
    const vr = state.vicerpf || {};
    const rpf = state.rpf9 || {};

    const gpuOk = Boolean(gpu.name && !gpu.name.includes("/ DirectX"));
    const drvOk = Boolean(gpu.driver && gpu.driver.toLowerCase() !== "unknown");
    const rebarOk = Boolean(h.rebar_on);
    const exeOk = Boolean(comp.darner_exe)&&comp.game_exe!==false;
    const packOk = Boolean(pack.exists);
    const convOk = Boolean(rtv.converter || comp.shader_converter);
    const vhOk = Boolean(rtv.vicehook || vr.vicehook_dll_present || comp.vicehook);
    const vrpfOk = Boolean(vr.detected || rtv.vicerpf);
    const rpfOk = Number(rpf.valid_rpf9_count) > 0;
    const freeGb = Number(drives.D ?? drives.C ?? 0);
    const diskOk = freeGb >= 10;

    return [
      { label: "DX12 Adapter", val: gpuOk ? shortGpuName(gpu.name) : "Unavailable", ok: gpuOk },
      { label: "GPU Driver", val: drvOk ? gpu.driver : "Unavailable", ok: drvOk },
      { label: "ReBAR / SAM", val: rebarOk ? "Active" : h.native_card?.probing ? "Checking…" : "Not detected", ok: rebarOk },
      { label: "Launch files", val: exeOk?"Ready":comp.darner_exe?"Game executable missing":"Runtime binary missing", ok: exeOk },
      { label: "Shader Pack", val: packOk ? `${pack.profile} · ${pack.size_mb} MB` : "Pending", ok: packOk },
      { label: "DXIL Converter", val: rtv.converter ? `v${rtv.converter}` : "Staged", ok: convOk },
      { label: "ViceHook ASI", val: rtv.vicehook ? `v${rtv.vicehook}` : vhOk ? "Ready" : "Not staged", ok: vhOk },
      { label: "vicerpf Engine", val: vr.version || (vrpfOk ? "v0.17 Ready" : "Missing"), ok: vrpfOk },
      { label: "RPF9 Archives", val: rpf.valid_rpf9_count ? `${rpf.valid_rpf9_count} Retail 9FPR` : state.rpf9 ? "None found" : "Scanning…", ok: rpfOk },
      { label: "Disk & Vault", val: `D: ${drives.D ?? "?"} GB · ${h.saves_count || state.savesData.total_files || 0} saves`, ok: diskOk },
    ];
  }

  async function loadHealth(force = false) {
    try {
      const h = await api(`/api/health${force ? "?force=1" : ""}`);
      state.health = h;
      showDisplayLimit($('[data-field="pic.resolution"]')?.value);
      syncDesktopShellState();
      renderSystemReadiness();
      renderHealthPopover(h);
      renderPlayFacts();
      if (!state.launching && !state.running) renderProcess(h.process);
      updateHeroSummary();
      const gpuShort = shortGpuName(h.gpu?.name);
      if (gpuShort && $("#auto-optimize-label")) {
        $("#auto-optimize-label").textContent = gpuShort==="Graphics card" ? "" : gpuShort;
        $("#btn-auto-optimize").title=`Apply an optimized preset for ${gpuShort} at ${h.gpu?.resolution||"your display resolution"}${h.gpu?.refresh_hz?" · "+h.gpu.refresh_hz+" Hz":""}`;
      }
      if (h.native_card?.probing && !force) {
        setTimeout(() => loadHealth(false), 3000);
      }
    } catch (err) {
      toast(`Health check failed: ${err.message}`, "err");
    }
  }

  function renderSystemReadiness() {
    const h = state.health || {};
    const gpu = h.gpu || {};
    const rtv = h.runtime_versions || {};
    const vr = state.vicerpf || {};
    const probing = Boolean(h.native_card?.probing);

    const checks = computeReadinessChecks();
    const passed = checks.filter((c) => c.ok).length;
    const checking=!state.health || probing || !state.rpf9;
    const allOk=passed===checks.length;
    const issues=checks.filter(c=>!c.ok);
    $("#hw-dot").className=`hw-dot ${checking?"":allOk?"ok":"warn"}`;
    $("#hw-pill-label").textContent=checking?"Checking system…":allOk?"System ready":`${passed}/${checks.length} checks passed`;
    $("#health-title").textContent=checking?"Checking system…":allOk?"System ready":"Review system checks";
    $(".health-card").classList.toggle("is-ok",allOk);
    $("#readiness-score-badge").textContent=`${passed} of ${checks.length} checks passed`;
    const display=String(gpu.resolution||"").replace("x"," × ");
    const info=[
      ["GPU",checks[0].val],
      ["Display",display ? display+(gpu.refresh_hz?` · ${gpu.refresh_hz} Hz`:"") : "Unavailable"],
      ["Video memory",state.vram?`${Number(state.vram.predicted_gib).toFixed(1)} of ${Number(state.vram.total_gib).toFixed(1)} GiB estimated`:"Unavailable"],
      ["Graphics driver",checks[1].val],
    ];
    $("#hardware-overview").innerHTML=info.map(([key,val])=>`<div><span>${key}</span><strong>${esc(val)}</strong></div>`).join("");
    $("#health-issues").innerHTML=checking?"":issues.map(c=>`<div><span>${esc(c.label)}</span><strong>${esc(c.val)}</strong></div>`).join("");

    const grid = $("#system-readiness-grid");
    if (grid) {
      grid.innerHTML = checks
        .map(
          (c) => `
          <div class="ready-check">
            <div class="ready-check-top">
              <span>${esc(c.label)}</span>
              <span class="hw-dot ${c.ok ? "ok" : "warn"}"></span>
            </div>
            <div class="ready-check-val tabular" title="${esc(c.val)}">${esc(c.val)}</div>
          </div>`,
        )
        .join("");
    }
  }

  function renderHealthPopover(h) {
    const gpu = h.gpu || {};
    const pack = h.pack || {};
    const drives = h.drives_free_gb || {};
    const rtv = h.runtime_versions || {};
    const vr = state.vicerpf || {};

    const rows = [
      ["GPU", `${shortGpuName(gpu.name)} (${gpu.resolution || "1080p"}${gpu.refresh_hz ? ` · ${gpu.refresh_hz} Hz` : ""})`, ""],
      ["Driver", gpu.driver || "Unknown", ""],
      ["Native D3D12 / ReBAR", h.rebar_on ? "Active" : "Check BIOS", h.rebar_on ? "ok" : "warn"],
      ["Shader Pack", pack.exists ? `${pack.profile} · ${pack.size_mb} MB` : "Not built", pack.exists ? "ok" : "warn"],
      ["Shader Converter", rtv.converter ? `CONVERTER ${rtv.converter}` : "—", "ok"],
      ["ViceHook", rtv.vicehook ? `v${rtv.vicehook}` : "Not staged", rtv.vicehook ? "ok" : "warn"],
      ["vicerpf", vr.version || (vr.detected ? "Detected" : "Not staged"), vr.detected ? "ok" : "warn"],
      ["Free Space", `D: ${drives.D ?? "?"} GB · C: ${drives.C ?? "?"} GB`, (drives.D || 0) >= 10 ? "ok" : "warn"],
      ["Saved Games", `${h.saves_count || state.savesData.total_files || 0} files protected`, "ok"],
    ];
    const list = $("#hw-popover-list");
    if (list) {
      list.innerHTML = rows
        .map(([k, v, cls]) => `<div class="pop-row"><span class="pop-key">${esc(k)}</span><span class="pop-val ${cls}">${esc(v)}</span></div>`)
        .join("");
    }
  }

  function renderPlayFacts() {
    if (state.health) renderSystemReadiness();
  }

  function renderProcess(proc) {
    if(!proc)return;
    const running=Boolean(proc.running);
    const ended=state.running&&!running;
    state.running=running;
    if(state.health)state.health.process=proc;
    const pending=state.launching&&!running;
    window.SolsticeLeonidaCanvas?.setGameRunning?.(running||pending);
    $("#btn-hero-launch").classList.toggle("hidden",running);
    $("#btn-hero-stop").classList.toggle("hidden",!running);
    $("#btn-launch-options").disabled=pending;
    $("#btn-auto-optimize").disabled=pending||running||Boolean(state.optimizing);
    $("#dock-status-led").classList.toggle("running",running);
    const comp=state.health?.components;
    const missing=comp?.darner_exe===false||comp?.game_exe===false;
    $("#btn-hero-launch").disabled=pending||missing||Boolean(state.optimizing||state.applyingPreset||state.savingSettings||state.savingControls);
    $("#crash-doctor-card").hidden=running||pending;
    $("#btn-crash-heal").disabled=running||pending||Boolean(state.healing);
    $("#btn-restore-confirm").disabled=running||pending||Boolean(state.restoring);
    if($("#preset-dialog").open)refreshPresetButton();
    $("#dock-status-led").classList.toggle("warn",missing&&!running);
    $("#hero-status-line").textContent=running?"In game":pending?"Launching…":missing?"Missing files · Check System":"Ready to launch";
    $("#hero-launch-text").textContent=pending?"Starting…":"PLAY";
    $("#proc-text").textContent=running?`Running · PID ${proc.pid} · ${formatPlaytime(proc.uptime_s)}`:
      proc.last_exit!=null?`Exited (${proc.last_exit})`:"Idle";
    if(ended){loadCrashDoctor();loadBenchmarks();}
    if(state.activeTab==="saves"){
      $("#btn-save-backup").disabled=running||pending||state.backingUp||!state.savesData.total_files;
      for(const button of $$("[data-save-restore],[data-save-import]"))button.disabled=running||pending||state.restoring||state.importing||state.backingUp;
    }
  }

  function updateHeroSummary() {
    const preset=state.presets.find(p=>p.id===state.activePreset);
    $("#hero-summary").textContent=preset?.name||"Custom settings";
    const total=Number(state.vram?.total_gib || state.health?.gpu?.vram_gib || 16);
    $("#preset-active-spec").textContent=`${total.toFixed(1)} GiB VRAM`;
    $("#open-presets").title=preset?`Choose graphics preset · ${PRESET_SHORT[preset.id]||preset.name}`:"Choose graphics preset";
  }

  async function loadCrashDoctor() {
    try {
      const data = await api("/api/crash-doctor");
      state.crashDoctor = data;
      renderCrashDoctor();
    } catch {
      // optional endpoint resilience
    }
  }

  function renderCrashDoctor() {
    const card = $("#crash-doctor-card");
    if (!card) return;
    const latest = state.crashDoctor?.latest;
    const show = Boolean(state.crashDoctor?.has_recent_crash && latest && !latest.dismissed);
    card.classList.toggle("hidden", !show);
    if (!show || !latest) return;

    if ($("#crash-doc-title")) $("#crash-doc-title").textContent = latest.title || "Runtime Exit Diagnostic";
    if ($("#crash-doc-code")) $("#crash-doc-code").textContent = `${latest.kind || "exit"} · ${latest.code ?? ""}`;
    if ($("#crash-doc-summary")) $("#crash-doc-summary").textContent = latest.summary || "";
    $("#crash-doc-rec").textContent=(latest.recommendation || "Apply the recommended recovery settings.").replace(/^Click Heal & Dismiss to /i,"This will ");
    card.title=latest.title||"Crash Doctor";
  }

  async function runCrashDoctorAction(action) {
    if(state.healing)return;
    if(action==="heal"&&(state.running||state.launching||state.savingSettings||state.optimizing||!await mayReplaceDraft()))return;
    state.healing=true;
    $("#btn-crash-heal").disabled=true;
    $("#btn-crash-dismiss").disabled=true;
    try {
      const res = await api("/api/crash-doctor/heal", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ action }),
      });
      $("#crash-dialog").close();
      if (res.crash_doctor) state.crashDoctor = res.crash_doctor;
      else state.crashDoctor.has_recent_crash = false;
      renderCrashDoctor();
      if (action === "heal") {
        if(state.settingsDirty)discardSettingsDraft(false);
        if(state.activeTab==="settings")loadSettings(true);
        toast("Recovery settings applied", "ok");
        loadVramSummary();
        loadPresets();
        loadDebugSwitches();
      }
    } catch (err) {
      toast(`Crash Doctor failed: ${err.message}`, "err");
    }finally{
      state.healing=false;
      $("#btn-crash-heal").disabled=state.running||state.launching;
      $("#btn-crash-dismiss").disabled=false;
    }
  }

  async function runAutoOptimize() {
    if (state.running||state.launching||state.optimizing||state.applyingPreset||state.savingSettings||state.savingControls||state.healing)return;
    if (!await mayReplaceDraft()) return;
    const btn = $("#btn-auto-optimize");
    state.optimizing=true;
    $("#btn-hero-launch").disabled=true;
    $("#open-presets").disabled=true;
    $("#tune-text").textContent="Tuning…";
    if (btn) btn.disabled = true;
    try {
      const res = await api("/api/optimize", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({}),
      });
      if(state.settingsDirty)discardSettingsDraft(false);
      if (res.applied_preset) state.activePreset = res.applied_preset;
      await Promise.all([loadPresets(), loadVramSummary()]);
      if (state.activeTab === "settings") await loadSettings();
      const details=[res.display,res.refresh_hz?`${res.refresh_hz} Hz`:"",res.target_fps_cap?`${res.target_fps_cap} FPS cap`:""].filter(Boolean);
      toast(["Auto-Tune applied",...details].join(" · "),"ok");
    } catch (err) {
      toast(`Auto-Tune failed: ${err.message}`, "err");
    } finally {
      state.optimizing=false;
      $("#open-presets").disabled=false;
      $("#tune-text").textContent="Auto-Tune";
      renderProcess(state.health?.process||{running:state.running});
      if (btn) btn.disabled = state.running || state.launching;
    }
  }

  // ---- Presets with Segmented 16.0 GiB VRAM Fit Bar, Live Launch & Dry-Run ----
  function estimatePresetVramGib(p) {
    if (p.target_vram_gib && Number.isFinite(Number(p.target_vram_gib))) {
      return Number(p.target_vram_gib);
    }
    const pic = p.picture || {};
    const unt = p.untested || {};
    const menu = p.menu || {};
    const eng = p.engine || {};
    const pools = predictVramPoolsFromForm({
      "menu.console_profile": menu.console_profile || "series_x",
      "pic.resolution": pic.resolution || state.health?.gpu?.resolution || "1920x1080",
      "pic.upscaler": pic.upscaler || "fsr",
      "pic.upscaler_mode": pic.upscaler_mode || "quality",
      "pic.frame_generation": pic.frame_generation || "off",
      "pic.ray_tracing": pic.ray_tracing || "hardware",
      "pic.texture_detail": pic.texture_detail || "full",
      "pic.shadow_cascade_res": pic.shadow_cascade_res || "2048",
      "pic.distant_rt_shadows": pic.distant_rt_shadows || "off",
      "pic.draw_distance": pic.draw_distance || "100%",
      "pic.crowd_density": pic.crowd_density || "85%",
      "pic.traffic_density": pic.traffic_density || "85%",
      "unt.texture_streaming_quality": unt.texture_streaming_quality || "ultra",
      "unt.global_illumination_quality": unt.global_illumination_quality || "high",
      "unt.reflection_quality": unt.reflection_quality || "high",
      "unt.bvh_quality": unt.bvh_quality || "medium",
      "unt.rt_directional_shadows": unt.rt_directional_shadows || "low",
      "unt.rt_local_shadows": unt.rt_local_shadows || "low",
      "menu.hdr_bool": menu.hdr === "1",
      "eng.fsr_rtao": eng.fsr_rtao || "off",
      "eng.fsr4_int8": eng.fsr4_int8 !== false,
    });
    const mib = Object.values(pools).reduce((a, b) => a + b, 0);
    return Number((mib / 1024).toFixed(1));
  }

  async function loadPresets() {
    try {
      const data = await api("/api/presets");
      state.presets = data.presets || [];
      state.referenceIds = data.reference_ids || [];
      state.activePreset = data.active_preset || "solstice_ultra_rt";
      renderPresets();
      renderReferencePresetStagers();
      updateHeroSummary();
    } catch (err) {
      toast(`Presets error: ${err.message}`, "err");
    }
  }

  async function mayReplaceDraft() {
    if(!state.settingsDirty)return true;
    const confirmed=await confirmAction("Replace your settings draft?",
      "This will replace the graphics changes you have not applied yet.", "Replace draft");
    return confirmed;
  }

  async function applyPreset(pid) {
    if(!pid||state.applyingPreset||state.running||state.launching||state.optimizing||state.savingSettings||state.savingControls||!await mayReplaceDraft())return;
    state.applyingPreset=true;
    const button=$("#btn-apply-preset");
    button.disabled=true;
    button.textContent="Applying…";
    try {
      const res=await api("/api/presets/apply",{
        method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({preset_id:pid}),
      });
      if(state.settingsDirty)discardSettingsDraft(false);
      state.activePreset=res.preset;
      $("#preset-dialog").close();
      updateHeroSummary();
      await loadVramSummary();
      if(state.activeTab==="settings")await loadSettings();
      toast(`${res.name} applied`,"ok");
    }catch(err){
      toast(`Couldn’t apply preset. ${err.message}`,"err");
    }finally{
      state.applyingPreset=false;
      renderPresets();
    }
  }

  const presetDetails={
    xbox_series_s:["FSR Quality","Low ray tracing"],
    xbox_series_x:["FSR Quality","Stock ray tracing"],
    ps5_pro:["FSR Ultra Quality","Enhanced ray tracing"],
    solstice_ultra_rt:["Native / 85%","2× frame generation"],
  };

  function refreshPresetButton(){
    const button=$("#btn-apply-preset");
    button.disabled=!state.pendingPreset||state.applyingPreset||state.optimizing||state.running||state.launching;
    button.textContent=state.running||state.launching?"Game running":state.applyingPreset?"Applying…":
      state.pendingPreset===state.activePreset?"Reapply preset":"Apply preset";
  }

  function renderPresets(){
    const grid=$("#preset-grid");
    const total=Math.max(1,Number(state.vram?.total_gib||16));
    const list=state.presets.filter(p=>state.presetScope==="all"||p.tier==="reference"||state.referenceIds.includes(p.id));
    $("#preset-count").textContent=state.presets.length;
    for(const b of $$("[data-preset-scope]")){
      b.classList.toggle("active",b.dataset.presetScope===state.presetScope);
      b.setAttribute("aria-pressed",String(b.dataset.presetScope===state.presetScope));
    }
    const focus=document.activeElement?.dataset.preset;
    if(!list.some(p=>p.id===state.pendingPreset))state.pendingPreset=null;
    grid.innerHTML=list.map(p=>{
      const current=p.id===state.activePreset;
      const selected=p.id===state.pendingPreset;
      const estimate=estimatePresetVramGib(p);
      const ratio=estimate/total;
      const lit=Math.min(16,Math.max(0,Math.round(ratio*16)));
      const description=presetDetails[p.id]?.join(" · ")||PRESET_SHORT[p.id]||p.badge||"";
      return `<button type="button" class="preset-card ${selected?"active":""}" data-preset="${esc(p.id)}"
        aria-pressed="${selected}" title="${esc(PRESET_SHORT[p.id]||description)}">
          <span class="preset-line"><strong>${esc(p.name)}</strong>${current?'<span class="current-label">In use</span>':""}
            <span class="preset-pick">${selected?icon("check"):""}</span></span>
          <span class="preset-short">${esc(description)}</span>
          <span class="preset-estimate"><span>Estimated VRAM</span><span>${estimate.toFixed(1)} GiB</span></span>
          <span class="preset-seg-bar ${ratio>.93?"high":ratio>=.82?"caution":""}" aria-hidden="true">${Array.from({length:16},(_,i)=>`<i class="${i<lit?"on":""}"></i>`).join("")}</span>
        </button>`;
    }).join("");
    if(focus)grid.querySelector(`[data-preset="${CSS.escape(focus)}"]`)?.focus({preventScroll:true});
    refreshPresetButton();
    grid.querySelectorAll("button").forEach(card=>card.addEventListener("click",()=>{
      state.pendingPreset=card.dataset.preset;
      renderPresets();
    }));
  }

  async function runDryRunPreview() {
    closeAllPopovers();
    const dialog=$("#dry-run-shell");
    $("#dry-run-panel").textContent="Preparing preview…";
    if(!dialog.open)dialog.showModal();
    try {
      const res = await api("/api/launch", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({dry_run:true}),
      });
      const panel = $("#dry-run-panel");
      const shell = $("#dry-run-shell");
      if (!panel || !shell) return;
      const envEntries = Object.entries(res.env || {});
      const warnHtml = (res.warnings || []).length
        ? `<div class="muted-sm" style="color:var(--coral);margin-bottom:8px">${esc(res.warnings.join(" · "))}</div>`
        : "";
      const command=(res.command||[]).map(s=>/\s/.test(s)?`"${s}"`:s).join(" ");
      panel.innerHTML=`
        <div class="preview-heading">
          <strong>${esc(res.preset_name||res.preset)}</strong>
          <span class="tag ${res.ready?"mint":"coral"}">${res.ready?"Files found":"Check files"}</span>
        </div>
        ${warnHtml}
        <details class="extra-rows"><summary>Launch command</summary>
          <pre class="dry-run-cmd">${esc(command)}</pre>
        </details>
        <details class="extra-rows"><summary>Environment variables (${envEntries.length})</summary>
          <dl class="env-list">
            ${envEntries.map(([key,value])=>`<div><dt>${esc(key)}</dt><dd>${esc(value)}</dd></div>`).join("")}
          </dl>
        </details>`;
    } catch (err) {
      $("#dry-run-panel").textContent=`Couldn’t generate the preview. ${err.message}`;
    }
  }

  async function launchGame() {
    if(state.health?.components?.darner_exe===false||state.health?.components?.game_exe===false){
      switchTab("system","health");return;
    }
    if(state.launching||state.running||state.optimizing||state.applyingPreset||state.savingSettings||
      state.savingControls||state.healing||state.restoring||state.importing||state.backingUp)return;
    if((state.settingsDirty||state.controlsDirty) && !await confirmAction(
      "Play with saved settings?", "Your changes are still a draft. They will stay here while you play.", "Play now"))return;
    $("#toast-stack").replaceChildren();
    state.launching=true;
    renderProcess({running:false});
    let status;
    try {
      const res=await api("/api/launch",{
        method:"POST",headers:{"Content-Type":"application/json"},body:"{}",
      });
      status=res.status;
    }catch(err){
      toast(`Launch failed. ${err.message}`,"err");
    }finally{
      state.launching=false;
      renderProcess(status||{running:false});
    }
  }

  async function stopGame() {
    if(!state.running||!await confirmAction("Stop the game?", "Any unsaved progress may be lost.", "Stop game"))return;
    try {
      const res = await api("/api/stop", { method: "POST" });
      renderProcess(res.status);
      toast("Stop signal sent", "info");
    } catch (err) {
      toast(`Stop failed: ${err.message}`, "err");
    }
  }

  // ---- Benchmark View: Career KPIs & Custom SVG FPS + 1% Low Chart ----
  async function loadBenchmarks() {
    try {
      const data = await api("/api/benchmarks");
      state.benchmarks = data;
      const runs = data.runs || [];
      if (!state.selectedRunId && runs.length) {
        state.selectedRunId = runs[0].id;
      }
      renderBenchmarks();
    } catch {
      renderBenchmarks();
    }
  }

  function buildFpsCurveSvg(samples) {
    const values=(samples||[]).map(Number).filter(Number.isFinite);
    if(values.length<2)return '<div class="empty-state">This session has too few samples to plot.</div>';
    const lo=Math.min(...values),hi=Math.max(...values);
    const step=Math.max(5,Math.ceil((hi-lo)/20)*5);
    const floor=Math.max(0,Math.floor(lo/step)*step-step);
    const ceiling=Math.ceil(hi/step)*step+step;
    const rows=[];
    const y=v=>154-(v-floor)*139/(ceiling-floor);
    const x=i=>39+i*625/(values.length-1);
    for(let v=floor;v<=ceiling;v+=step){
      rows.push(`<line x1="39" x2="664" y1="${y(v)}" y2="${y(v)}" stroke="var(--border)" stroke-dasharray="4 5"/>
        <text x="23" y="${y(v)+4}" text-anchor="end">${v}</text>`);
    }
    const pts=values.map((v,i)=>`${x(i).toFixed(1)},${y(v).toFixed(1)}`).join(" ");
    return `<svg class="run-curve" viewBox="0 0 680 177" role="img" aria-label="${values.length} samples. Minimum ${lo.toFixed(1)} and peak ${hi.toFixed(1)} FPS.">
      <defs><linearGradient id="plot-fill" x1="0" y1="0" x2="0" y2="1">
        <stop stop-color="var(--gold)" stop-opacity=".25"/><stop offset="1" stop-color="var(--gold)" stop-opacity=".015"/>
      </linearGradient></defs>
      ${rows.join("")}
      <path fill="url(#plot-fill)" d="M39 154 L${pts} L664 154Z"/>
      <polyline points="${pts}" fill="none" stroke="var(--gold)" stroke-width="2.2" stroke-linejoin="round" stroke-linecap="round"/>
      ${values.map((v,i)=>`<circle cx="${x(i)}" cy="${y(v)}" r="${values.length<20?3.6:1.2}"><title>Sample ${i+1} · ${v.toFixed(1)} FPS</title></circle>`).join("")}
      <text x="39" y="173">Start</text><text x="664" y="173" text-anchor="end">End</text>
    </svg>`;
  }

  function renderBenchmarks() {
    const b=state.benchmarks||{}, runs=b.runs||[];
    const time=formatPlaytime(b.total_playtime_seconds);
    const best=Number(b.best_avg_fps||0);
    const fps=v=>Number(v)>0?`${Number(v).toFixed(1)} FPS`:"—";
    $("#hero-playtime-pill").textContent=`${time} played`;
    $("#hero-bestfps-pill").textContent=best>0?`Best avg. ${best.toFixed(0)} FPS`:"Benchmarks";
    $("#open-session").classList.toggle("hidden",!b.total_playtime_seconds&&!best);
    $("#bench-kpi-playtime").textContent=time;
    $("#bench-kpi-sessions").textContent=String(b.total_sessions||runs.length);
    $("#bench-kpi-bestfps").textContent=fps(best);
    const root=$("#benchmark-chart-root");
    if(!runs.length){
      root.innerHTML=`<div class="empty-state">${icon("activity")}Play a session to see frame rates and pacing here.</div>`;
      return;
    }
    const run=runs.find(r=>r.id===state.selectedRunId)||runs[0];
    state.selectedRunId=run.id;
    const fmt=(value,suffix,precision=1)=>Number(value)>0?`${Number(value).toFixed(precision)} ${suffix}`:"—";
    const max=Math.max(1,...runs.flatMap(r=>[Number(r.avg_fps||0),Number(r.p1_low_fps||0)]));
    const quality=[run.resolution,run.upscaler,run.frame_gen&&run.frame_gen!=="off"?run.frame_gen+" FG":null].filter(Boolean);
    const name=r=>formatIsoShort(r.started_iso);
    const bar=(value,tone)=>`<span class="bench-bar-line">
      <span class="bench-bar-track"><span class="bench-bar-fill ${tone}" style="width:${100*(Number(value)||0)/max}%"></span></span>
      <span>${Number(value)>0?Number(value).toFixed(1):"—"}</span></span>`;
    root.innerHTML=`<div class="run-heading"><h2>Frame rate</h2>
      <select id="run-select" class="select" aria-label="Session">${runs.map((r,i)=>`<option value="${esc(r.id)}" ${r===run?"selected":""}>${i===0?"Latest · ":""}${esc(name(r))} · ${esc(formatPlaytime(r.duration_seconds))}</option>`).join("")}</select>
    </div>
    <div class="run-context"><span>${esc(quality.join(" · "))}</span>${run.clean_exit===false?'<span class="interrupted">Interrupted</span>':""}</div>
    <div class="run-metrics"><span>Average <strong>${fps(run.avg_fps)}</strong></span><span>1% low <strong>${fps(run.p1_low_fps)}</strong></span></div>
    ${buildFpsCurveSvg(run.fps_samples)}
    <details class="extra-rows"><summary>Frame times and memory</summary>
      <div class="run-values"><span>Median <b>${fmt(run.median_ms,"ms",2)}</b></span>
      <span>99th percentile <b>${fmt(run.p99_ms,"ms",2)}</b></span>
      <span>Peak VRAM <b>${fmt(run.vram_peak_mib/1024,"GiB",2)}</b></span></div>
    </details>
    <details class="extra-rows" id="compare-runs"><summary>Compare sessions (${runs.length})</summary>
      <div class="run-table"><div class="compare-head"><span>Session</span><span>Average FPS</span><span>1% low FPS</span></div>
        ${runs.map(r=>`<button class="compare-run ${r===run?"active":""}" data-bench-run="${esc(r.id)}" type="button" aria-pressed="${r===run}">
          <span>${esc(name(r))}<small>${esc([r.resolution,r.upscaler].filter(Boolean).join(" · "))}</small></span>
          ${bar(r.avg_fps,"avg")}${bar(r.p1_low_fps,"low")}</button>`).join("")}
      </div>
    </details>`;
    const select=id=>{
      state.selectedRunId=id;
      renderBenchmarks();
      $("#tab-benchmark").scrollTop=0;
      $("#run-select").focus({preventScroll:true});
    };
    $("#run-select").addEventListener("change",e=>select(e.target.value));
    for(const btn of $$("[data-bench-run]"))btn.addEventListener("click",()=>select(btn.dataset.benchRun));
  }

  // ---- GPU Pass Telemetry ----

  function passColorClass(name) {
    const n = String(name || "").toLowerCase();
    if (n.includes("rtgi") || n.includes("bvh") || n.includes("shadow") || n.includes("refl") || n.includes("ray")) return "rt";
    if (n.includes("gbuffer") || n.includes("geom") || n.includes("light") || n.includes("skin")) return "geo";
    if (n.includes("fsr") || n.includes("post") || n.includes("upscale") || n.includes("water")) return "post";
    return "other";
  }

  function renderSparklineSvg(values) {
    if (!values || values.length < 2) return "";
    const w = 240;
    const h = 30;
    const min = Math.min(...values);
    const max = Math.max(...values);
    const span = Math.max(1, max - min);
    const pts = values
      .map((v, idx) => {
        const x = (idx / (values.length - 1)) * (w - 4) + 2;
        const y = h - 4 - ((v - min) / span) * (h - 8);
        return `${x.toFixed(1)},${y.toFixed(1)}`;
      })
      .join(" ");
    return `
      <div class="tele-spark-wrap">
        <div class="muted-sm tabular">Recent Host FPS (${values.length} samples · min ${min.toFixed(1)} · max ${max.toFixed(1)})</div>
        <svg class="tele-spark-svg" viewBox="0 0 ${w} ${h}" aria-label="Host FPS sparkline">
          <polyline fill="none" stroke="var(--ice)" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" points="${pts}" />
        </svg>
      </div>`;
  }

  async function loadTelemetry() {
    try {
      const data = await api("/api/telemetry");
      state.telemetry = data;
      renderTelemetry(data);
      updateHeroSummary();
    } catch {
      // silent when logs directory does not exist yet
    }
  }

  function renderTelemetry(t) {
    const root = $("#gpu-telemetry-root");
    const srcEl = $("#telemetry-source-label");
    if (!root) return;
    if (t && t.available) {
      if (srcEl) {
        srcEl.textContent=`${Number(t.frames||0)} frames sampled`;
      }

      const passes = t.passes || [];
      const maxPct = Math.max(10, ...passes.map((p) => Number(p.pct || 0)));
      const host = t.host_fps;
      const gfxQ = t.gfx_queue;
      const aceQ = t.ace_queue;
      const acePasses = t.ace_passes || [];
      const aceMaxPct = Math.max(10, ...acePasses.map((p) => Number(p.pct || 0)));
      const aceBlock = acePasses.length
        ? `
          <div class="rpf9-subhead tabular" style="margin:6px 0 0">
            ACE Async Compute Queue${aceQ ? ` · busy ${Number(aceQ.busy_ms).toFixed(2)} ms · idle ${Number(aceQ.idle_pct).toFixed(1)}%` : ""}
          </div>
          <div class="tele-bars">
            ${acePasses
              .map((p) => {
                const bw = Math.max(2, Math.min(100, (Number(p.pct || 0) / aceMaxPct) * 100));
                return `
                  <div class="tele-row tabular">
                    <span class="tele-rank">${String(p.rank).padStart(2, "0")}</span>
                    <span class="tele-name" title="${esc(p.name)}">${esc(p.name)}</span>
                    <div class="tele-track"><div class="tele-fill geo" style="width:${bw.toFixed(1)}%"></div></div>
                    <span class="tele-ms">${Number(p.ms).toFixed(3)} ms</span>
                    <span class="tele-pct">${Number(p.pct).toFixed(1)}%</span>
                    <span class="tele-calls">${Number(p.calls).toFixed(1)}/f</span>
                  </div>`;
              })
              .join("")}
          </div>`
        : "";

      root.innerHTML = `
        <div class="tele-kpi-row">
          <div class="tele-kpi">
            <div class="tele-kpi-lbl">Total GPU Time</div>
            <div class="tele-kpi-val gold">${Number(t.total_ms).toFixed(2)} ms</div>
            <div class="tele-kpi-sub">${gfxQ ? `busy ${Number(gfxQ.busy_ms).toFixed(2)} / span ${Number(gfxQ.span_ms).toFixed(2)} ms` : `avg over ${t.frames} frames`}</div>
          </div>
          <div class="tele-kpi">
            <div class="tele-kpi-lbl">GPU Ceiling</div>
            <div class="tele-kpi-val">${Number(t.estimated_gpu_fps).toFixed(1)} FPS</div>
            <div class="tele-kpi-sub">1000 / GPU ms</div>
          </div>
          <div class="tele-kpi">
            <div class="tele-kpi-lbl">Host Frame Rate</div>
            <div class="tele-kpi-val ice">${host ? `${Number(host.fps).toFixed(1)} FPS` : "—"}</div>
            <div class="tele-kpi-sub">${host ? `${Number(host.frame_ms).toFixed(1)} ms · ${host.draws.toLocaleString()} draws` : "No live host sample"}</div>
          </div>
          <div class="tele-kpi">
            <div class="tele-kpi-lbl">Top Pass</div>
            <div class="tele-kpi-val">${passes[0] ? `${Number(passes[0].ms).toFixed(2)} ms` : "—"}</div>
            <div class="tele-kpi-sub">${passes[0] ? esc(passes[0].name) : "—"}</div>
          </div>
        </div>
        <div class="tele-bars">
          ${passes
            .map((p) => {
              const barWidth = Math.max(2, Math.min(100, (Number(p.pct || 0) / maxPct) * 100));
              const cls = passColorClass(p.name);
              return `
                <div class="tele-row tabular">
                  <span class="tele-rank">${String(p.rank).padStart(2, "0")}</span>
                  <span class="tele-name" title="${esc(p.name)}">${esc(p.name)}</span>
                  <div class="tele-track"><div class="tele-fill ${cls}" style="width:${barWidth.toFixed(1)}%"></div></div>
                  <span class="tele-ms">${Number(p.ms).toFixed(3)} ms</span>
                  <span class="tele-pct">${Number(p.pct).toFixed(1)}%</span>
                  <span class="tele-calls">${Number(p.calls).toFixed(1)}/f</span>
                </div>`;
            })
            .join("")}
        </div>
        ${aceBlock}
        ${renderSparklineSvg(t.fps_history || [])}
      `;
    } else {
      if (srcEl) srcEl.textContent = "No GPU profile capture in logs yet";
      root.innerHTML = `
        <div class="empty-state">
          <div>No GPU timings recorded. Turn on the GPU pass profiler before a session.</div>
          <div style="margin-top:10px">
            <button class="btn subtle sm" id="btn-jump-gpu-prof" type="button">Open GPU pass profiler</button>
          </div>
        </div>
        ${renderSparklineSvg((t && t.fps_history) || [])}
      `;
      $("#btn-jump-gpu-prof")?.addEventListener("click", () => {
        jumpToSetting("eng.gpu_profile");
      });
    }
  }

  // ---- Logs SSE ----
  function renderLogs() {
    const box = $("#log-box");
    if (!box) return;
    box.textContent = state.logLines.length ? state.logLines.join("\n") : "No log lines yet.";
    box.scrollTop = box.scrollHeight;
  }

  function connectLogsSSE() {
    if (state.sse) state.sse.close();
    const sse = new EventSource("/api/logs/stream");
    state.sse = sse;
    sse.addEventListener("init", (e) => {
      const d = JSON.parse(e.data);
      state.logLines = d.lines || [];
      if(state.activeTab==="system"&&state.activePane.system==="logs")renderLogs();
      renderProcess(d.status);
    });
    sse.addEventListener("log", (e) => {
      const d = JSON.parse(e.data);
      const incoming = d.lines || [];
      state.logLines.push(...incoming);
      if (state.logLines.length > 600) state.logLines = state.logLines.slice(-600);
      if(state.activeTab==="system"&&state.activePane.system==="logs")renderLogs();
      renderProcess(d.status);
      if (state.activeTab==="benchmark"&&state.activePane.benchmark==="gpu"&&incoming.some((ln) => ln.includes("SOLSTICE GPU PASS BREAKDOWN"))) {
        loadTelemetry();
      }
    });
    sse.addEventListener("ping", (e) => {
      renderProcess(JSON.parse(e.data).status);
    });
  }

  // ---- F11 Forensics ----
  async function loadCaptures() {
    try {
      const data = await api("/api/captures");
      state.captures = data.captures || [];
      if (!state.selectedBurst && state.captures.length) {
        state.selectedBurst = state.captures[0].id;
        state.selectedFrameIdx = 0;
      }
      renderForensics();
      updateHeroSummary();
    } catch {
      // silent if captures dir missing
    }
  }

  function renderForensics() {
    const root = $("#forensics-root");
    if (!root) return;
    if (!state.captures.length) {
      root.innerHTML = `<div class="empty-state">No F11 burst captures found yet. Press <kbd>F11</kbd> in-game to record a 12-frame diagnostic burst.</div>`;
      return;
    }
    const burst = state.captures.find((b) => b.id === state.selectedBurst) || state.captures[0];
    state.selectedBurst = burst.id;
    const frames = burst.frames || [];
    const idx = Math.min(state.selectedFrameIdx, Math.max(0, frames.length - 1));
    state.selectedFrameIdx = idx;
    const fMeta = (burst.frames_meta || [])[idx] || {};
    const bisectEntries = Object.entries(burst.bisect || {});

    root.innerHTML = `
      <div class="forensics-controls">
        <select id="burst-select" aria-label="Capture burst" class="select" style="max-width:260px">
          ${state.captures.map((b) => `<option value="${esc(b.id)}" ${b.id === burst.id ? "selected" : ""}>${esc(b.id)} (${b.frame_count}f)</option>`).join("")}
        </select>
        <span class="tag tabular ${(burst.flagged_frames || []).length ? "gold" : "mint"}">${(burst.flagged_frames || []).length} flagged</span>
        <span class="muted-sm tabular">max jump ${Number(burst.max_pair_jump || 0).toFixed(5)}</span>
      </div>
      <div class="forensics-stage">
        <div class="forensics-img-box">
          ${burst.has_heatmap ? `<img src="/api/captures/${esc(burst.id)}/jumpiness_heatmap.png" alt="Jumpiness heatmap" />` : `<div class="empty-state">No heatmap</div>`}
          <div class="forensics-caption tabular"><span>jumpiness_heatmap.png</span><span>flash ${Number(burst.max_flash_jump || 0).toFixed(4)}</span></div>
        </div>
        <div class="forensics-img-box">
          ${frames[idx] ? `<img id="burst-frame-img" src="/api/captures/${esc(burst.id)}/${esc(frames[idx])}" alt="Frame" />` : `<div class="empty-state">No frames</div>`}
          <div class="forensics-caption tabular">
            <span id="burst-frame-name">${esc(frames[idx] || "—")}</span>
            <span id="burst-frame-stats">${fMeta.dt_ms ? `${Number(fMeta.dt_ms).toFixed(1)} ms` : ""}</span>
          </div>
        </div>
      </div>
      ${frames.length > 1 ? `
        <div class="scrubber-row tabular">
          <span class="muted-sm">Frame</span>
          <input type="range" aria-label="Frame number" id="frame-scrubber" min="0" max="${frames.length - 1}" value="${idx}" />
          <span class="muted-sm" id="scrubber-label">${idx + 1} / ${frames.length}</span>
        </div>` : ""}
      <details class="expandable" ${bisectEntries.length?"":"hidden"}><summary>Capture settings</summary>
      <div class="bisect-pills">
        ${bisectEntries.map(([k, v]) => `<span class="bisect-pill ${v ? "on" : ""}">${esc(k)}</span>`).join("")}
      </div></details>
    `;

    $("#burst-select")?.addEventListener("change", (e) => {
      state.selectedBurst = e.target.value;
      state.selectedFrameIdx = 0;
      renderForensics();
    });

    $("#frame-scrubber")?.addEventListener("input", (e) => {
      state.selectedFrameIdx = Number(e.target.value);
      const fm = (burst.frames_meta || [])[state.selectedFrameIdx] || {};
      const fname = frames[state.selectedFrameIdx];
      const img = $("#burst-frame-img");
      if (img && fname) img.src = `/api/captures/${encodeURIComponent(burst.id)}/${encodeURIComponent(fname)}`;
      if ($("#burst-frame-name")) $("#burst-frame-name").textContent = fname || "—";
      if ($("#scrubber-label")) $("#scrubber-label").textContent = `${state.selectedFrameIdx + 1} / ${frames.length}`;
      if ($("#burst-frame-stats")) $("#burst-frame-stats").textContent = fm.dt_ms ? `${Number(fm.dt_ms).toFixed(1)} ms` : "";
    });
  }

  // ---- Controls & Camera Studio (/api/controls) ----
  function discardControls() {
    if(!state.controlsSaved)return;
    state.controlsData=structuredClone(state.controlsSaved);
    state.controlsDirty=false;
    $("#controls-dirty-tag").classList.add("hidden");
    $("#nav-controls-dot").classList.add("hidden");
    renderControlsView();
  }

  async function loadControls() {
    const request=state.requestEpoch.controls=Symbol();
    try {
      const res = await api("/api/controls");
      if(request!==state.requestEpoch.controls||state.controlsDirty)return;
      state.controlsData = {
        controls: { ...DEFAULT_CONTROLS_STATE.controls, ...(res.controls || {}) },
        camera: { ...DEFAULT_CONTROLS_STATE.camera, ...(res.camera || {}) },
        shortcuts: (res.shortcuts && res.shortcuts.length) ? res.shortcuts : DEFAULT_CONTROLS_STATE.shortcuts,
      };
    } catch(err) {
      toast("Couldn’t load controls. "+err.message,"err");
      return;
    }
    state.controlsSaved=structuredClone(state.controlsData);
    $("#nav-controls-dot").classList.add("hidden");
    state.controlsDirty = false;
    $("#controls-dirty-tag")?.classList.add("hidden");
    renderControlsView();
    focusJumpTarget("controls");
  }

  function isTruthyFlag(val) {
    if (typeof val === "boolean") return val;
    const s = String(val ?? "").trim().toLowerCase();
    return s === "1" || s === "true" || s === "on" || s === "yes";
  }

  function parseOffsetFov(raw, def = 10) {
    const s = String(raw ?? "").trim();
    if (!s || s === "0" || s === "stock" || s === "default") return 0;
    const n = parseInt(s.replace("+", ""), 10);
    return Number.isFinite(n) ? Math.max(0, Math.min(125, n)) : def;
  }

  function parseAbsFirstPersonFov(raw) {
    const n = parseInt(String(raw ?? "0").trim(), 10);
    if (!Number.isFinite(n) || n < 55) return 54;
    return Math.min(125, n);
  }

  function formatOffsetDeg(num) {
    const n = Math.round(Number(num || 0));
    return n <= 0 ? "Stock" : n>=55 ? `${n}°` : `+${n}°`;
  }

  function formatAbsFirstPersonDeg(num) {
    const n = Math.round(Number(num || 54));
    return n < 55 ? "Stock" : `${n}°`;
  }

  function ctrlSliderRow(scope, key, label, sub, min, max, step, val, fmtFn) {
    const numVal = Number(val ?? min);
    if(["third_person_fov","vehicle_fov"].includes(key) && numVal>=55){
      min=55;max=125;
    }
    return `
      <div class="ctrl-row">
        <div>
          <div class="set-title">${esc(label)}</div>
          <div class="set-key">${esc(sub)}</div>
        </div>
        <div class="ctrl-slider-wrap">
          <input type="range" class="ctrl-range" aria-label="${esc(label)}" title="${esc(sub)}" data-ctrl-scope="${esc(scope)}" data-ctrl-key="${esc(key)}" min="${min}" max="${max}" step="${step}" value="${numVal}" />
          <span class="ctrl-val-pill tabular" data-ctrl-readout="${esc(scope)}.${esc(key)}">${esc(fmtFn(numVal))}</span>
        </div>
      </div>`;
  }

  function ctrlSwitchRow(scope, key, label, sub, checked) {
    return `
      <div class="ctrl-row">
        <div>
          <div class="set-title">${esc(label)}</div>
          <div class="set-key">${esc(sub)}</div>
        </div>
        <label class="switch">
          <input type="checkbox" aria-label="${esc(label)}" title="${esc(sub)}" data-ctrl-scope="${esc(scope)}" data-ctrl-key="${esc(key)}" ${checked ? "checked" : ""} />
          <span class="slider"></span>
        </label>
      </div>`;
  }

  function ctrlSelectRow(scope, key, label, sub, options, val) {
    const cur = String(val ?? "");
    const full = options.some(([v]) => String(v) === cur) || !cur ? options : [...options, [cur, cur]];
    return `
      <div class="ctrl-row">
        <div>
          <div class="set-title">${esc(label)}</div>
          <div class="set-key">${esc(sub)}</div>
        </div>
        <select class="select" style="width:210px" aria-label="${esc(label)}" title="${esc(sub)}" data-ctrl-scope="${esc(scope)}" data-ctrl-key="${esc(key)}">
          ${full.map(([v, lbl]) => `<option value="${esc(v)}" ${String(v) === cur ? "selected" : ""}>${esc(lbl)}</option>`).join("")}
        </select>
      </div>`;
  }

  function syncControlChanges(){
    let changed=0;
    for (const input of $$("[data-ctrl-key]")){
      const {ctrlScope:scope,ctrlKey:key}=input.dataset;
      const saved=state.controlsSaved?.[scope]?.[key];
      const current=state.controlsData[scope][key];
      const modified=input.type==="range"?Number(saved)!==Number(current):
        input.type==="checkbox"?isTruthyFlag(saved)!==isTruthyFlag(current):String(saved)!==String(current);
      input.closest(".ctrl-row").classList.toggle("modified",modified);
      if(modified)changed++;
      if(input.type==="range"){
        const value=(Number(input.value)-Number(input.min))*100/(Number(input.max)-Number(input.min));
        input.style.setProperty("--position",value+"%");
        input.setAttribute("aria-valuetext",input.nextElementSibling.textContent);
      }
    }
    const cam=state.controlsData.camera;
    $("#stock-fov").disabled=["third_person_fov","vehicle_fov","first_person_vehicle_fov","vehicle_speed_fov"].every(key=>Number(cam[key])===0);
    const firstChange=changed&&!state.controlsDirty;
    state.controlsDirty=changed>0;
    $("#controls-dirty-tag").classList.toggle("hidden",!changed);
    $("#nav-controls-dot").classList.toggle("hidden",!changed);
    if(firstChange)revealEditedRow($("#controls-dirty-tag"));
    $("#control-changes").textContent=`${changed} unsaved change${changed===1?"":"s"}`;
  }

  function renderControlsView() {
    const expanded=new Set($$("#tab-controls [data-panel]:has(details[open])").map(p=>p.dataset.panel));
    const c = state.controlsData.controls || {};
    const cam = state.controlsData.camera || {};
    const shortcuts = state.controlsData.shortcuts || [];

    const mouseEl = $("#controls-mouse-body");
    if (mouseEl) {
      mouseEl.innerHTML = [
        ctrlSwitchRow("controls", "mouse_linear_look", "Linear mouse look (1:1)", "Bypass console response curve & acceleration", isTruthyFlag(c.mouse_linear_look)),
        ctrlSliderRow("controls", "sensitivity", "Look sensitivity", "controls.sensitivity", 0.05, 5, 0.05, Number(c.sensitivity ?? 1.0), (v) => `${v.toFixed(2)}x`),
        ctrlSliderRow("controls", "aim_sensitivity", "Aim down sights", "Fine iron-sight & red-dot precision", 0.05, 5, 0.05, Number(c.aim_sensitivity ?? 0.7), (v) => `${v.toFixed(2)}x`),
        ctrlSliderRow("controls", "scope_sensitivity", "Scope sensitivity", "Long-range magnified optic scale", 0.05, 5, 0.05, Number(c.scope_sensitivity ?? 0.5), (v) => `${v.toFixed(2)}x`),
        ctrlSliderRow("controls", "vehicle_sensitivity", "Vehicle camera", "Driving & aircraft orbit look", 0.05, 5, 0.05, Number(c.vehicle_sensitivity ?? 1.0), (v) => `${v.toFixed(2)}x`),
        ctrlSliderRow("controls", "vertical_sensitivity", "Vertical sensitivity", "FrameWarp-synced pitch ratio", 0.1, 5, 0.05, Number(c.vertical_sensitivity ?? 1.0), (v) => `${v.toFixed(2)}x`),
        ctrlSliderRow("controls", "tk_wheel_sensitivity", "Weapon and radio wheel", "Radial flick selection threshold", 0.05, 5, 0.05, Number(c.tk_wheel_sensitivity ?? 1.0), (v) => `${v.toFixed(2)}x`),
        ctrlSliderRow("controls", "phone_navigation_sensitivity", "Phone and menu cursor", "In-game phone & pause menu pointer", 0, 5, 0.05, Number(c.phone_navigation_sensitivity ?? 1.0), (v) => `${v.toFixed(2)}x`),
        ctrlSwitchRow("controls", "zoom_scale", "Adjust sensitivity when zooming", "Scale aim speed smoothly by active zoom FOV", isTruthyFlag(c.zoom_scale)),
        ctrlSwitchRow("controls", "invert_y", "Invert vertical look", "Flip mouse pitch axis", isTruthyFlag(c.invert_y)),
        ctrlSelectRow("controls", "lmb_melee", "Unarmed left click", "Left-click attack when unarmed", [["1", "Enabled (Context Melee)"], ["b", "Force B Melee"], ["x", "Force X Attack"], ["0", "Disabled"]], String(c.lmb_melee ?? "1")),
      ].join("");
    }

    const camEl = $("#controls-camera-body");
    if (camEl) {
      camEl.innerHTML = [
        ctrlSelectRow("camera", "pc_controls", "Input mode", "menu_style.pc_controls", [["truekeys", "TrueKeys Native KBM"], ["darner", "Solstice Built-in"], ["auto", "Auto-Detect"], ["pad", "Gamepad Only"]], cam.pc_controls || "truekeys"),
        ctrlSelectRow("camera", "prompts", "Button prompts", "On-screen prompt icons", [["auto", "Auto-Switch (KBM / Pad)"], ["keys", "Keyboard & Mouse Keys"], ["xbox", "Xbox Series X|S"], ["playstation", "PlayStation DualSense"]], cam.prompts || "auto"),
        ctrlSwitchRow("camera", "native_first_person", "First-person view", "Enable cockpit & on-foot 1P toggle", isTruthyFlag(cam.native_first_person)),
        ctrlSelectRow("controls", "vehicle_auto_center", "Center vehicle camera", "Orbit camera recentering while driving", [["1", "Enabled"], ["auto", "Auto (Gamepad Only)"], ["0", "Off (Pure 1:1 Mouse Orbit)"]], String(c.vehicle_auto_center ?? "1")),
        ctrlSliderRow("camera", "third_person_fov", "On foot", "DARNER_THIRD_PERSON_FOV (+0..+35°)", 0, 35, 1, parseOffsetFov(cam.third_person_fov, 10), formatOffsetDeg),
        ctrlSliderRow("camera", "vehicle_fov", "In vehicle", "DARNER_VEHICLE_FOV (+0..+35°)", 0, 35, 1, parseOffsetFov(cam.vehicle_fov, 18), formatOffsetDeg),
        ctrlSliderRow("camera", "first_person_vehicle_fov", "Cockpit and hood", "Stock (0) or 55°–125° absolute", 54, 125, 1, parseAbsFirstPersonFov(cam.first_person_vehicle_fov), formatAbsFirstPersonDeg),
        ctrlSliderRow("camera", "vehicle_speed_fov", "Speed effect", "DARNER_VEHICLE_SPEED_FOV (0–10)", 0, 10, 1, Number(cam.vehicle_speed_fov ?? 6), (v) => `${Math.round(v)}`),
      ].join("");
    }

    const drvEl = $("#controls-driving-body");
    if (drvEl) {
      drvEl.innerHTML = [
        ctrlSliderRow("controls", "rt_strength", "Throttle limit (RT or W)", "Modulate wheelspin on launch", 10, 100, 1, Number(c.rt_strength ?? 100), (v) => `${Math.round(v)}%`),
        ctrlSliderRow("controls", "lt_strength", "Brake limit (LT or S)", "Prevent lockup under threshold braking", 10, 100, 1, Number(c.lt_strength ?? 100), (v) => `${Math.round(v)}%`),
        ctrlSliderRow("controls", "tk_steer_ramp_ms", "Steering ramp", "Smooth A/D progressive lock time", 0, 1000, 5, Number(c.tk_steer_ramp_ms ?? 120), (v) => `${Math.round(v)} ms`),
        ctrlSliderRow("controls", "tk_walk_scale", "Walking speed", "Caps Lock precision walk pace", 0.1, 1, 0.01, Number(c.tk_walk_scale ?? 0.38), (v) => `${Math.round(v * 100)}%`),
        ctrlSliderRow("controls", "tk_map_pan_speed", "Map drag speed", "Direct LMB map panning (50–2000 px/s)", 50, 2000, 10, Number(c.tk_map_pan_speed ?? 300), (v) => `${Math.round(v)}`),
        ctrlSliderRow("controls", "tk_map_edge_pan_speed", "Map edge speed", "0 disables screen-edge drift", 0, 2000, 10, Number(c.tk_map_edge_pan_speed ?? 450), (v) => `${Math.round(v)}`),
      ].join("");
    }

    if ($("#controls-shortcuts-count")) $("#controls-shortcuts-count").textContent = `${shortcuts.length} Bindings`;
    const scList = $("#controls-shortcuts-list");
    if (scList) {
      scList.innerHTML = shortcuts
        .map((s) => {
          const keysHtml = String(s.keys || "")
            .split("+")
            .map((k) => `<kbd>${esc(k.trim())}</kbd>`)
            .join(" + ");
          return `<div class="shortcut-row"><span class="shortcut-action">${esc(s.action)}</span><span>${keysHtml}</span></div>`;
        })
        .join("");
    }

    // Keep the common multipliers visible. Extra tuning takes one disclosure.
    if(camEl){
      const more=document.createElement("details");
      more.className="extra-rows";
      more.innerHTML="<summary>Camera and input options</summary>";
      for(const row of [...camEl.children].slice(0,4))more.append(row);
      camEl.append(more);
    }
    if(mouseEl){
      const more=document.createElement("details");
      more.className="extra-rows";
      more.innerHTML="<summary>More mouse options</summary>";
      for(const row of [...mouseEl.children].slice(5))more.append(row);
      mouseEl.append(more);
    }
    for(const key of expanded){
      const more=$(`#tab-controls [data-panel="${key}"] details`);
      if(more)more.open=true;
    }
    syncControlChanges();
    // Wire live slider readouts & dirty state
    const formatForKey = (key, num) => {
      if (["third_person_fov", "vehicle_fov"].includes(key)) return formatOffsetDeg(num);
      if (key === "first_person_vehicle_fov") return formatAbsFirstPersonDeg(num);
      if (["rt_strength", "lt_strength"].includes(key)) return `${Math.round(num)}%`;
      if (key === "tk_steer_ramp_ms") return `${Math.round(num)} ms`;
      if (key === "tk_walk_scale") return `${Math.round(num * 100)}%`;
      if (["vehicle_speed_fov", "tk_map_pan_speed", "tk_map_edge_pan_speed"].includes(key)) return `${Math.round(num)}`;
      return `${num.toFixed(2)}x`;
    };

    $$("[data-ctrl-key]").forEach((el) => {
      const scope = el.dataset.ctrlScope;
      const key = el.dataset.ctrlKey;
      const evName = el.type === "range" ? "input" : "change";
      el.addEventListener(evName, () => {
        const bucket = state.controlsData[scope];
        if (!bucket) return;
        if (el.type === "checkbox") {
          bucket[key] = el.checked ? "1" : "0";
        } else if (el.type === "range") {
          const num = Number(el.value);
          if (["third_person_fov", "vehicle_fov"].includes(key)) {
            const r = Math.round(num);
            bucket[key] = r <= 0 ? "0" : r>=55 ? String(r) : `+${r}`;
          } else if (key === "first_person_vehicle_fov") {
            const r = Math.round(num);
            bucket[key] = r < 55 ? "0" : String(r);
          } else if (["rt_strength", "lt_strength", "tk_steer_ramp_ms", "tk_map_pan_speed", "tk_map_edge_pan_speed", "vehicle_speed_fov"].includes(key)) {
            bucket[key] = String(Math.round(num));
          } else {
            bucket[key] = String(Number(num.toFixed(2)));
          }
          const ro = document.querySelector(`[data-ctrl-readout="${scope}.${key}"]`);
          if (ro) ro.textContent = formatForKey(key, num);
        } else {
          bucket[key] = String(el.value);
        }
        syncControlChanges();
      });
    });
  }

  async function saveControls() {
    if(state.savingControls||state.savingSettings||state.reverting||!state.controlsDirty)return;
    state.savingControls=true;
    const updates={controls:{},camera:{}};
    for(const el of $$(".ctrl-row.modified [data-ctrl-key]")){
      const {ctrlScope:scope,ctrlKey:key}=el.dataset;
      updates[scope][key]=state.controlsData[scope][key];
    }
    $("#tab-controls .workbench").inert=true;
    try {
      const res = await api("/api/controls", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(updates),
      });
      if (res.controls) state.controlsData.controls = { ...state.controlsData.controls, ...res.controls };
      if (res.camera) state.controlsData.camera = { ...state.controlsData.camera, ...res.camera };
      state.controlsSaved=structuredClone(state.controlsData);
      state.controlsDirty = false;
      $("#controls-dirty-tag")?.classList.add("hidden");
      renderControlsView();
      toast("Controls saved", "ok");
    } catch (err) {
      toast(`Controls save failed: ${err.message}`, "err");
    } finally {
      state.savingControls=false;
      $("#tab-controls .workbench").inert=false;
    }
  }

  async function resetControlsDefaults() {
    if(!state.controlsSaved)return;
    if(state.controlsDirty&&!await confirmAction("Reset all controls?", "This replaces your draft. You can still discard the defaults before applying.", "Reset draft"))return;
    state.controlsData.controls = JSON.parse(JSON.stringify(DEFAULT_CONTROLS_STATE.controls));
    state.controlsData.camera = JSON.parse(JSON.stringify(DEFAULT_CONTROLS_STATE.camera));
    state.controlsDirty = true;
    $("#controls-dirty-tag")?.classList.remove("hidden");
    renderControlsView();
    toast(state.controlsDirty ? "Defaults ready to review" : "Already using the defaults");
  }

  // ---- Save Game Vault, Snapshots & Cross-Port Importer (/api/saves) ----
  async function loadSaves() {
    try {
      const data = await api("/api/saves");
      state.savesData = data;
      renderSaves();
      renderSystemReadiness();
    } catch (err) {
      $("#btn-save-backup").disabled=true;
      toast(`Couldn’t read saves. ${err.message}`,"err");
    }
  }

  function renderSaves() {
    const s = state.savesData || {};
    const slots = s.slots || [];
    const backups = s.backups || [];
    const sources = s.external_sources || [];

    if ($("#saves-summary")) {
      $("#saves-summary").textContent = `${slots.length} active slot${slots.length === 1 ? "" : "s"} · ${s.total_files || 0} files (${formatBytes(s.total_bytes || 0)}) · ${backups.length} vault snapshot${backups.length === 1 ? "" : "s"}`;
    }
    if ($("#saves-total-pill")) $("#saves-total-pill").textContent = `${s.total_files||0} file${s.total_files===1?"":"s"} · ${formatBytes(s.total_bytes||0)}`;
    $("#saves-dir-label").textContent=s.backup_dir?`Backups go to ${s.backup_dir}`:"Backups stay on this PC";
    $("#saves-dir-label").title=s.backup_dir||"";
    $("#btn-saves-open-dir").title=s.saves_dir||"Open save folder";
    const canBackup=s.total_files>0&&!state.running&&!state.launching&&!state.backingUp&&!state.restoring&&!state.importing;
    $("#btn-save-backup").disabled=!canBackup;
    $("#btn-save-backup").title=state.running?"Close the game to back up your saves":canBackup?"Back up all slots and profiles":"No files to back up";
    if ($("#saves-backups-count")) $("#saves-backups-count").textContent = String(backups.length);
    if ($("#saves-sources-count")) $("#saves-sources-count").textContent = `${sources.length} found`;

    const slotGrid = $("#saves-slots-grid");
    if (slotGrid) {
      slotGrid.innerHTML = slots.length
        ? slots
            .map(
              (sl) => `
            <div class="save-slot-card">
              <div class="save-slot-head">
                ${icon(sl.kind==="profile"?"user":"save")}
                <span class="save-slot-id" title="${esc(sl.id)}">${esc(sl.id==="SettingsProfileSettings"?"Settings profile":sl.id==="Player"?"Player profile":sl.id)}</span>
              </div>
              <div class="muted-sm tabular">${sl.files_count || 0} file${sl.files_count === 1 ? "" : "s"} · ${formatBytes(sl.total_bytes || 0)}</div>
              <div class="muted-sm tabular">Modified ${esc(formatIsoShort(sl.modified_iso))}</div>
            </div>`,
            )
            .join("")
        : `<div class="empty-state" style="grid-column:1/-1">No active save slots yet. Start a campaign or import an existing save from another port below.</div>`;
    }

    const bkList = $("#saves-backups-list");
    if (bkList) {
      bkList.innerHTML = backups.length
        ? backups
            .map(
              (bk) => `
            <div class="rpf9-row">
              <div class="rpf9-meta">
                <span class="rpf9-name">${esc(bk.label || bk.id)}</span>
                <span class="muted-sm tabular">${esc(formatIsoShort(bk.created_iso))} · ${bk.files_count || 0} files · ${formatBytes(bk.total_bytes || 0)}</span>
              </div>
              <div class="rpf9-ctrl">
                <button class="btn subtle sm" data-save-restore="${esc(bk.id)}" ${state.running?"disabled":""} type="button">Restore…</button>
              </div>
            </div>`,
            )
            .join("")
        : `<div class="empty-state">${icon("backup")}No backups yet.</div>`;

      $$("[data-save-restore]").forEach((btn) => {
        btn.addEventListener("click", () => openRestoreSaveDialog(btn.dataset.saveRestore));
      });
    }

    const impList = $("#saves-import-list");
    if (impList) {
      impList.innerHTML = sources.length
        ? sources
            .map(
              (src) => `
            <div class="rpf9-row">
              <div class="rpf9-meta">
                <span class="rpf9-name">${esc(src.name)} <span class="tag tabular">${src.files_count || 0} files</span></span>
                <span class="muted-sm mono" title="${esc(src.path)}">${esc(src.path)}</span>
              </div>
              <div class="rpf9-ctrl">
                <button class="btn primary sm" data-save-import="${esc(src.id)}" ${state.running?"disabled":""} type="button">Import…</button>
              </div>
            </div>`,
            )
            .join("")
        : `<div class="empty-state">${icon("import")}No other save folders found.</div>`;

      $$("[data-save-import]").forEach((btn) => {
        btn.addEventListener("click", async () => {
          const sourceId = btn.dataset.saveImport;
          const source=sources.find(s=>s.id===sourceId);
          if(!source||!await confirmAction(`Import saves from ${source.name}?`,
            "Your current saves will be backed up before the imported files replace them.", "Back up and import"))return;
          btn.disabled = true;
          btn.textContent = "Importing…";
          if(state.running||state.launching||state.importing||state.restoring||state.backingUp)return;
          state.importing=true;
          $("#tab-saves .workbench").inert=true;
          try {
            const res = await api("/api/saves/import", {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify({ source_id: sourceId }),
            });
            if (res.saves) state.savesData = res.saves;
            renderSaves();
            toast(`Imported ${res.imported_files || 0} save files (safety snapshot: ${res.pre_backup_id || "saved"})`, "ok");
          } catch (err) {
            toast(`Import failed: ${err.message}`, "err");
            btn.disabled = false;
            btn.textContent = "Import…";
          }finally{
            state.importing=false;
            $("#tab-saves .workbench").inert=false;
            renderSaves();
          }
        });
      });
    }
  }

  async function createSaveBackup(label) {
    const btn = $("#btn-save-backup");
    if(state.running||state.launching||state.backingUp||state.restoring||state.importing)return;
    state.backingUp=true;
    for(const button of $$("[data-save-restore],[data-save-import]"))button.disabled=true;
    if (btn) {
      btn.disabled = true;
      btn.textContent = "Backing up…";
    }
    try {
      const res = await api("/api/saves/backup", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ label: label || "Manual Vault Snapshot" }),
      });
      if (res.saves) state.savesData = res.saves;
      else await loadSaves();
      renderSaves();
      if ($("#save-backup-label")) $("#save-backup-label").value = "";
      toast(`Created save snapshot: ${res.backup?.label || res.backup?.id || "Vault"}`, "ok");
    } catch (err) {
      toast(`Backup failed: ${err.message}`, "err");
    } finally {
      if (btn) {
        state.backingUp=false;
        for(const button of $$("[data-save-restore],[data-save-import]"))button.disabled=state.running||state.launching;
        btn.disabled=state.running||!state.savesData.total_files;
        btn.textContent = "Create backup";
      }
    }
  }

  function openRestoreSaveDialog(backupId) {
    const bk = (state.savesData.backups || []).find((x) => x.id === backupId);
    if (!bk) return;
    state.pendingRestoreBackup = bk;
    const meta = $("#restore-save-meta");
    if (meta) {
      meta.textContent = `${bk.label || bk.id} · ${formatIsoShort(bk.created_iso)} · ${bk.files_count || 0} files (${formatBytes(bk.total_bytes || 0)})`;
    }
    const dlg = $("#restore-save-dialog");
    if (dlg && !dlg.open) dlg.showModal();
  }

  async function confirmRestoreSave() {
    if(state.running||state.launching||state.restoring||state.importing||state.backingUp)return;
    const bk = state.pendingRestoreBackup;
    const dlg = $("#restore-save-dialog");
    if (!bk) {
      if (dlg?.open) dlg.close();
      return;
    }
    state.restoring=true;
    $("#tab-saves .workbench").inert=true;
    const btn = $("#btn-restore-confirm");
    if (btn) btn.disabled = true;
    try {
      const res = await api("/api/saves/restore", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ backup_id: bk.id }),
      });
      if (dlg?.open) dlg.close();
      state.pendingRestoreBackup = null;
      if (res.saves) state.savesData = res.saves;
      else await loadSaves();
      renderSaves();
      toast(`Restored ${bk.label || bk.id} (auto-snapshot: ${res.pre_backup_id || "created"})`, "ok");
    } catch (err) {
      toast(`Restore failed: ${err.message}`, "err");
    } finally {
      state.restoring=false;
      $("#tab-saves .workbench").inert=false;
      if(btn)btn.disabled=state.running||state.launching;
      renderSaves();
    }
  }

  // ---- Mod Forge ----
  async function loadMods() {
    try {
      const data = await api("/api/mods");
      state.modsData = data;
      const badge = "";
      if ($("#nav-mod-badge")) $("#nav-mod-badge").textContent = badge;
      if ($("#mods-summary")) {
        $("#mods-summary").textContent = `${data.enabled_count} Active · ${data.installed_count} Installed · ${data.count} Cataloged`;
      }
      renderMods();
      renderPlayFacts();
      updateHeroSummary();
      requestAnimationFrame(syncAllIndicators);
    } catch (err) {
      toast(`Mod catalog error: ${err.message}`, "err");
    }
  }

  function renderMods() {
    const mods = state.modsData.mods || [];
    const cats = ["All", ...Array.from(new Set(mods.map((m) => m.category || "Other")))];
    const catRow = $("#category-pills");
    if (catRow) {
      catRow.innerHTML = cats
        .map((c) => `<button class="cat-chip ${c === state.modCategory ? "active" : ""}" data-cat="${esc(c)}" type="button">${esc(c)}</button>`)
        .join("");
    }

    const q = state.modSearch.trim().toLowerCase();
    const filtered = mods
      .filter((m) => {
        if (state.modCategory !== "All" && m.category !== state.modCategory) return false;
        if (state.modFilterMode === "installed" && !m.installed) return false;
        if (state.modFilterMode === "loaders" && !m.is_core_loader) return false;
        if (state.modFilterMode === "github" && !m.one_click_github) return false;
        if (state.modFilterMode === "builtin" && !m.built_in_f4) return false;
        if (q) {
          const hay = `${m.name} ${m.author} ${m.category} ${m.loader} ${m.summary} ${m.github_repo}`.toLowerCase();
          if (!hay.includes(q)) return false;
        }
        return true;
      })
      .sort((a, b) => Number(b.installed) - Number(a.installed) || Number(b.enabled) - Number(a.enabled) || (a.index || 999) - (b.index || 999));

    const grid = $("#mod-grid");
    if (!grid) return;
    const key=JSON.stringify([q,state.modCategory,state.modFilterMode]);
    if(state.forgeQuery!==key){
      state.forgeQuery=key;
      state.modLimit=8;
      state.selectedMod=null;
      $("#tab-mods").scrollTop=0;
    }
    if(state.openModAfterSearch){
      state.selectedMod=state.openModAfterSearch;
      state.openModAfterSearch=null;
    }
    for(const b of $$("#mod-mode-pills .pill")){
      b.classList.toggle("active",b.dataset.mode===state.modFilterMode);
      b.setAttribute("aria-pressed",String(b.dataset.mode===state.modFilterMode));
    }
    const active=Number(state.modsData.enabled_count||0);
    const nFilters=Number(state.modFilterMode!=="all")+Number(state.modCategory!=="All");
    $("#mods-summary").textContent=`${filtered.length} mod${filtered.length===1?"":"s"}${active?` · ${active} active`:""}`;
    $("#forge-filter-btn").innerHTML=icon("tune")+(nFilters?`Filters (${nFilters})`:"Filters");
    grid.innerHTML = filtered.length
      ? filtered.slice(0,state.modLimit)
          .map((m) => {
            const ver = m.installed_version || m.latest_tag || "";
            return `
              <details name="forge-items" data-mod-id="${esc(m.id)}" class="mod-row" ${m.id===state.selectedMod?"open":""}>
                <summary>
                  <span class="mod-name">${esc(m.name)}</span>
                  <span class="mod-category">${esc(m.category||"Other")}</span>
                  ${m.installed?`<span class="tag ${m.enabled?"mint":""}">${m.enabled?"Active":"Installed"}</span>`:""}
                </summary>
                <div class="mod-body">
                <div class="mod-main">
                  <div class="mod-line-1">
                    <span class="mod-by">${esc(m.author||"Community")}</span>
                    <span class="tag">${esc(m.loader || "Mod")}</span>
                    ${ver ? `<span class="tag tabular">${esc(ver)}</span>` : ""}
                    ${m.built_in_f4 ? `<span class="tag mint">Built into F4</span>` : ""}
                  </div>
                  <div class="mod-desc" title="${esc(m.summary || "")}">${esc(m.summary || "")}</div>
                  ${m.solstice_equivalent ? `<div class="mod-note">${esc(m.solstice_equivalent)}</div>` : ""}
                </div>
                <div class="mod-ctrl">
                  ${m.installed ? `
                    <label class="switch" title="${m.enabled ? "Disable mod" : "Enable mod"}">
                      <input type="checkbox" aria-label="Enable ${esc(m.name)}" data-toggle="${esc(m.id)}" ${m.enabled ? "checked" : ""} />
                      <span class="slider"></span>
                    </label>
                    <button class="btn-link" data-uninstall="${esc(m.id)}" type="button">Remove</button>
                  ` : m.one_click_github ? `
                    <button class="btn primary sm" data-gh-install="${esc(m.id)}" type="button">Install</button>
                  ` : m.url ? `
                    <a class="btn subtle sm" href="${esc(m.url)}" target="_blank" rel="noopener">Get Mod ↗</a>
                  ` : ""}
                  ${m.url && (m.installed || m.one_click_github) ? `<a class="btn-link" href="${esc(m.url)}" target="_blank" rel="noopener" title="Official page">↗</a>` : ""}
                </div>
                </div>
              </details>`;
          })
          .join("")
      : `<div class="empty-state">No matching mods. <button class="btn-link" id="clear-mods" type="button">Clear filters</button></div>`;
    if(filtered.length>state.modLimit)grid.insertAdjacentHTML("beforeend",`<button class="load-more" id="more-mods" type="button">Show more ${icon("down")}</button>`);
    for(const row of grid.querySelectorAll("details")){
      row.addEventListener("toggle",()=>{
        if(row.open)state.selectedMod=row.dataset.modId;
        else if(state.selectedMod===row.dataset.modId)state.selectedMod=null;
      });
    }
    $("#more-mods")?.addEventListener("click",()=>{
      const i=state.modLimit;
      state.modLimit+=8;
      renderMods();
      const next=$$("#mod-grid .mod-row")[i];
      next?.querySelector("summary")?.focus({preventScroll:true});
      next?.scrollIntoView({block:"nearest"});
    });
    $("#clear-mods")?.addEventListener("click",()=>{
      state.modSearch="";
      state.modCategory="All";
      state.modFilterMode="all";
      $("#mod-search").value="";
      renderMods();
      $("#mod-search").focus();
    });
    for(const button of $$("#mod-mode-pills button")){
      const active=button.dataset.mode===state.modFilterMode;
      button.classList.toggle("active",active);
      button.setAttribute("aria-pressed",String(active));
    }

    $$("[data-cat]").forEach((btn) =>
      btn.addEventListener("click", () => {
        state.modCategory = btn.dataset.cat;
        renderMods();
      }),
    );

    $$("[data-gh-install]").forEach((btn) =>
      btn.addEventListener("click", async () => {
        const modId = btn.dataset.ghInstall;
        btn.disabled = true;
        btn.textContent = "Installing…";
        try {
          const res = await api("/api/mods/install-github", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ mod_id: modId }),
          });
          toast(`Installed ${modId} (${res.version})`, "ok");
          await loadMods();
        } catch (err) {
          toast(`Install failed: ${err.message}`, "err");
          await loadMods();
        }
      }),
    );

    $$("[data-toggle]").forEach((inp) =>
      inp.addEventListener("change", async () => {
        try {
          await api("/api/mods/toggle", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ mod_id: inp.dataset.toggle, enabled: inp.checked }),
          });
          toast(inp.checked ? "Mod enabled" : "Mod disabled", "ok");
          await loadMods();
        } catch (err) {
          toast(`Toggle failed: ${err.message}`, "err");
          await loadMods();
        }
      }),
    );

    $$("[data-uninstall]").forEach((btn) =>
      btn.addEventListener("click", async () => {
        try {
          const name=mods.find(m=>m.id===btn.dataset.uninstall)?.name;
          if(!await confirmAction("Remove mod?",`This removes ${name||btn.dataset.uninstall} and its installed files.`,"Remove"))return;
          await api("/api/mods/uninstall", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ mod_id: btn.dataset.uninstall }),
          });
          toast(`Removed ${btn.dataset.uninstall}`, "ok");
          await loadMods();
        } catch (err) {
          toast(`Remove failed: ${err.message}`, "err");
        }
      }),
    );
  }

  function initDropzone() {
    const dz = $("#dropzone");
    const fi = $("#file-input");
    if (!dz || !fi) return;
    dz.addEventListener("click", () => fi.click());
    dz.addEventListener("keydown", (e) => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        fi.click();
      }
    });
    dz.addEventListener("dragover", (e) => {
      e.preventDefault();
      dz.classList.add("dragover");
    });
    dz.addEventListener("dragleave", () => dz.classList.remove("dragover"));
    dz.addEventListener("drop", (e) => {
      e.preventDefault();
      dz.classList.remove("dragover");
      if (e.dataTransfer?.files?.length) uploadFiles(e.dataTransfer.files);
    });
    fi.addEventListener("change", () => {
      if (fi.files?.length) uploadFiles(fi.files);
      fi.value = "";
    });
  }

  async function uploadFiles(fileList) {
    for (const file of Array.from(fileList)) {
      try {
        const buf = await file.arrayBuffer();
        const res = await api("/api/mods/upload", {
          method: "POST",
          headers: {
            "Content-Type": "application/octet-stream",
            "X-Filename": encodeURIComponent(file.name),
          },
          body: buf,
        });
        toast(`Installed ${file.name} (${res.files.length} file${res.files.length === 1 ? "" : "s"})`, "ok");
      } catch (err) {
        toast(`Upload failed: ${err.message}`, "err");
      }
    }
    $("#file-dialog").close();
    await loadMods();
  }

  // ---- True Add-On Garage (vicerpf v0.17.0) ----
  async function loadViceRpf() {
    try {
      const data = await api("/api/vicerpf");
      state.vicerpf = data;
      renderViceRpf(data);
      renderSystemReadiness();
      renderPlayFacts();
      if (state.health) renderHealthPopover(state.health);
      updateHeroSummary();
    } catch (err) {
      if ($("#vicerpf-summary")) $("#vicerpf-summary").textContent = `vicerpf error: ${err.message}`;
    }
  }

  function renderViceRpf(data) {
    const sum = $("#vicerpf-summary");
    const verTag = $("#vicerpf-ver-tag");
    const zeroTag = $("#vicerpf-zero-replacer-tag");
    const slotText = $("#vicerpf-slot-text");
    const slotWrap = $("#vicerpf-slot-bar-wrap");
    const slotFill = $("#vicerpf-slot-fill");
    const pillsEl = $("#vicerpf-status-pills");
    const repEl = $("#vicerpf-replacer-note");
    const repCountTag = $("#replacer-count-tag");
    const repDrawer = $("#replacer-drawer");
    const repFilesBody = $("#replacer-files-body");
    const carsCount = $("#vicerpf-cars-count");
    const carsList = $("#vicerpf-cars-list");
    const guiBtn = $("#btn-vicerpf-gui");
    const instBtn = $("#btn-vrpf-install");

    const used = Number(data.slot_count || 0);
    const limit = Number(data.slot_limit || 23);
    const poolUsed = Number(data.pool_used || 327 + used);
    const poolLimit = Number(data.pool_limit || 350);
    const pct = Math.min(100, Math.round((used / Math.max(1, limit)) * 100));
    const rep = data.replacer || {};
    const stockPure = rep.stock_vanilla !== false;

    if (verTag) verTag.textContent = data.version || "vicerpf missing";
    if (zeroTag) {
      zeroTag.textContent = stockPure
        ? `${data.vanilla_vehicles || 327} stock vehicles unchanged`
        : "Legacy Replacer Active";
      zeroTag.className = `tag ${stockPure ? "mint" : "gold"} tabular`;
    }
    if (sum) sum.textContent = `${used} / ${limit} slots used`;
    if (slotText) slotText.textContent = `${used} / ${limit} add-on slots · ${poolUsed} / ${poolLimit} pool`;
    if (slotWrap) slotWrap.setAttribute("aria-valuenow", String(used));
    if (slotFill) {
      slotFill.style.width = `${pct}%`;
      slotFill.className = `slot-meter-fill${used >= limit ? " full" : used >= 18 ? " warn" : ""}`;
    }
    $("#add-vehicle").disabled=!data.detected||data.slots_full||data.game_running;
    $("#add-vehicle").title=!data.detected?"vicerpf is missing":data.game_running?"Close the game before adding a vehicle":data.slots_full?"All slots are in use":"Add a vehicle";
    if (guiBtn) guiBtn.disabled = !data.detected;
    if (instBtn) instBtn.disabled = !data.detected || Boolean(data.slots_full);

    if (pillsEl) {
      const rpfs = data.rebuilt_rpfs || [];
      const pills = [
        `<span class="tag ${stockPure ? "mint" : "gold"}">${stockPure ? "327 Stock Cars Vanilla" : "Replacer Active"}</span>`,
        rep.parked_off ? `<span class="tag">Replacer Parked OFF</span>` : "",
        `<span class="tag ${data.detected ? "mint" : "coral"}">${data.detected ? esc(data.version || "vicerpf.exe") : "vicerpf.exe Missing"}</span>`,
        `<span class="tag ${data.loader_dll_present ? "mint" : "gold"}">vicerpf_mods.dll ${data.loader_dll_present ? "Ready" : "Missing"}</span>`,
        `<span class="tag ${data.vicehook_dll_present ? "mint" : "gold"}">ViceHook.dll ${data.vicehook_dll_present ? "Ready" : "Missing"}</span>`,
        rpfs.length ? `<span class="tag ice">mods/rpf: ${esc(rpfs.map((r) => r.name).join(", "))}</span>` : "",
      ].filter(Boolean);
      pillsEl.innerHTML = pills.join("");
    }

    if (repEl) repEl.textContent = rep.summary || "";
    if (repDrawer) repDrawer.classList.toggle("warn", !stockPure);
    const parkedFiles = rep.parked_files || [];
    const activeMarkers = rep.active_markers || [];
    if (repCountTag) {
      repCountTag.textContent = activeMarkers.length
        ? `${activeMarkers.length} active`
        : parkedFiles.length
          ? `${parkedFiles.length} parked · ${rep.parked_gib || 0} GiB`
          : "Clean";
      repCountTag.className = `tag tabular ${activeMarkers.length ? "gold" : "mint"}`;
    }
    if (repFilesBody) {
      if (activeMarkers.length) {
        repFilesBody.innerHTML = `
          <div class="replacer-path">Active markers in ${esc(data.mods_dir || "mods/")}</div>
          <div class="replacer-file-chips">${activeMarkers.map((f) => `<span class="tag gold">${esc(f)}</span>`).join("")}</div>`;
      } else if (parkedFiles.length) {
        repFilesBody.innerHTML = `
          <div class="replacer-path">${esc(rep.parked_dir || "mods/_disabled/real-vehicles-replacer")}</div>
          <div class="replacer-file-chips">${parkedFiles.map((f) => `<span class="tag">${esc(f)}</span>`).join("")}</div>`;
      } else {
        repFilesBody.innerHTML = `<div class="replacer-path">No legacy replacer pack present — all 327 retail vehicles run stock.</div>`;
      }
    }

    const cars = data.cars || [];
    if (carsCount) carsCount.textContent = String(cars.length);
    if (carsList) {
      carsList.innerHTML = cars.length
        ? cars
            .map(
              (c) => `
          <div class="rpf9-row">
            <div class="rpf9-meta">
              <span class="rpf9-name">${esc(c.shown)} <code class="tabular">${esc(c.name)}</code></span>
              <span class="muted-sm">Mod: ${esc(c.mod_name)} · Spawn in F4 Showroom</span>
            </div>
            <div class="rpf9-ctrl">
              <span class="tag mint">VICERPF</span>
              <button class="btn-link" data-vicerpf-uninstall="${esc(c.mod_name)}" type="button">Uninstall</button>
            </div>
          </div>`,
            )
            .join("")
        : `<div class="empty-state">${icon("drive")}No add-on vehicles yet.</div>`;

      $$("[data-vicerpf-uninstall]").forEach((btn) =>
        btn.addEventListener("click", async () => {
          const modName = btn.dataset.vicerpfUninstall;
          if(!await confirmAction("Remove this add-on?",`Uninstall ${modName} and all of its vehicles.`,"Uninstall"))return;
          btn.disabled = true;
          btn.textContent = "Removing…";
          try {
            const res = await api("/api/vicerpf/uninstall", {
              method: "POST",
              headers: { "Content-Type": "application/json" },
              body: JSON.stringify({ mod_name: modName }),
            });
            toast(`Uninstalled add-on mod ${modName}`, "ok");
            if (res.status) {
              state.vicerpf = res.status;
              renderViceRpf(res.status);
              renderPlayFacts();
              updateHeroSummary();
            } else {
              await loadViceRpf();
            }
          } catch (err) {
            toast(err.message, "err");
            await loadViceRpf();
          }
        }),
      );
    }
  }

  function initViceRpfControls() {
    $$("#vrpf-donor-group .donor-btn").forEach((btn) => {
      btn.addEventListener("click", () => {
        const donor = btn.dataset.donor || "banshee";
        if ($("#vrpf-donor")) $("#vrpf-donor").value = donor;
        $$("#vrpf-donor-group .donor-btn").forEach((b) => {
          const on = b === btn;
          b.classList.toggle("active", on);
          b.setAttribute("aria-checked", String(on));
        });
      });
    });

    const colInput = $("#vrpf-colour");
    const swatch = $("#vrpf-colour-swatch");
    colInput?.addEventListener("input", () => {
      const hex = colInput.value.trim().replace(/^#/, "");
      if (swatch && /^[0-9a-fA-F]{6}$/.test(hex)) {
        swatch.style.background = `#${hex}`;
      }
    });

    $("#btn-vrpf-pick")?.addEventListener("click", async () => {
      const btn = $("#btn-vrpf-pick");
      if (btn) {
        btn.disabled = true;
        btn.textContent = "Browsing…";
      }
      try {
        const res = await api("/api/vicerpf/pick-folder", { method: "POST" });
        if (res.ok && res.path && $("#vrpf-source-dir")) {
          $("#vrpf-source-dir").value = res.path;
          toast("Selected GTA V car folder", "ok");
        }
      } catch (err) {
        toast(err.message, "err");
      } finally {
        if (btn) {
          btn.disabled = false;
          btn.textContent = "Pick Folder";
        }
      }
    });

    const dz = $("#vrpf-dropzone");
    const fi = $("#vrpf-file-input");
    const uploadCarZip = async (file) => {
      const donor = $("#vrpf-donor")?.value || "banshee";
      const name = ($("#vrpf-name")?.value || "").trim();
      const shown = ($("#vrpf-shown")?.value || "").trim();
      const colour = ($("#vrpf-colour")?.value || "").trim();
      toast(`Converting ${file.name} (${donor})…`, "info");
      try {
        const buf = await file.arrayBuffer();
        const res = await api("/api/vicerpf/upload-addon", {
          method: "POST",
          headers: {
            "Content-Type": "application/octet-stream",
            "X-Filename": encodeURIComponent(file.name),
            "X-Donor": encodeURIComponent(donor),
            "X-Addon-Name": encodeURIComponent(name),
            "X-Addon-Shown": encodeURIComponent(shown),
            "X-Addon-Colour": encodeURIComponent(colour),
          },
          body: buf,
        });
        $("#vehicle-dialog").close();
        toast(`Installed add-on car from ${file.name}`, "ok");
        if (res.status) {
          state.vicerpf = res.status;
          renderViceRpf(res.status);
          renderPlayFacts();
          updateHeroSummary();
        } else {
          await loadViceRpf();
        }
      } catch (err) {
        toast(err.message, "err");
      }
    };

    if (dz && fi) {
      dz.addEventListener("click", () => fi.click());
      dz.addEventListener("keydown", (e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          fi.click();
        }
      });
      dz.addEventListener("dragover", (e) => {
        e.preventDefault();
        dz.classList.add("dragover");
      });
      dz.addEventListener("dragleave", () => dz.classList.remove("dragover"));
      dz.addEventListener("drop", (e) => {
        e.preventDefault();
        dz.classList.remove("dragover");
        const f = e.dataTransfer?.files?.[0];
        if (f) uploadCarZip(f);
      });
      fi.addEventListener("change", () => {
        const f = fi.files?.[0];
        if (f) uploadCarZip(f);
        fi.value = "";
      });
    }
  }

  // ---- Live + Predicted 16.00 GiB VRAM Budget Engine (1:1 parity with server/vram_budget.py) ----
  const UPSCALER_SCALES = {
    native: 1.0,
    "85%": 0.85,
    "ultra quality": 0.77,
    quality: 0.67,
    balanced: 0.58,
    performance: 0.5,
    "ultra performance": 0.33,
  };

  const VRAM_TRACKED_FIELDS = [
    "pic.resolution",
    "pic.upscaler",
    "pic.upscaler_mode",
    "pic.frame_generation",
    "pic.ray_tracing",
    "pic.distant_rt_shadows",
    "pic.draw_distance",
    "pic.crowd_density",
    "pic.traffic_density",
    "pic.texture_detail",
    "pic.shadow_cascade_res",
    "unt.global_illumination_quality",
    "unt.reflection_quality",
    "unt.bvh_quality",
    "unt.rt_directional_shadows",
    "unt.rt_local_shadows",
    "unt.texture_streaming_quality",
    "menu.console_profile",
    "menu.hdr_bool",
    "eng.fsr_rtao",
    "eng.fsr4_int8",
  ];

  function parseResPair(raw) {
    const parts = String(raw || "1920x1080").toLowerCase().replace("×", "x").split("x");
    const w = Math.max(640, Math.min(7680, parseInt(parts[0], 10) || 1920));
    const h = Math.max(360, Math.min(4320, parseInt(parts[1], 10) || 1080));
    return [w, h];
  }

  function parsePctNum(raw, def = 100) {
    const n = parseFloat(String(raw ?? "").replace("%", ""));
    return Number.isFinite(n) ? Math.max(50, Math.min(150, Math.round(n))) : def;
  }

  function predictVramPoolsFromForm(f) {
    const isSeriesS = String(f["menu.console_profile"] || "series_x").toLowerCase() === "series_s";
    const engineCore = isSeriesS ? 1920 : 2400;

    const tdMap = { "2 levels down": 0.62, low: 0.62, "1 level down": 0.85, medium: 0.85, high: 0.85, full: 1.0, default: 1.0, max: 1.0 };
    const tsMap = { low: 1520, medium: 1960, high: 2240, ultra: 2440 };
    const texMult = tdMap[String(f["pic.texture_detail"] || "full").toLowerCase()] ?? 1.0;
    let streamBase = tsMap[String(f["unt.texture_streaming_quality"] || "ultra").toLowerCase()] ?? 2440;
    const texBase = isSeriesS ? 1320 : 1841;
    if (isSeriesS) streamBase = Math.trunc(streamBase * 0.81);
    const textures = Math.round((texBase + streamBase) * texMult);

    const worldBase = isSeriesS ? 1080 : 1492;
    const drawPct = parsePctNum(f["pic.draw_distance"], 100);
    const crowdPct = parsePctNum(f["pic.crowd_density"], 85);
    const trafPct = parsePctNum(f["pic.traffic_density"], 85);
    const world = Math.max(720, worldBase + Math.round((drawPct - 100) * 6.5) + Math.round((crowdPct - 85 + (trafPct - 85)) * 3.0));

    let rtBvh = 120;
    if (String(f["pic.ray_tracing"] || "hardware").toLowerCase() !== "off") {
      rtBvh = isSeriesS ? 540 : 620;
      rtBvh += { low: 90, medium: 180, high: 320, ultra: 420 }[String(f["unt.global_illumination_quality"] || "high").toLowerCase()] ?? 180;
      rtBvh += { low: 80, medium: 170, high: 310, ultra: 400 }[String(f["unt.reflection_quality"] || "high").toLowerCase()] ?? 170;
      rtBvh += { low: 80, medium: 180, high: 340, ultra: 440 }[String(f["unt.bvh_quality"] || "medium").toLowerCase()] ?? 180;
      rtBvh += { off: 0, low: 55, medium: 135, high: 230, ultra: 300 }[String(f["unt.rt_directional_shadows"] || "low").toLowerCase()] ?? 55;
      rtBvh += { off: 0, low: 50, medium: 130, high: 210, ultra: 280 }[String(f["unt.rt_local_shadows"] || "low").toLowerCase()] ?? 50;
      if (String(f["pic.distant_rt_shadows"] || "off").toLowerCase() === "on") rtBvh += 190;
      const rtao = String(f["eng.fsr_rtao"] || "off").toLowerCase();
      if (rtao === "half") rtBvh += 95;
      else if (rtao === "full") rtBvh += 220;
    }

    const [w, h] = parseResPair(f["pic.resolution"]);
    const outRatio = (w * h) / (1920 * 1080);
    const upsc = String(f["pic.upscaler"] || "fsr").toLowerCase();
    const scale = upsc === "off" ? 1.0 : UPSCALER_SCALES[String(f["pic.upscaler_mode"] || "quality").toLowerCase()] ?? 0.67;
    const internalRatio = outRatio * scale * scale;
    const gbuffer = Math.round(360.0 * internalRatio + 240.0 * outRatio);
    const cascade = { "1024": 140, "2048": 320, "3072": 520, "4096": 760 }[String(f["pic.shadow_cascade_res"] || "2048")] ?? 320;
    const hdr = f["menu.hdr_bool"] ? Math.round(95.0 * outRatio) : 0;
    const hist = upsc !== "off" ? Math.round((f["eng.fsr4_int8"] !== false ? 115.0 : 75.0) * outRatio) : 0;
    const renderTargets = gbuffer + cascade + hdr + hist;

    const fgBase = { off: 0, "2x": 220, "3x": 370, "4x": 780 }[String(f["pic.frame_generation"] || "off").toLowerCase()] ?? 0;
    const frameGen = fgBase ? Math.round(fgBase * Math.max(1.0, Math.pow(outRatio, 0.75))) : 0;

    return { engine_core: engineCore, textures, world, rt_bvh: rtBvh, render_targets: renderTargets, frame_gen: frameGen };
  }

  function evaluateClientVram(savedForm, draftForm) {
    const totalMib = Math.max(4096, Number(state.vram?.total_mib || state.health?.gpu?.vram_mib || 16384));
    const sPools = predictVramPoolsFromForm(savedForm);
    const dPools = predictVramPoolsFromForm(draftForm);
    const sumObj = (o) => Object.values(o).reduce((a, b) => a + b, 0);
    const savedMib = sumObj(sPools);
    const predictedMib = sumObj(dPools);
    const deltaMib = predictedMib - savedMib;
    const pct = Math.round((predictedMib / totalMib) * 1000) / 10;
    const tier = pct > 93.0 ? "spillover" : pct >= 82.0 ? "caution" : "safe";
    const warning =
      tier === "spillover"
        ? `${pct.toFixed(1)}% used. Lower texture detail or resolution to reduce stutter.`
        : tier === "caution"
          ? `${pct.toFixed(1)}% used. Little room remains for background apps.`
          : "";

    const settingDeltas = {};
    for (const fid of VRAM_TRACKED_FIELDS) {
      if (draftForm[fid] === savedForm[fid]) continue;
      const reverted = { ...draftForm, [fid]: savedForm[fid] };
      const diff = predictedMib - sumObj(predictVramPoolsFromForm(reverted));
      if (diff !== 0) settingDeltas[fid] = diff;
    }

    return {
      total_mib: totalMib,
      total_gib: Number((totalMib / 1024).toFixed(2)),
      saved_mib: savedMib,
      saved_gib: Number((savedMib / 1024).toFixed(2)),
      predicted_mib: predictedMib,
      predicted_gib: Number((predictedMib / 1024).toFixed(2)),
      delta_mib: deltaMib,
      pct,
      tier,
      wddm_warning: warning,
      pools: dPools,
      setting_deltas: settingDeltas,
    };
  }

  function renderVramCard(v) {
    if (!v) return;
    const readout = $("#vram-readout");
    const tierPill = $("#vram-tier-pill");
    const deltaPill = $("#vram-delta-pill");
    const fill = $("#vram-bar-fill");
    const wrap = $("#vram-bar-wrap");
    const warnEl = $("#vram-warning");
    const poolsEl = $("#vram-pools");

    if (readout) {
      readout.textContent = `${Number(v.predicted_gib).toFixed(2)} / ${Number(v.total_gib).toFixed(1)} GiB`;
    }
    if (tierPill) {
      const label = v.tier === "spillover" ? "High" : v.tier === "caution" ? "Elevated" : "Safe";
      const cls = v.tier === "spillover" ? "coral" : v.tier === "caution" ? "gold" : "mint";
      tierPill.textContent = label;
      tierPill.className = `tag ${cls} tabular`;
      tierPill.hidden=v.tier!=="spillover"&&v.tier!=="caution";
    }
    if (deltaPill) {
      const d = Number(v.delta_mib || 0);
      const aggregate=d!==0&&Object.keys(v.setting_deltas||{}).length>1;
      deltaPill.classList.toggle("hidden",!aggregate);
      if(aggregate){
        deltaPill.textContent = `${d > 0 ? "+" : ""}${d} MiB draft`;
        deltaPill.className = `vram-delta-badge tabular${d < 0 ? " minus" : ""}`;
      }
    }
    if (fill) {
      fill.style.width = `${Math.min(100, Math.max(0, Number(v.pct || 0))).toFixed(1)}%`;
      fill.className = `vram-bar-fill ${v.tier || "safe"}`;
    }
    if (wrap) wrap.setAttribute("aria-valuenow", String(Math.min(100,Math.round(Number(v.pct || 0)))));
    if (warnEl) {
      warnEl.classList.toggle("hidden", !v.wddm_warning);
      warnEl.className = `vram-warning${v.wddm_warning ? "" : " hidden"}${v.tier === "caution" ? " caution" : ""}`;
      warnEl.textContent = v.wddm_warning || "";
    }
    if (poolsEl && v.pools) {
      const labels = [
        ["Core", v.pools.engine_core],
        ["Textures", v.pools.textures],
        ["World", v.pools.world],
        ["RT / BVH", v.pools.rt_bvh],
        ["Targets", v.pools.render_targets],
        ["Frame Gen", v.pools.frame_gen],
      ];
      poolsEl.innerHTML = labels
        .map(([lbl, mib]) => `<span class="vram-pool-item">${esc(lbl)} <strong>${(Number(mib || 0) / 1024).toFixed(2)} GiB</strong></span>`)
        .join("");
    }
  }

  async function loadVramSummary() {
    try {
      const v = await api("/api/vram");
      state.vram = v;
      renderPlayFacts();
      renderPresets();
      updateHeroSummary();
      if (state.activeTab === "settings" && Object.keys(state.savedForm).length === 0) {
        renderVramCard(v);
      }
    } catch {
      // silent fallback
    }
  }

  function renderReferencePresetStagers() {
    const box = $("#vram-ref-presets");
    if (!box) return;
    const refs = state.presets.filter((p) => p.tier === "reference" || state.referenceIds.includes(p.id));
    box.innerHTML = refs
      .map(
        (p) =>
          `<button class="pill tabular" data-stage-preset="${esc(p.id)}" type="button">${esc(p.name)} <span class="muted-sm">~${esc(estimatePresetVramGib(p).toFixed(1))}G</span></button>`,
      )
      .join("");
    $$("[data-stage-preset]").forEach((btn) => {
      btn.addEventListener("click", () => stagePresetIntoSettingsDraft(btn.dataset.stagePreset));
    });
  }

  function setFormFieldValue(id, val) {
    const el = document.querySelector(`[data-field="${id}"]`);
    if (!el || val === undefined || val === null) return;
    if (el.tagName==="SELECT" && ![...el.options].some(o=>o.value===String(val))) el.add(new Option(String(val),String(val)));
    if (el.type === "checkbox") el.checked = Boolean(val);
    else el.value = String(val);
  }

  function stagePresetIntoSettingsDraft(presetId) {
    const p = state.presets.find((x) => x.id === presetId);
    if (!p) return;
    $("#vram-dialog").close();
    state.stagedPresetId = presetId;
    const pic = { ...(p.picture || {}) };
    const unt = p.untested || {};
    const menu = p.menu || {};
    const eng = p.engine || {};
    const [dw, dh] = parseResPair(state.health?.gpu?.resolution || "1920x1080");
    if (["solstice_ultra_rt", "ps5_pro", "xbox_series_x"].includes(presetId)) {
      if (dw >= 3840 && dh >= 2160 && presetId === "solstice_ultra_rt") {
        pic.resolution = "3840x2160";
        pic.upscaler_mode = "85%";
      } else if (dw >= 2560 && dh >= 1440) {
        pic.resolution = "2560x1440";
        if (presetId === "solstice_ultra_rt") pic.upscaler_mode = "85%";
      } else {
        pic.resolution = "1920x1080";
        if (presetId === "solstice_ultra_rt") pic.upscaler_mode = "native";
      }
    }
    setFormFieldValue("pic.resolution", pic.resolution);
    setFormFieldValue("pic.upscaler", pic.upscaler);
    setFormFieldValue("pic.upscaler_mode", pic.upscaler_mode);
    setFormFieldValue("pic.frame_generation", pic.frame_generation);
    setFormFieldValue("pic.frame_rate", pic.frame_rate);
    setFormFieldValue("pic.upscaler_sharpening", pic.upscaler_sharpening);
    setFormFieldValue("pic.ray_tracing", pic.ray_tracing || "hardware");
    setFormFieldValue("pic.texture_detail", pic.texture_detail || "full");
    setFormFieldValue("pic.shadow_cascade_res", pic.shadow_cascade_res || "2048");
    setFormFieldValue("pic.distant_rt_shadows", pic.distant_rt_shadows || "off");
    setFormFieldValue("pic.draw_distance", pic.draw_distance || "100%");
    setFormFieldValue("pic.crowd_density", pic.crowd_density || "85%");
    setFormFieldValue("pic.traffic_density", pic.traffic_density || "85%");
    setFormFieldValue("unt.global_illumination_quality", unt.global_illumination_quality);
    setFormFieldValue("unt.reflection_quality", unt.reflection_quality);
    setFormFieldValue("unt.bvh_quality", unt.bvh_quality);
    setFormFieldValue("unt.rt_directional_shadows", unt.rt_directional_shadows);
    setFormFieldValue("unt.rt_local_shadows", unt.rt_local_shadows || "low");
    setFormFieldValue("unt.texture_streaming_quality", unt.texture_streaming_quality || "ultra");
    setFormFieldValue("menu.console_profile", menu.console_profile || "series_x");
    setFormFieldValue("menu.display_mode", menu.display_mode || "borderless");
    setFormFieldValue("menu.aniso", menu.aniso || "16");
    setFormFieldValue("menu.tearing_bool", menu.tearing !== "0");
    setFormFieldValue("eng.async_compute", !!eng.async_compute);
    setFormFieldValue("eng.fast_simulation", !!eng.fast_simulation);
    setFormFieldValue("eng.fsr_version", eng.fsr_version || "auto");
    setFormFieldValue("eng.fsr4_int8", eng.fsr4_int8 !== false);
    setFormFieldValue("eng.mesh_multidraw", eng.mesh_multidraw !== false);
    setFormFieldValue("eng.fg_earlier_depth", eng.fg_earlier_depth !== false);
    setFormFieldValue("eng.fg_car_fix", eng.fg_car_fix !== false);
    setFormFieldValue("eng.fg_edge_fix", !!eng.fg_edge_fix);
    setFormFieldValue("eng.fsr_rtao", eng.fsr_rtao || "off");
    onSettingsDraftChange();
    toast(`${p.name} ready to review`);
  }

  // ---- Settings Studio (Search `/`, Changed-Only, Per-Row Reset & 15s Keep/Revert Dialog) ----
  async function loadSettings(force=false) {
    const request=state.requestEpoch.settings=Symbol();
    try {
      const s = await api("/api/settings?inspect=1");
      if(request!==state.requestEpoch.settings || (state.settingsDirty&&!force))return;
      state.settings = s;
      if(s.profile?.active_preset)state.activePreset=s.profile.active_preset;
      if(state.savingSettings)state.settingsChangedOnly=false;
      state.stagedPresetId = null;
      if (s.vram) state.vram = s.vram;
      renderSettings();
      renderReferencePresetStagers();
      state.savedForm = readAllSettingsForm();
      onSettingsDraftChange();
      focusJumpTarget("settings");
      requestAnimationFrame(syncAllIndicators);
    } catch (err) {
      toast(`Settings load failed: ${err.message}`, "err");
    }
  }

  function applyBadgeHtml(id) {
    const meta = SETTING_META[id];
    const mode = meta?.mode === "restart" ? "restart" : "live";
    return `<span class="apply-badge ${mode}">${mode === "restart" ? "Next launch" : "Live"}</span>`;
  }

  function selRow(id, title, keyHint, options, value) {
    const normVal = String(value ?? "");
    const hasVal = options.some(([v]) => String(v) === normVal);
    const fullOpts = hasVal || !normVal ? options : [...options, [normVal, normVal]];
    return `
      <div class="set-row" data-row-field="${esc(id)}" data-search-text="${esc(`${title} ${keyHint}`.toLowerCase())}">
        <div>
          <div class="set-title-row">
            <details class="field-note">
              <summary>${esc(title)}</summary>
              <div class="set-key">${esc(keyHint)} ${applyBadgeHtml(id)}</div>
            </details>
            <span class="row-delta tabular hidden" data-delta-for="${esc(id)}"></span>
          </div>

        </div>
        <div class="set-ctrl-wrap">
          <button class="btn-link row-reset-btn hidden" aria-label="Reset ${esc(title)}" data-reset-field="${esc(id)}" type="button" title="Reset to saved value">Reset</button>
          <select class="select" aria-label="${esc(title)}" data-field="${esc(id)}">
            ${fullOpts.map(([v, lbl]) => `<option value="${esc(v)}" ${normVal === String(v) ? "selected" : ""}>${esc(lbl)}</option>`).join("")}
          </select>
        </div>
      </div>`;
  }

  function swRow(id, title, keyHint, checked) {
    return `
      <div class="set-row" data-row-field="${esc(id)}" data-search-text="${esc(`${title} ${keyHint}`.toLowerCase())}">
        <div>
          <div class="set-title-row">
            <details class="field-note">
              <summary>${esc(title)}</summary>
              <div class="set-key">${esc(keyHint)} ${applyBadgeHtml(id)}</div>
            </details>
            <span class="row-delta tabular hidden" data-delta-for="${esc(id)}"></span>
          </div>

        </div>
        <div class="set-ctrl-wrap">
          <button class="btn-link row-reset-btn hidden" aria-label="Reset ${esc(title)}" data-reset-field="${esc(id)}" type="button" title="Reset to saved value">Reset</button>
          <label class="switch"><input type="checkbox" aria-label="${esc(title)}" data-field="${esc(id)}" ${checked ? "checked" : ""} /><span class="slider"></span></label>
        </div>
      </div>`;
  }

  function inputRow(id, title, keyHint, value) {
    return `
      <div class="set-row" data-row-field="${esc(id)}" data-search-text="${esc(`${title} ${keyHint}`.toLowerCase())}">
        <div>
          <div class="set-title-row">
            <details class="field-note">
              <summary>${esc(title)}</summary>
              <div class="set-key">${esc(keyHint)} ${applyBadgeHtml(id)}</div>
            </details>
            <span class="row-delta tabular hidden" data-delta-for="${esc(id)}"></span>
          </div>

        </div>
        <div class="set-ctrl-wrap">
          <button class="btn-link row-reset-btn hidden" aria-label="Reset ${esc(title)}" data-reset-field="${esc(id)}" type="button" title="Reset to saved value">Reset</button>
          <input class="input mono-input tabular" style="width:128px" aria-label="${esc(title)}" data-field="${esc(id)}" value="${esc(value ?? "")}" />
        </div>
      </div>`;
  }

  function readAllSettingsForm() {
    const out = {};
    $$("[data-field]").forEach((el) => {
      const id = el.dataset.field;
      out[id] = el.type === "checkbox" ? Boolean(el.checked) : String(el.value);
    });
    return out;
  }

  function applySettingsFilter() {
    const q = state.settingsSearch.trim().toLowerCase();
    const changedOnly = state.settingsChangedOnly;
    const isFiltering = Boolean(q || changedOnly);
    const panels = $$("#tab-settings .subpanel");
    $("#btn-settings-changed-only").setAttribute("aria-pressed",String(changedOnly));
    $("#btn-settings-changed-only").classList.toggle("active",changedOnly);
    $("#settings-subtabs").classList.toggle("filtering",isFiltering);
    $("#empty-filter-message").textContent=changedOnly&&!q?"No pending changes.":"No matching settings.";

    panels.forEach((p) => {
      p.classList.toggle("filter-active", isFiltering);
    });

    let visibleCount = 0;
    $$("#tab-settings .set-row").forEach((row) => {
      const hay = [row.dataset.searchText,row.dataset.rowField,settingAliases[row.dataset.rowField]].join(" ").toLowerCase();
      const isMod = row.classList.contains("modified");
      const matchQ = !q || q.split(/\s+/).every(word=>hay.includes(word));
      const matchMod = !changedOnly || isMod;
      const show = matchQ && matchMod;
      row.classList.toggle("hidden", !show);
      if (show) visibleCount += 1;
    });

    $$("#tab-settings .group-card").forEach((card) => {
      const hasVisible = Boolean(card.querySelector(".set-row:not(.hidden)"));
      card.classList.toggle("hidden", isFiltering && !hasVisible);
    });

    for(const group of $$("#tab-settings .extra-rows")){
      group.hidden=isFiltering&&!group.querySelector(".set-row:not(.hidden)");
      if(isFiltering){
        if(!group.hasAttribute("data-prior"))group.dataset.prior=String(group.open);
        group.open=!group.hidden;
      }else if(group.hasAttribute("data-prior")){
        group.open=group.dataset.prior==="true";
        delete group.dataset.prior;
      }
    }
    const cameraText="camera stock console fov field of view vehicle speed first third person on foot 3p cockpit hood";
    const link=$("#settings-camera");
    link.hidden=changedOnly || (q ? !q.split(/\s+/).every(word=>cameraText.includes(word)) : state.activeSubTab!=="world");
    $("#settings-filter-empty").classList.toggle("hidden", !isFiltering || visibleCount > 0 || !link.hidden);
  }

  function showDisplayLimit(resolution){
    const row=$('[data-row-field="pic.resolution"]');
    if(!row)return;
    let note=row.querySelector(".display-limit");
    const display=state.health?.gpu?.resolution;
    const [w,h]=parseResPair(display);
    const [x,y]=parseResPair(resolution);
    if(!display||state.settings.allow_supersample||!(x>w||y>h)){
      note?.remove();return;
    }
    if(!note){
      note=document.createElement("div");
      note.className="display-limit";
      row.firstElementChild.append(note);
    }
    note.textContent=`Launch limit · ${w} × ${h}`;
  }

  function revealEditedRow(bar){
    const active=document.activeElement;
    const row=active?.closest(".set-row,.ctrl-row");
    if(!row)return;
    requestAnimationFrame(()=>{
      if(active!==document.activeElement||bar.classList.contains("hidden"))return;
      const overlap=row.getBoundingClientRect().bottom-bar.getBoundingClientRect().top;
      if(overlap>0)row.closest(".view").scrollTop+=overlap+12;
    });
  }

  function onSettingsDraftChange() {
    const draftForm = readAllSettingsForm();
    const saved = state.savedForm || {};
    showDisplayLimit(draftForm["pic.resolution"]);
    const vram = evaluateClientVram(saved, draftForm);
    renderVramCard(vram);

    const diffs = [];
    Object.keys(draftForm).forEach((fid) => {
      const changed = draftForm[fid] !== saved[fid];
      const row = document.querySelector(`[data-row-field="${fid}"]`);
      if (row) {
        row.classList.toggle("modified", changed);
        const detail=row.closest("details.extra-rows");
        if(detail && changed && document.activeElement?.closest(".set-row")===row)detail.open=true;
      }
      const resetBtn = document.querySelector(`[data-reset-field="${fid}"]`);
      if (resetBtn) resetBtn.classList.toggle("hidden", !changed);
      const deltaEl = document.querySelector(`[data-delta-for="${fid}"]`);
      const mib = Number(vram.setting_deltas[fid] || 0);
      if (deltaEl) {
        deltaEl.classList.toggle("hidden", mib === 0);
        if (mib !== 0) {
          deltaEl.textContent = `${mib > 0 ? "+" : ""}${mib} MiB`;
          deltaEl.className = `row-delta tabular ${mib > 0 ? "plus" : "minus"}`;
        }
      }
      if (changed) {
        const meta = SETTING_META[fid] || { label: fid, mode: "live" };
        diffs.push({
          id: fid,
          label: meta.label,
          mode: meta.mode,
          from: saved[fid],
          to: draftForm[fid],
          mib,
        });
      }
    });

    state.settingsDirty=diffs.length>0;
    if(!state.settingsDirty)state.stagedPresetId=null;
    $("#nav-draft-dot")?.classList.toggle("hidden", diffs.length === 0);
    const changedPill = $("#btn-settings-changed-only");
    if (changedPill) {
      changedPill.textContent = diffs.length > 0 ? `Changed only (${diffs.length})` : "Changed only";
      changedPill.classList.toggle("active", state.settingsChangedOnly);
    }

    applySettingsFilter();

    const bar = $("#draft-bar");
    const sumEl = $("#draft-summary");
    const diffsEl = $("#draft-diffs");
    if (!bar) return;
    const firstChange=bar.classList.contains("hidden")&&diffs.length;
    bar.classList.toggle("hidden", diffs.length === 0);
    if(firstChange)revealEditedRow(bar);
    if (!diffs.length) {
      $("#draft-diffs").hidden=true;
      $("#review-draft").setAttribute("aria-expanded","false");
      return;
    }

    const restartCount=diffs.filter(d=>d.mode==="restart").length;
    if(sumEl){
      const suffix=restartCount===0?"":restartCount===diffs.length?" · Next launch":` · ${restartCount} next launch`;
      sumEl.textContent=`${diffs.length} pending change${diffs.length===1?"":"s"}${suffix}`;
    }
    if (diffsEl) {
      const fmtVal = (v) => (typeof v === "boolean" ? (v ? "On" : "Off") : String(v));
      diffsEl.innerHTML =
        diffs
          .map(
            (d) => `
            <span class="diff-chip tabular">
              <strong>${esc(d.label)}</strong>
              <span>${esc(fmtVal(d.from))} → ${esc(fmtVal(d.to))}</span>
              <span class="apply-badge ${d.mode}">${d.mode === "restart" ? "Next Launch" : "Live"}</span>
              ${d.mib ? `<span class="row-delta ${d.mib > 0 ? "plus" : "minus"}">${d.mib > 0 ? "+" : ""}${d.mib} MiB</span>` : ""}
            </span>`,
          )
          .join("");
    }
  }

  function discardSettingsDraft(announce=true) {
    state.stagedPresetId = null;
    const saved = state.savedForm || {};
    Object.keys(saved).forEach((id) => setFormFieldValue(id, saved[id]));
    onSettingsDraftChange();
    if(state.settingsChangedOnly){
      state.settingsChangedOnly=false;
      applySettingsFilter();
    }
    if(announce===true||announce?.type==="click")toast("Draft discarded","info");
  }

  function renderSettings() {
    $("#sub-quality").replaceChildren();
    $("#sub-world").replaceChildren();
    const pic = (state.settings.settings && state.settings.settings.picture) || {};
    const unt = (state.settings.settings && state.settings.settings.untested) || {};
    const menu = state.settings.menu_style || {};
    const prof = state.settings.profile || {};
    const eng = prof.engine || {};
    const aud = prof.audio || {};

    $("#sub-display").innerHTML = `
      <div class="group-card">
        ${selRow("menu.console_profile", "Console Profile", "menu_style.console_profile", [["series_x", "Xbox Series X / PC"], ["series_s", "Xbox Series S (~6.8 GiB)"]], menu.console_profile || "series_x")}
        ${selRow("pic.resolution", "Resolution", "picture.resolution", [["1920x1080", "1920 × 1080"], ["2560x1440", "2560 × 1440"], ["3840x2160", "3840 × 2160"]], pic.resolution || "1920x1080")}
        ${selRow("menu.display_mode", "Display Mode", "menu_style.display_mode", [["borderless", "Borderless"], ["windowed", "Windowed"], ["fullscreen", "Fullscreen"]], menu.display_mode || "borderless")}
        ${selRow("pic.upscaler", "Upscaler", "picture.upscaler", [["fsr", "AMD FSR 4.1.2"], ["dlss", "NVIDIA DLSS"], ["off", "Off"]], pic.upscaler || "fsr")}
        ${selRow("pic.upscaler_mode", "Upscaler Quality", "picture.upscaler_mode · includes 85% Ultra+ Quality", [["native", "Native AA (100%)"], ["85%", "85% Ultra+ Quality (0.85x)"], ["ultra quality", "Ultra Quality (77%)"], ["quality", "Quality (67%)"], ["balanced", "Balanced (58%)"], ["performance", "Performance (50%)"], ["ultra performance", "Ultra Performance (33%)"]], pic.upscaler_mode || "quality")}
        ${selRow("eng.fsr_version", "FSR Engine", "DARNER_FSR_VERSION · 4.1.2 (0.77 ms) vs 3.1.6 (0.30 ms)", [["auto", "Auto — FSR 4.1.2 ML (0.77 ms)"], ["3.1.6", "FSR 3.1.6 Fast (0.30 ms)"], ["4.1.2", "FSR 4.1.2 ML (0.77 ms)"]], eng.fsr_version || "auto")}
        ${swRow("eng.fsr4_int8", "FSR 4 / INT8 Upscaler", "DARNER_FSR4_INT8", eng.fsr4_int8 !== false)}
        ${selRow("pic.frame_generation", "Frame Generation", "picture.frame_generation · FSR 3.1.6", [["off", "Off"], ["2x", "2x (+220 MiB)"], ["3x", "3x (+370 MiB)"], ["4x", "4x (+780 MiB)"]], pic.frame_generation || "off")}
        ${inputRow("pic.frame_rate", "Frame Rate Cap", "picture.frame_rate · 162 for 165 Hz VRR", pic.frame_rate || "120")}
        ${inputRow("pic.upscaler_sharpening", "RCAS Sharpening", "picture.upscaler_sharpening", pic.upscaler_sharpening || "0.2")}
      </div>
      <div class="group-card">
        ${selRow("pic.ray_tracing", "Ray Tracing", "picture.ray_tracing", [["hardware", "Hardware RT"], ["off", "Off"]], pic.ray_tracing || "hardware")}
        ${selRow("pic.texture_detail", "Texture Detail", "picture.texture_detail · full / 1 level down / 2 levels down", [["full", "Full (Native)"], ["1 level down", "1 Level Down"], ["2 levels down", "2 Levels Down"]], pic.texture_detail || "full")}
        ${selRow("unt.texture_streaming_quality", "Texture Streaming", "untested.texture_streaming_quality", [["low", "Low"], ["medium", "Medium"], ["high", "High"], ["ultra", "Ultra"]], unt.texture_streaming_quality || "ultra")}
        ${selRow("unt.global_illumination_quality", "Global Illumination", "untested.global_illumination_quality", [["low", "Low"], ["medium", "Medium"], ["high", "High"], ["ultra", "Ultra"]], unt.global_illumination_quality || "high")}
        ${selRow("unt.reflection_quality", "Reflections", "untested.reflection_quality", [["low", "Low"], ["medium", "Medium"], ["high", "High"], ["ultra", "Ultra"]], unt.reflection_quality || "high")}
        ${selRow("unt.bvh_quality", "RT BVH Quality", "untested.bvh_quality", [["low", "Low"], ["medium", "Medium"], ["high", "High"], ["ultra", "Ultra"]], unt.bvh_quality || "medium")}
        ${selRow("unt.rt_directional_shadows", "RT Sun Shadows", "untested.rt_directional_shadows", [["low", "Low"], ["medium", "Medium"], ["high", "High"], ["ultra", "Ultra"]], unt.rt_directional_shadows || "low")}
        ${selRow("unt.rt_local_shadows", "RT Local Shadows", "untested.rt_local_shadows", [["low", "Low"], ["medium", "Medium"], ["high", "High"], ["ultra", "Ultra"]], unt.rt_local_shadows || "low")}
        ${selRow("pic.shadow_cascade_res", "Shadow Cascade Res", "picture.shadow_cascade_res", [["2048", "2048 (Stock)"], ["3072", "3072 (High)"], ["4096", "4096 (Ultra)"]], pic.shadow_cascade_res || "2048")}
        ${selRow("pic.distant_rt_shadows", "Distant RT Shadows", "picture.distant_rt_shadows", [["off", "Off"], ["on", "On"]], pic.distant_rt_shadows || "off")}
        ${selRow("pic.draw_distance", "Draw Distance", "picture.draw_distance", [["75%", "75%"], ["100%", "100%"], ["110%", "110%"], ["125%", "125%"]], pic.draw_distance || "100%")}
        ${selRow("pic.crowd_density", "Crowd Density", "picture.crowd_density", [["65%", "65%"], ["75%", "75%"], ["85%", "85%"], ["100%", "100%"]], pic.crowd_density || "85%")}
        ${selRow("pic.traffic_density", "Traffic Density", "picture.traffic_density", [["65%", "65%"], ["75%", "75%"], ["85%", "85%"], ["100%", "100%"]], pic.traffic_density || "85%")}
        ${swRow("eng.fg_earlier_depth", "FG Earlier-Depth Anti-Ghosting", "DARNER_FG_EARLIER_DEPTH", eng.fg_earlier_depth !== false)}
        ${swRow("eng.fg_car_fix", "FG Car-Rear Mask", "DARNER_FG_CAR_FIX", eng.fg_car_fix !== false)}
        ${swRow("eng.fg_edge_fix", "FG Edge Override", "DARNER_FG_EDGE_FIX", !!eng.fg_edge_fix)}
        ${selRow("menu.perf_overlay", "HUD Overlay", "menu_style.perf_overlay", [["off", "Off"], ["mini", "Compact"], ["full", "Full Graphs"]], menu.perf_overlay || "mini")}
      </div>`;

    $("#sub-engine").innerHTML = `
      <div class="group-card">
        ${swRow("eng.fast_simulation", "Fast Simulation (PengVIn)", "DARNER_FAST_SIMULATION · OFF on all 4 Reference Presets", !!eng.fast_simulation)}
        ${swRow("eng.mesh_multidraw", "RDNA 2 Mesh Multidraw", "DARNER_MESH_MULTIDRAW", eng.mesh_multidraw !== false)}
        ${swRow("eng.char_graph", "Character Graph Fast-Path", "DARNER_CHAR_GRAPH", eng.char_graph !== false)}
        ${swRow("eng.async_compute", "Async Compute (ACE)", "DARNER_ASYNC_COMPUTE + async_compute_enabled", !!eng.async_compute)}
        ${selRow("eng.fsr_rtao", "Standalone FSR RTAO", "DARNER_FSR_RTAO", [["off", "Off"], ["half", "Half-Res"], ["full", "Full-Res"]], eng.fsr_rtao || "off")}
        ${swRow("eng.aniso_all", "16x Anisotropic All", "DARNER_ANISO_ALL", eng.aniso_all !== false)}
        ${swRow("eng.waitable_swapchain", "1-Frame Waitable Latency Cap", "DXGI waitable swapchain", eng.waitable_swapchain !== false)}
        ${swRow("eng.exact_fp", "Exact Floating-Point", "DARNER_EXACT_FP · debug", !!eng.exact_fp)}
        ${swRow("eng.gpu_profile", "GPU Pass Profiler", "DARNER_GPU_PROFILE · Top-12 pass ms every 300 frames", !!eng.gpu_profile)}
      </div>
      <div class="group-card">
        ${selRow("menu.recording_threads", "Recording Threads", "menu_style.recording_threads", [["4", "4"], ["6", "6"], ["8", "8"]], menu.recording_threads || "8")}
        ${selRow("menu.aniso", "Anisotropic Level", "menu_style.aniso", [["4", "4x"], ["8", "8x"], ["16", "16x"]], menu.aniso || "16")}
      </div>`;

    $("#sub-audio").innerHTML = `
      <div class="group-card">
        ${swRow("menu.hdr_bool", "HDR10 Output", "menu_style.hdr", menu.hdr === "1")}
        ${inputRow("aud.hdr10_peak_nits", "HDR10 Peak Nits", "solstice_profile.audio.hdr10_peak_nits", aud.hdr10_peak_nits || 1000)}
        ${selRow("aud.spatial_mode", "Spatial Audio", "solstice_profile.audio.spatial_mode", [["auto", "Windows Default"], ["stereo", "Stereo"], ["headphones", "3D Headphones"], ["surround", "5.1 / 7.1"]], aud.spatial_mode || "auto")}
        ${swRow("menu.skip_intro_bool", "Skip Intro Videos", "menu_style.skip_intro", menu.skip_intro !== "0")}
        ${swRow("menu.tearing_bool", "FreeSync / VRR Tearing", "menu_style.tearing", menu.tearing !== "0")}
      </div>`;

    const newGroup=(title,keys,extra=[])=>{
      const group=document.createElement("div");
      group.className="group-card";
      group.innerHTML=`<div class="group-head"><h2>${esc(title)}</h2></div>`;
      const add=(container,key)=>{
        const row=document.querySelector(`[data-row-field="${key}"]`);
        if(row)container.appendChild(row);
      };
      for(const key of keys)add(group,key);
      if(extra.length){
        const details=document.createElement("details");
        details.className="extra-rows";
        details.innerHTML=`<summary>More options</summary>`;
        for(const key of extra)add(details,key);
        group.append(details);
      }
      return group;
    };
    const groups={
      display:newGroup("Display",["pic.resolution","menu.display_mode","pic.upscaler","pic.upscaler_mode","pic.frame_generation","pic.frame_rate"],
        ["menu.console_profile","pic.upscaler_sharpening","eng.fsr_version","eng.fsr4_int8","menu.tearing_bool"]),
      quality:newGroup("Graphics quality",["pic.ray_tracing","pic.texture_detail","unt.texture_streaming_quality","unt.global_illumination_quality","unt.reflection_quality","menu.aniso"],
        ["unt.bvh_quality","unt.rt_directional_shadows","unt.rt_local_shadows","pic.shadow_cascade_res","pic.distant_rt_shadows"]),
      world:newGroup("World",["pic.draw_distance","pic.crowd_density","pic.traffic_density"]),
      audio:newGroup("Audio and HDR",["aud.spatial_mode","menu.hdr_bool","aud.hdr10_peak_nits","menu.skip_intro_bool"]),
      engine:newGroup("Advanced settings",["menu.perf_overlay","eng.async_compute","eng.fast_simulation","eng.mesh_multidraw","eng.char_graph","eng.waitable_swapchain","eng.gpu_profile"],
        ["eng.fg_earlier_depth","eng.fg_car_fix","eng.fg_edge_fix","eng.fsr_rtao","eng.aniso_all","eng.exact_fp","menu.recording_threads"]),
    };
    for(const [key,group] of Object.entries(groups))document.getElementById(`sub-${key}`).replaceChildren(group);

    $$("[data-field]").forEach((el) => {
      const ev = el.tagName === "INPUT" && el.type !== "checkbox" ? "input" : "change";
      el.addEventListener(ev, onSettingsDraftChange);
    });

    $$("[data-reset-field]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const fid = btn.dataset.resetField;
        if (fid in state.savedForm) {
          setFormFieldValue(fid, state.savedForm[fid]);
          onSettingsDraftChange();
        }
      });
    });
  }

  function buildSettingsPayloadFromForm(formMap, presetId, profile) {
    const aceOn = Boolean(formMap["eng.async_compute"]);
    const fastSimOn = Boolean(formMap["eng.fast_simulation"]);
    const fsr4On = Boolean(formMap["eng.fsr4_int8"]);
    return {
      settings: {
        picture: {
          resolution: formMap["pic.resolution"],
          upscaler: formMap["pic.upscaler"],
          upscaler_mode: formMap["pic.upscaler_mode"],
          frame_generation: formMap["pic.frame_generation"],
          frame_rate: formMap["pic.frame_rate"],
          upscaler_sharpening: formMap["pic.upscaler_sharpening"],
          ray_tracing: formMap["pic.ray_tracing"],
          texture_detail: formMap["pic.texture_detail"],
          shadow_cascade_res: formMap["pic.shadow_cascade_res"],
          distant_rt_shadows: formMap["pic.distant_rt_shadows"],
          draw_distance: formMap["pic.draw_distance"],
          crowd_density: formMap["pic.crowd_density"],
          traffic_density: formMap["pic.traffic_density"],
        },
        untested: {
          global_illumination_quality: formMap["unt.global_illumination_quality"],
          reflection_quality: formMap["unt.reflection_quality"],
          bvh_quality: formMap["unt.bvh_quality"],
          rt_directional_shadows: formMap["unt.rt_directional_shadows"],
          rt_local_shadows: formMap["unt.rt_local_shadows"],
          texture_streaming_quality: formMap["unt.texture_streaming_quality"],
          async_compute_enabled: aceOn ? "on" : "off",
        },
      },
      menu_style: {
        console_profile: formMap["menu.console_profile"],
        display_mode: formMap["menu.display_mode"],
        perf_overlay: formMap["menu.perf_overlay"],
        recording_threads: formMap["menu.recording_threads"],
        aniso: formMap["menu.aniso"],
        fast_simulation: fastSimOn ? "1" : "0",
        fsr4_int8: fsr4On ? "1" : "0",
        hdr: formMap["menu.hdr_bool"] ? "1" : "0",
        skip_intro: formMap["menu.skip_intro_bool"] ? "1" : "0",
        tearing: formMap["menu.tearing_bool"] ? "1" : "0",
      },
      profile: {
        active_preset: presetId,
        fov: profile.fov,
        engine: {
          ...profile.engine,
          async_compute: aceOn,
          fast_simulation: fastSimOn,
          fsr_version: String(formMap["eng.fsr_version"] || "auto"),
          fsr4_int8: fsr4On,
          mesh_multidraw: Boolean(formMap["eng.mesh_multidraw"]),
          char_graph: Boolean(formMap["eng.char_graph"]),
          fsr_rtao: String(formMap["eng.fsr_rtao"] || "off"),
          exact_fp: Boolean(formMap["eng.exact_fp"]),
          aniso_all: Boolean(formMap["eng.aniso_all"]),
          fg_earlier_depth: Boolean(formMap["eng.fg_earlier_depth"]),
          fg_car_fix: Boolean(formMap["eng.fg_car_fix"]),
          fg_edge_fix: Boolean(formMap["eng.fg_edge_fix"]),
          waitable_swapchain: Boolean(formMap["eng.waitable_swapchain"]),
          gpu_profile: Boolean(formMap["eng.gpu_profile"]),
        },
        audio: {
          ...profile.audio,
          spatial_mode: String(formMap["aud.spatial_mode"] || "auto"),
          hdr10_peak_nits: Number(formMap["aud.hdr10_peak_nits"] || 1000),
        },
      },
    };
  }

  function clearRevertCountdown() {
    if (state.revertTimerId) {
      clearInterval(state.revertTimerId);
      state.revertTimerId = null;
    }
  }

  function openKeepRevertDialog(prevSnapshot) {
    clearRevertCountdown();
    state.revertSnapshot = prevSnapshot;
    $("#keep-revert-desc").textContent="Your previous settings will return automatically when the timer runs out.";
    $("#btn-revert-now").textContent="Revert now";
    state.revertSecondsLeft = 15;
    const dlg = $("#keep-revert-dialog");
    const timerEl = $("#keep-revert-timer");
    if (!dlg) return;
    if (timerEl) timerEl.textContent = "15s";
    if (!dlg.open) dlg.showModal();

    const deadline=Date.now()+15000;
    state.revertTimerId = setInterval(() => {
      state.revertSecondsLeft = Math.ceil((deadline-Date.now())/1000);
      if (timerEl) timerEl.textContent = `${Math.max(0, state.revertSecondsLeft)}s`;
      if (state.revertSecondsLeft <= 0) {
        revertAppliedSettings();
      }
    }, 1000);
  }

  function confirmKeepSettings() {
    clearRevertCountdown();
    state.revertSnapshot = null;
    const dlg = $("#keep-revert-dialog");
    if (dlg?.open) dlg.close();
    toast("Settings confirmed", "ok");
  }

  async function revertAppliedSettings() {
    if(state.reverting||!state.revertSnapshot)return;
    clearRevertCountdown();
    const snap=state.revertSnapshot;
    const dlg=$("#keep-revert-dialog");
    state.reverting=true;
    $("#btn-revert-now").disabled=true;
    $("#btn-keep-changes").disabled=true;
    $("#keep-revert-timer").textContent="Reverting…";
    try{
      const res=await api("/api/settings",{
        method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify(snap.payload),
      });
      state.activePreset=snap.presetId;
      state.revertSnapshot=null;
      if(res.vram)state.vram=res.vram;
      updateHeroSummary();
      renderPresets();
      renderPlayFacts();
      await loadSettings(true);
      dlg.close();
      toast("Previous settings restored");
    }catch(err){
      $("#keep-revert-timer").textContent="Revert failed";
      $("#keep-revert-desc").textContent=`Couldn’t restore your settings. ${err.message} Try again or keep the new settings.`;
      $("#btn-revert-now").textContent="Try again";
    }finally{
      state.reverting=false;
      $("#btn-revert-now").disabled=false;
      $("#btn-keep-changes").disabled=false;
    }
  }

  async function saveSettings() {
    if(!state.settingsDirty||state.savingSettings||state.savingControls||state.reverting)return;
    const rows=$$("#tab-settings input[data-field]:not([type=checkbox])");
    for(const input of rows){
      const id=input.dataset.field;
      if(input.value===state.savedForm[id])continue;
      const raw=input.value.trim();
      const valid=id==="pic.frame_rate" ? /^(?:[0-9]{1,4}|unlimited|off|auto)$/i.test(raw) :
        id==="pic.upscaler_sharpening" ? /^(?:0?(\.\d+)?|1(\.0+)?)$/.test(raw)&&raw.length>0 :
        /^\d{1,5}$/.test(raw)&&Number(raw)>0;
      if(!valid){
        jumpToSetting(id);
        toast(id==="pic.frame_rate" ? "Enter a frame rate or Unlimited." :
          id==="pic.upscaler_sharpening" ? "Enter a sharpening strength from 0 to 1." : "Enter a positive HDR brightness in nits.","err");
        return;
      }
    }
    state.savingSettings=true;
    $("#tab-settings .workbench").inert=true;
    const draftForm = readAllSettingsForm();
    try {
      const current=await api("/api/settings?inspect=1");
      const profile=current.profile||{};
      const presetId=profile.active_preset||state.activePreset;
      const prevSnapshot={presetId,payload:buildSettingsPayloadFromForm(state.savedForm,presetId,profile)};
      const nextPayload=buildSettingsPayloadFromForm(draftForm,state.stagedPresetId||presetId,profile);
      // Only change the INI entries represented by this draft. Save precisely
      // the same entries for the 15-second revert, including any custom values.
      function keepEdits(saved, next, live) {
        for (const key of Object.keys(next)) {
          if (next[key]===saved[key]) {
            delete saved[key]; delete next[key];
          } else if (live?.[key]!=null) saved[key]=live[key];
        }
      }
      for(const section of ["picture","untested"]){
        keepEdits(prevSnapshot.payload.settings[section],nextPayload.settings[section],current.settings?.[section]);
      }
      keepEdits(prevSnapshot.payload.menu_style,nextPayload.menu_style,current.menu_style);
      for(const group of ["engine","audio"]){
        const saved=prevSnapshot.payload.profile[group];
        const next=nextPayload.profile[group];
        for(const key of Object.keys(next)){
          if(next[key]===saved[key])next[key]=profile[group]?.[key]??next[key];
          saved[key]=profile[group]?.[key]??saved[key];
        }
      }
      if(!state.stagedPresetId&&!Object.keys(draftForm).some(id=>
          /^(eng|aud)[.]/.test(id)&&draftForm[id]!==state.savedForm[id])){
        delete prevSnapshot.payload.profile;
        delete nextPayload.profile;
      }
      const savedRes = await api("/api/settings", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(nextPayload),
      });
      if (state.stagedPresetId) {
        state.activePreset = state.stagedPresetId;
      }
      if (savedRes.vram) state.vram = savedRes.vram;
      renderPresets();
      renderPlayFacts();
      updateHeroSummary();
      state.settingsDirty=false;
      openKeepRevertDialog(prevSnapshot);
      await loadSettings(true);
    } catch (err) {
      toast(`Save failed: ${err.message}`, "err");
    } finally {
      state.savingSettings=false;
      $("#tab-settings .workbench").inert=false;
    }
  }

  // ---- Searchable 32-Switch DARNER_* Debug Inspector (System View #sub-debug) ----
  async function loadDebugSwitches() {
    try {
      const data = await api("/api/debug-switches");
      state.debugSwitches = data;
      updateDebugBadge();
      renderDebugSwitches();
    } catch (err) {
      toast(`Debug switches load failed: ${err.message}`, "err");
    }
  }

  function updateDebugBadge() {
    const cnt = Number(state.debugSwitches?.modified_count || 0);
    const badge = $("#debug-mod-badge");
    if (badge) badge.textContent = "";
    requestAnimationFrame(syncAllIndicators);
  }

  async function saveDebugOverrides(nextOverrides, msg = "Runtime switch updated") {
    try {
      const data = await api("/api/debug-switches", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ overrides: nextOverrides }),
      });
      state.debugSwitches = data;
      updateDebugBadge();
      renderDebugSwitches();
      toast(msg, "ok");
    } catch (err) {
      toast(err.message, "err");
    }
  }

  async function resetAllDebugSwitches() {
    if(!await confirmAction("Reset all switches?", "This removes every custom runtime override and restores the defaults.", "Reset switches"))return;
    try {
      const data = await api("/api/debug-switches", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ reset_all: true }),
      });
      state.debugSwitches = data;
      updateDebugBadge();
      renderDebugSwitches();
      toast("Reset all runtime switches to safe defaults", "ok");
    } catch (err) {
      toast(err.message, "err");
    }
  }

  function renderDebugSwitches() {
    const root = $("#sub-debug");
    if (!root) return;
    const customOpen=$("#debug-extra")?.open;
    const customValue=$("#debug-custom-kv")?.value||"";
    const ds = state.debugSwitches || { switches: [], categories: ["All", "Modified"], overrides: {}, modified_count: 0 };
    const switches = ds.switches || [];
    const cats = ds.categories || ["All", "Modified"];
    if(!cats.includes(state.debugCategory))state.debugCategory="All";
    const q = state.debugSearch.trim().toLowerCase();

    const filtered = switches.filter((s) => {
      if (state.debugCategory === "Modified" && !s.modified) return false;
      if (state.debugCategory !== "All" && state.debugCategory !== "Modified" && s.category !== state.debugCategory) return false;
      if (q) {
        const hay = `${s.name} ${s.category} ${s.summary} ${s.default} ${s.override}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });

    const controlFor = (s) => {
      if (s.kind === "bool") {
        const isDef = !s.modified;
        const isOn = s.modified && s.override === "1";
        const isOff = s.modified && s.override === "0";
        return `
          <div class="tri-seg" role="group" aria-label="${esc(s.name)}">
            <button class="tri-btn ${isDef ? "active" : ""}" data-dbg-set="${esc(s.name)}" data-dbg-val="" aria-pressed="${isDef}" type="button">Default${["0","1"].includes(s.default)?(s.default==="1"?" (on)":" (off)"):""}</button>
            <button class="tri-btn ${isOn ? "active on" : ""}" data-dbg-set="${esc(s.name)}" data-dbg-val="1" aria-pressed="${isOn}" type="button">On</button>
            <button class="tri-btn ${isOff ? "active" : ""}" data-dbg-set="${esc(s.name)}" data-dbg-val="0" aria-pressed="${isOff}" type="button">Off</button>
          </div>`;
      }
      if (s.kind === "enum" && (s.options || []).length) {
        return `
          <select class="select mono-input" aria-label="${esc(s.name)}" data-dbg-select="${esc(s.name)}">
            <option value="" ${!s.modified ? "selected" : ""}>Default (${esc(s.default)})</option>
            ${s.options.map((o) => `<option value="${esc(o)}" ${s.modified && s.override === o ? "selected" : ""}>${esc(o)}</option>`).join("")}
          </select>`;
      }
      return `<input class="input mono-input" aria-label="${esc(s.name)}" data-dbg-input="${esc(s.name)}" placeholder="${esc(s.default || "auto")}" value="${esc(s.override || "")}" />`;
    };

    root.innerHTML = `
      <div class="debug-toolbar">
        <input type="search" id="debug-search" class="input search-input" aria-label="Search runtime switches" placeholder="Search switches" value="${esc(state.debugSearch)}" />
        <select class="select" id="debug-category" aria-label="Switch category">
          ${cats.map(c=>`<option value="${esc(c)}" ${c===state.debugCategory?"selected":""}>${esc(c==="All"?"All categories":c==="Modified"?`Modified (${ds.modified_count||0})`:c)}</option>`).join("")}
        </select>
        <button class="btn subtle" id="btn-debug-reset-all" type="button" ${ds.modified_count?"":"hidden"}>Reset all</button>
      </div>
      <details id="debug-extra" class="expandable" ${customOpen?"open":""}>
      <summary>Custom override</summary>
      <form class="debug-custom-bar" id="debug-custom-form" autocomplete="off">
        <input class="input mono-input" id="debug-custom-kv" placeholder="DARNER_DIRECT_HOME=1" aria-label="Custom runtime override" value="${esc(customValue)}" />
        <button class="btn subtle sm" type="submit">Add Override</button>
      </form></details>

      <div class="debug-list">
        ${
          filtered.length
            ? filtered
                .map(
                  (s) => `
          <div class="debug-row ${s.modified ? "modified" : ""}">
            <details class="debug-info">
              <summary class="debug-name">${esc(s.name)}</summary>
              <div class="debug-head">
                <span class="tag">${esc(s.category)}</span>
                ${s.default ? `<span class="tag tabular">Default: ${esc(s.default)}</span>` : ""}
                ${s.modified ? `<span class="tag gold tabular">Active: ${esc(s.override)}</span>` : ""}
              </div>
              <div class="debug-desc">${esc(s.summary || "")}</div>
            </details>
            <div class="debug-ctrl">
              ${controlFor(s)}
              ${s.modified ? `<button class="btn-link" data-dbg-reset="${esc(s.name)}" type="button">Reset</button>` : ""}
            </div>
          </div>`,
                )
                .join("")
            : `<div class="empty-state">No runtime switches match "${esc(state.debugSearch)}".</div>`
        }
      </div>
    `;

    const searchEl = $("#debug-search");
    if (searchEl) {
      searchEl.addEventListener("input", (e) => {
        state.debugSearch = e.target.value;
        const caret = searchEl.selectionStart;
        renderDebugSwitches();
        const refocused = $("#debug-search");
        if (refocused) {
          refocused.focus();
          if (caret !== null) refocused.setSelectionRange(caret, caret);
        }
      });
    }

    $("#btn-debug-reset-all")?.addEventListener("click", resetAllDebugSwitches);

    $("#debug-category").addEventListener("change",e=>{
      state.debugCategory=e.target.value;
      renderDebugSwitches();
      $("#debug-category").focus({preventScroll:true});
    });

    $$("[data-dbg-set]").forEach((btn) =>
      btn.addEventListener("click", () => {
        const name = btn.dataset.dbgSet;
        const val = btn.dataset.dbgVal;
        const next = { ...(state.debugSwitches.overrides || {}) };
        if (!val) delete next[name];
        else next[name] = val;
        saveDebugOverrides(next, val ? `${name}=${val}` : `${name} reset to default`);
      }),
    );

    $$("[data-dbg-select]").forEach((sel) =>
      sel.addEventListener("change", () => {
        const name = sel.dataset.dbgSelect;
        const val = sel.value;
        const next = { ...(state.debugSwitches.overrides || {}) };
        if (!val) delete next[name];
        else next[name] = val;
        saveDebugOverrides(next, val ? `${name}=${val}` : `${name} reset to default`);
      }),
    );

    $$("[data-dbg-input]").forEach((inp) =>
      inp.addEventListener("change", () => {
        const name = inp.dataset.dbgInput;
        const val = inp.value.trim();
        const next = { ...(state.debugSwitches.overrides || {}) };
        if (!val) delete next[name];
        else next[name] = val;
        saveDebugOverrides(next, val ? `${name}=${val}` : `${name} reset to default`);
      }),
    );

    $$("[data-dbg-reset]").forEach((btn) =>
      btn.addEventListener("click", () => {
        const name = btn.dataset.dbgReset;
        const next = { ...(state.debugSwitches.overrides || {}) };
        delete next[name];
        saveDebugOverrides(next, `${name} reset to default`);
      }),
    );

    $("#debug-custom-form")?.addEventListener("submit", (e) => {
      e.preventDefault();
      const raw = ($("#debug-custom-kv")?.value || "").trim();
      const eq = raw.indexOf("=");
      if (eq <= 0) {
        toast("Enter NAME=VALUE (e.g. DARNER_DIRECT_HOME=1)", "err");
        return;
      }
      const k = raw.slice(0, eq).trim().toUpperCase();
      const v = raw.slice(eq + 1).trim();
      const next = { ...(state.debugSwitches.overrides || {}), [k]: v };
      saveDebugOverrides(next, `Added ${k}=${v}`);
    });
  }

  // ---- F4 Personal Garage & Bookmarks ----
  async function loadGarageAndBookmarks(){
    for(const key of ["garage","bookmarks"]){
      if(trainerChanged(key)||state.requestEpoch[key])continue;
      state.requestEpoch[key]=true;
      try{
        const result=await api(`/api/${key}`);
        if(trainerChanged(key))continue;
        state.trainerSaved[key]=result.items||[];
        state[key]=structuredClone(state.trainerSaved[key]);
        renderTrainer(key);
      }catch(err){
        toast(`Couldn’t read ${key}. ${err.message}`,"err");
      }finally{state.requestEpoch[key]=false;}
    }
  }

  function trainerChanged(key){
    return Boolean(state.trainerSaved[key]) && JSON.stringify(state[key])!==JSON.stringify(state.trainerSaved[key]);
  }

  function trainerActions(){
    for(const el of $$("[data-trainer]")){
      const key=el.dataset.trainer;
      el.querySelector(".trainer-actions").hidden=!trainerChanged(key);
      el.querySelector(".group-head button").disabled=!state.trainerSaved[key]||(key==="garage"&&state.garage.length>=16);
    }
    $("#nav-mod-badge").classList.toggle("pending",trainerChanged("garage")||trainerChanged("bookmarks"));
  }

  function renderTrainer(key,editing=-1){
    const cars=key==="garage";
    const list=$(`#${key}-list`);
    const rows=state[key];
    $(cars?"#garage-count":"#bm-count").textContent=cars?`${rows.length} / 16`:String(rows.length);
    const field=(item,id,label,width=1)=>{
      const hex=["model_key","primary_paint","secondary_paint","armor","boost"].includes(id);
      const maxLength=id==="model_key"?16:8;
      const type=hex?`maxlength="${maxLength}" pattern="[a-fA-F0-9]{1,${maxLength}}"`:
        id==="name"?'maxlength="64"':'type="number" step="any"';
      return `<label style="grid-column:span ${width}"><span class="field-lbl">${label}</span>
        <input class="input tabular" data-trainer-key="${id}" ${type} required value="${esc(item[id])}"></label>`;
    };
    list.innerHTML=rows.map((item,i)=>`
      <details class="trainer-item extra-rows" name="${key}-editor" data-item="${i}" ${i===editing?"open":""}>
        <summary>${icon(cars?"drive":"bookmark")}<span>${esc(item.name)}</span></summary>
        <div class="trainer-grid">
          ${field(item,"name","Name",cars?2:4)}
          ${cars?field(item,"model_key","Model ID (hex)",2)+field(item,"primary_paint","Primary paint")+
            field(item,"secondary_paint","Secondary paint")+field(item,"armor","Armor")+field(item,"boost","Boost"):""}
          ${field(item,"x","X")}${field(item,"y","Y")}${field(item,"z","Z")}${field(item,"heading_deg","Heading")}
        </div>
        <button type="button" data-remove class="btn-link">Remove ${cars?"car":"bookmark"}</button>
      </details>`).join("")||`<div class="empty-state">No ${cars?"cars":"bookmarks"} saved. Add one here or press <kbd>F4</kbd> in game.</div>`;
    if(editing>=0){
      const first=list.querySelector("details[open] input");
      first?.focus();first?.select();
    }
    trainerActions();
  }

  function initTrainer(){
    for(const section of $$("[data-trainer]")){
      const key=section.dataset.trainer;
      const cars=key==="garage";
      section.querySelector(".group-head button").addEventListener("click",()=>{
        if(cars&&state.garage.length>=16)return;
        const fresh={name:`${cars?"Car":"Spot"} ${state[key].length+1}`,x:0,y:0,z:cars?10:12,heading_deg:0};
        if(cars)Object.assign(fresh,{
          model_key:"00000000B1D95DA0",primary_paint:"00000000",secondary_paint:"00000000",
          tint:"00000000",armor:"00000000",tyres:"00000000",glass:"00000000",boost:"00000000"
        });
        state[key].push(fresh);
        renderTrainer(key,state[key].length-1);
      });
      section.addEventListener("input",e=>{
        const id=e.target.dataset.trainerKey;
        if(!id)return;
        const item=e.target.closest("[data-item]");
        const val=e.target.value;
        state[key][item.dataset.item][id]=e.target.type==="number"&&val!==""?Number(val):val;
        if(id==="name")item.querySelector("summary span").textContent=val||"Untitled";
        trainerActions();
      });
      section.addEventListener("click",e=>{
        if(!e.target.closest("[data-remove]"))return;
        state[key].splice(Number(e.target.closest("[data-item]").dataset.item),1);
        renderTrainer(key);
      });
      section.querySelector("[data-undo]").addEventListener("click",()=>{
        state[key]=structuredClone(state.trainerSaved[key]);
        renderTrainer(key);
      });
      section.querySelector(".trainer-actions .primary").addEventListener("click",async()=>{
        for(const input of section.querySelectorAll("input")){
          const model=input.dataset.trainerKey==="model_key";
          if(!input.checkValidity()||(model && /^0+$/.test(input.value))){
            input.closest("details").open=true;
            input.focus();
            toast(model?"Enter a nonzero hexadecimal model ID.":"Check the highlighted field.","err");
            return;
          }
        }
        section.inert=true;
        try{
          const res=await api(`/api/${key}`,{
            method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({items:state[key]}),
          });
          state.trainerSaved[key]=res.items||[];
          state[key]=structuredClone(state.trainerSaved[key]);
          renderTrainer(key);
          toast(cars?"Garage saved":"Bookmarks saved","ok");
        }catch(err){
          toast(`Save failed. ${err.message}`,"err");
        }finally{section.inert=false;}
      });
    }
  }

  // ---- Credits ----
  async function loadCredits() {
    if (state.credits) return;
    try {
      const c = await api("/api/credits");
      state.credits = c;
      $("#upstream-grid").innerHTML = (c.upstream || [])
        .map((u) => `<div class="credit-card"><div class="credit-name">${esc(u.name)}</div><div class="credit-role">${esc(u.role)}</div><a class="credit-link" href="${esc(u.url)}" target="_blank" rel="noopener">${esc(u.url)} ↗</a></div>`)
        .join("");
      $("#arch-grid").innerHTML = (c.architecture || [])
        .map((a) => `<div class="credit-card"><div class="credit-name">${esc(a.title)}</div><div class="credit-role">${esc(a.detail)}</div></div>`)
        .join("");
      $("#community-table tbody").innerHTML = (c.community_mods || [])
        .map((m) => `<tr><td>${esc(m.index)}</td><td><strong>${esc(m.name)}</strong></td><td>${esc(m.author)}</td><td>${esc(m.category)}</td><td><span class="tag">${esc(m.loader)}</span></td><td>${m.url ? `<a href="${esc(m.url)}" target="_blank" rel="noopener">Official ↗</a>` : "—"}</td></tr>`)
        .join("");
    } catch (err) {
      toast(`Credits error: ${err.message}`, "err");
    }
  }

  // ---- RPF9 Studio ----
  async function loadRpf9() {
    const sum = $("#rpf9-summary");
    try {
      const data = await api("/api/rpf9");
      state.rpf9 = data;
      renderSystemReadiness();
      if (!sum) return;
      const o6 = data.opensix || {};
      sum.textContent=`${data.active_count||0} active · mods/override/`;
      $("#archive-count").textContent=`Game archives · ${data.valid_rpf9_count} of ${data.archive_count} verified`;
      renderRpf9(data);
    } catch (err) {
      if (sum) sum.textContent = `RPF9 scan error: ${err.message}`;
    }
  }

  function renderRpf9(data) {
    const o6 = data.opensix || {};
    const btnLaunch = $("#btn-opensix-launch");
    const btnGet = $("#btn-opensix-get");
    if (btnLaunch && btnGet) {
      btnLaunch.classList.toggle("hidden", !o6.detected);
      btnGet.classList.toggle("hidden", !!o6.detected);
    }
    const bridge = $("#opensix-bridge");
    if (bridge) {
      const packs = o6.o6lite_packs || [];
      const o6mods = o6.o6mods || [];
      bridge.innerHTML = `
        <div class="opensix-top">
          <div class="opensix-title-row">
            <span class="tag gold">OpenSix O6LITE1</span>
            <span class="muted-sm">${o6.detected ? "Local install detected" : "No local installation found"}</span>
            ${o6.total_saved_gib > 0 ? `<span class="tag mint tabular">${o6.total_saved_gib} GB Saved</span>` : ""}
            ${o6.has_opensix_lite_txt ? `<span class="tag tabular">opensix-lite.txt (${o6.opensix_lite_entries})</span>` : ""}
            ${o6mods.length ? `<span class="tag tabular">${o6mods.length} .o6mod</span>` : ""}
          </div>
        </div>
        ${packs.length ? `<div class="rpf9-list">${packs.map((p) => `
          <div class="rpf9-row">
            <div class="rpf9-meta">
              <span class="rpf9-name">${esc(p.rpf_name)} <span class="muted-sm">(${esc(p.meta_file)})</span></span>
              <span class="muted-sm tabular">Base ${p.base_gib} GiB + Tail ${p.tail_mib} MiB → ${p.virtual_gib} GiB · ${esc(p.status)}</span>
            </div>
            <div class="rpf9-ctrl">
              ${p.ready ? `<span class="tag mint tabular">−${p.saved_gib} GB</span>` : `<span class="tag">Standby</span>`}
            </div>
          </div>`).join("")}</div>` : `<div class="muted-sm">Place OpenSix <code>.o6meta</code> + <code>.o6tail</code> packs in <code>mods/</code> to load them without replacing game archives.</div>`}
      `;
    }

    const ovrEl = $("#rpf9-overrides");
    const arcEl = $("#rpf9-archives");
    const overrides = data.overrides || [];
    const archives = data.archives || [];

    if (ovrEl) {
      ovrEl.innerHTML = overrides.length
        ? overrides
            .map(
              (o) => `
          <div class="rpf9-row">
            <div class="rpf9-meta">
              <span class="rpf9-name">${esc(o.rel_path)}</span>
              <span class="muted-sm tabular">${o.size_mib >= 0.05 ? `${o.size_mib} MiB` : `${o.size_bytes} B`}${o.is_rpf ? (o.valid_rpf9 ? " · 9FPR" : " · non-RPF9") : ""}</span>
            </div>
            <div class="rpf9-ctrl">
              <label class="switch" title="${o.enabled ? "Disable override" : "Enable override"}">
                <input type="checkbox" aria-label="Enable ${esc(o.rel_path)}" data-rpf9-toggle="${esc(o.rel_path)}" ${o.enabled ? "checked" : ""} />
                <span class="slider"></span>
              </label>
              <button class="btn-link" data-rpf9-remove="${esc(o.rel_path)}" type="button">Remove</button>
            </div>
          </div>`,
            )
            .join("")
        : `<div class="empty-state">No file overrides yet.</div>`;
    }

    if (arcEl) {
      arcEl.innerHTML = archives.length
        ? archives
            .map(
              (a) => `
          <div class="rpf9-row">
            <div class="rpf9-meta">
              <span class="rpf9-name">${esc(a.name)}</span>
              <span class="muted-sm tabular">${a.size_mib} MiB · ${esc(a.version || "")}</span>
            </div>
            <div class="rpf9-ctrl">
              ${a.o6lite_active ? `<span class="tag mint">O6LITE1</span>` : ""}
              ${a.overridden ? `<span class="tag gold">Overridden</span>` : ""}
              <span class="tag ${a.valid_rpf9 ? "mint" : ""}">${a.valid_rpf9 ? "9FPR" : "Unknown"}</span>
            </div>
          </div>`,
            )
            .join("")
        : `<div class="empty-state">No retail <code>*.rpf</code> archives found.</div>`;
    }

    $$("[data-rpf9-toggle]").forEach((cb) =>
      cb.addEventListener("change", async () => {
        try {
          await api("/api/rpf9/toggle", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ rel_path: cb.dataset.rpf9Toggle, enabled: cb.checked }),
          });
          toast(`${cb.checked ? "Enabled" : "Disabled"} override ${cb.dataset.rpf9Toggle}`, "ok");
          await loadRpf9();
        } catch (err) {
          toast(`Override toggle failed: ${err.message}`, "err");
          cb.checked = !cb.checked;
        }
      }),
    );

    $$("[data-rpf9-remove]").forEach((btn) =>
      btn.addEventListener("click", async () => {
        try {
          if(!await confirmAction("Remove file override?", `This removes ${btn.dataset.rpf9Remove} from the overrides folder.`,"Remove"))return;
          await api("/api/rpf9/remove", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ rel_path: btn.dataset.rpf9Remove }),
          });
          toast(`Removed override ${btn.dataset.rpf9Remove}`, "ok");
          await loadRpf9();
        } catch (err) {
          toast(`Remove failed: ${err.message}`, "err");
        }
      }),
    );
  }

  function initRpf9Dropzone() {
    const dz = $("#rpf9-dropzone");
    const fi = $("#rpf9-file-input");
    if (!dz || !fi) return;
    const upload = async (files) => {
      for (const file of Array.from(files)) {
        try {
          const buf = await file.arrayBuffer();
          await api("/api/rpf9/upload", {
            method: "POST",
            headers: {
              "Content-Type": "application/octet-stream",
              "X-Filename": encodeURIComponent(file.name),
            },
            body: buf,
          });
          toast(`Installed virtual override: ${file.name}`, "ok");
        } catch (err) {
          toast(`Override upload failed: ${err.message}`, "err");
        }
      }
      await loadRpf9();
    };
    dz.addEventListener("click", () => fi.click());
    dz.addEventListener("keydown", (e) => {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        fi.click();
      }
    });
    dz.addEventListener("dragover", (e) => {
      e.preventDefault();
      dz.classList.add("dragover");
    });
    dz.addEventListener("dragleave", () => dz.classList.remove("dragover"));
    dz.addEventListener("drop", (e) => {
      e.preventDefault();
      dz.classList.remove("dragover");
      if (e.dataTransfer?.files?.length) upload(e.dataTransfer.files);
    });
    fi.addEventListener("change", () => {
      if (fi.files?.length) upload(fi.files);
      fi.value = "";
    });
  }

  // ---- Keyboard-First Command Palette (Ctrl+K — Zero Animation) ----
  const settingAliases={
    "pic.frame_rate":"fps limit frames per second framerate cap",
    "pic.frame_generation":"fg fps interpolation",
    "pic.upscaler":"fsr dlss scaling",
    "pic.upscaler_mode":"fsr dlss rendering scale native aa",
    "pic.ray_tracing":"rt raytracing",
    "pic.resolution":"screen size 1080p 1440p 4k",
    "pic.traffic_density":"vehicles cars",
    "menu.tearing_bool":"vsync variable refresh rate",
    "menu.perf_overlay":"fps statistics hud",
    "menu.display_mode":"fullscreen borderless windowed",
    "pic.crowd_density":"people pedestrians",
    "aud.spatial_mode":"sound headphones speakers",
    "eng.async_compute":"ace",
  };
  const controlIndex={
    "mouse_linear_look": [
      "mouse",
      "Linear mouse look (1:1)"
    ],
    "sensitivity": [
      "mouse",
      "Look sensitivity"
    ],
    "aim_sensitivity": [
      "mouse",
      "Aim down sights"
    ],
    "scope_sensitivity": [
      "mouse",
      "Scope sensitivity"
    ],
    "vehicle_sensitivity": [
      "mouse",
      "Vehicle camera"
    ],
    "vertical_sensitivity": [
      "mouse",
      "Vertical sensitivity"
    ],
    "tk_wheel_sensitivity": [
      "mouse",
      "Weapon and radio wheel"
    ],
    "phone_navigation_sensitivity": [
      "mouse",
      "Phone and menu cursor"
    ],
    "zoom_scale": [
      "mouse",
      "Adjust sensitivity when zooming"
    ],
    "invert_y": [
      "mouse",
      "Invert vertical look"
    ],
    "lmb_melee": [
      "mouse",
      "Unarmed left click"
    ],
    "pc_controls": [
      "camera",
      "Input mode"
    ],
    "prompts": [
      "camera",
      "Button prompts"
    ],
    "native_first_person": [
      "camera",
      "First-person view"
    ],
    "vehicle_auto_center": [
      "camera",
      "Center vehicle camera"
    ],
    "third_person_fov": [
      "camera",
      "On foot"
    ],
    "vehicle_fov": [
      "camera",
      "In vehicle"
    ],
    "first_person_vehicle_fov": [
      "camera",
      "Cockpit and hood"
    ],
    "vehicle_speed_fov": [
      "camera",
      "Speed effect"
    ],
    "rt_strength": [
      "driving",
      "Throttle limit (RT or W)"
    ],
    "lt_strength": [
      "driving",
      "Brake limit (LT or S)"
    ],
    "tk_steer_ramp_ms": [
      "driving",
      "Steering ramp"
    ],
    "tk_walk_scale": [
      "driving",
      "Walking speed"
    ],
    "tk_map_pan_speed": [
      "driving",
      "Map drag speed"
    ],
    "tk_map_edge_pan_speed": [
      "driving",
      "Map edge speed"
    ]
  };

  function focusJumpTarget(tab){
    const jump=state.jump;
    if(!jump||tab!==state.activeTab||jump.tab!==tab)return;
    const input=$(jump.selector);
    if(!input)return;
    state.jump=null;
    if(tab==="settings")switchSettingsSubTab(input.closest(".subpanel").id.slice(4));
    const details=input.closest("details.extra-rows");
    if(details)details.open=true;
    const row=input.closest(".set-row,.ctrl-row");
    row.scrollIntoView({block:"center",behavior:"instant"});
    input.focus({preventScroll:true});
    row.classList.add("highlighted");
    setTimeout(()=>row.classList.remove("highlighted"),1700);
  }

  function jumpToSetting(id){
    state.jump={tab:"settings",selector:`[data-field="${CSS.escape(id)}"]`};
    if(state.activeTab==="settings" && $(state.jump.selector)){
      focusJumpTarget("settings");return;
    }
    switchTab("settings");
    if(state.settingsDirty||state.savingSettings)focusJumpTarget("settings");
  }

  function jumpToControl(key,pane){
    state.jump={tab:"controls",pane,selector:`[data-ctrl-key="${CSS.escape(key)}"]`};
    switchTab("controls",pane);
    if(state.controlsDirty||state.savingControls)focusJumpTarget("controls");
  }

  function buildCommandCatalog(suggestionsOnly){
    const items=[];
    function add(title,area,glyph,run,keywords=""){
      items.push({title,area,glyph,run,keywords});
    }
    const go=(tab,pane)=>()=>switchTab(tab,pane);
    // Empty searches should never put a write or a process launch under Enter.
    add("Graphics presets","Play","tune",openPresets,"compare performance reference vram");
    add("Camera and field of view","Controls","camera",go("controls","camera"),"fov stock console");
    add("Save backups","Saves","backup",go("saves","vault"),"vault restore history snapshot");
    add("Benchmark","Tools","activity",go("benchmark","history"),"sessions frame time fps 1% low history");
    add("System overview","Tools","chip",go("system","health"),"hardware driver gpu readiness checks");
    if(suggestionsOnly)return items;
    add("Play","Home","play",go("play"));
    for(const button of $$("#settings-subtabs [data-sub]")){
      add(button.textContent.trim(),"Settings",button.dataset.sub==="audio"?"sound":"tune",()=>{
        switchTab("settings");
        switchSettingsSubTab(button.dataset.sub);
      });
    }
    const panels=[
      ["Mouse sensitivity","controls","mouse","mouse","look aim ads"],
      ["Movement","controls","driving","drive","walking steering throttle triggers"],
      ["Keyboard shortcuts","controls","shortcuts","keyboard","hotkeys bindings f1 f3 f4 f11"],
      ["Slots and profiles","saves","profiles","save","active game save files"],
      ["Import saves","saves","import","import","cross port"],
      ["Mod Forge","mods","forge","box","installed catalog addons"],
      ["Garage","mods","garage","drive","vehicle cars addons vicerpf"],
      ["File overrides","mods","overrides","layers","opensix rpf9"],
      ["F4 trainer","mods","trainer","bookmark","personal garage bookmarks teleport"],
      ["GPU passes","benchmark","gpu","chip","ace telemetry graphics"],
      ["F11 captures","benchmark","captures","image","gallery f11 screenshots"],
      ["Runtime switches","system","switches","tune","environment debug darner"],
      ["Console","system","logs","terminal","log logs output stream"],
      ["About","system","about","info","credits authors"],
    ];
    for(const [title,tab,pane,glyph,keywords] of panels){
      add(title,tab[0].toUpperCase()+tab.slice(1),glyph,go(tab,pane),keywords);
    }
    for(const [key,meta] of Object.entries(SETTING_META)){
      add(meta.label,"Settings","tune",()=>jumpToSetting(key),key+" "+(settingAliases[key]||""));
    }
    for(const [key,[pane,label]] of Object.entries(controlIndex)){
      add(label,"Controls",pane==="mouse"?"mouse":pane==="camera"?"camera":"drive",
        ()=>jumpToControl(key,pane),key+(key.includes("fov")?" field of view":"")+(key==="aim_sensitivity"?" ads":""));
    }
    if(!state.running&&!state.launching&&state.crashDoctor.has_recent_crash&&!state.crashDoctor.latest?.dismissed){
      add("Review last crash","Crash Doctor","pulse",()=>$("#crash-dialog").showModal(),"recovery heal error fix");
    }
    add("Launch preview","Play","terminal",runDryRunPreview,"dry run command environment");
    if(!state.running&&!state.launching){
      add("Auto-Tune","Play","sparkle",runAutoOptimize,"optimize display gpu");
      add("Create save backup","Saves","backup",()=>{
        switchTab("saves","vault");
        createSaveBackup("");
      },"snapshot");
    }
    if(state.running)add("Stop game","Action","stop",stopGame,"end session");
    else add("Launch Solstice VI","Action","play",launchGame,"play game");
    add("Check hardware again","System","refresh",()=>{
      switchTab("system","health");loadHealth(true);
    },"probe refresh");
    add("Open vicerpf","Garage","drive",()=>$("#btn-vicerpf-gui")?.click(),"desktop gui tool");
    for(const theme of THEMES) add(theme.name,"Theme","palette",()=>applyTheme(theme.id,true),theme.sub+" appearance colors");
    const folders={runtime:"Runtime",saves:"Save files",mods:"Mods",captures:"F11 captures",logs:"Logs"};
    for (const [kind,name] of Object.entries(folders))add(`Open ${name.toLowerCase()} folder`,"Folders","folder",()=>openStudioPath(kind),"explorer");
    for(const p of state.presets)add(p.name,"Preset","tune",()=>openPresets(p.id),PRESET_SHORT[p.id]||"");
    for(const sw of state.debugSwitches?.switches||[]){
      add(sw.name,"Switch","tune",()=>{
        state.debugCategory="All";
        state.debugSearch=sw.name;
        switchTab("system","switches");
        renderDebugSwitches();
      },sw.category+" "+sw.summary);
    }
    for(const car of state.vicerpf?.cars||[]){
      add(car.shown||car.name,"Garage","drive",()=>{
        switchTab("mods","garage");
        $("#vicerpf-cars-list")?.scrollIntoView({block:"nearest"});
      },car.name+" "+car.mod_name);
    }
    for(const m of state.modsData.mods||[]){
      add(m.name,"Mods","box",()=>{
        state.modCategory="All";
        state.modFilterMode="all";
        state.modSearch=m.name;
        state.openModAfterSearch=m.id;
        $("#mod-search").value=m.name;
        $$("#mod-mode-pills .pill").forEach(b=>b.classList.toggle("active",b.dataset.mode==="all"));
        switchTab("mods","forge");
        renderMods();
      },[m.category,m.loader,m.author].join(" "));
    }
    return items;
  }

  function renderCommandResults(){
    const input=$("#cmd-input"),box=$("#cmd-results");
    const normalize=s=>String(s).toLowerCase().replace(/[\s._/-]+/g," ").trim();
    const q=normalize(input.value);
    const tokens=q.split(" ");
    const rank=item=>{
      const title=normalize(item.title);
      const hay=normalize([item.title,item.area,item.keywords].join(" "));
      return title===q?0:title.startsWith(q)?1:title.includes(q)?2:
        tokens.every(t=>title.includes(t))?3:tokens.every(t=>hay.includes(t))?4:5;
    };
    const all=buildCommandCatalog(!q);
    state.cmdItems=q?all.map(item=>({item,score:rank(item)}))
      .filter(x=>x.score<5).sort((a,b)=>a.score-b.score).slice(0,40).map(x=>x.item):all;
    if(state.cmdSelected>=state.cmdItems.length)state.cmdSelected=0;
    box.scrollTop=0;
    input.removeAttribute("aria-activedescendant");
    if(!state.cmdItems.length){
      box.innerHTML='<div class="empty-state">No matches. Try another name or keyword.</div>';
      return;
    }
    box.innerHTML=(!q?'<div class="cmd-group-lbl">Quick access</div>':"")+state.cmdItems.map((item,i)=>`
      <button class="cmd-item" id="command-${i}" data-cmd-idx="${i}" role="option" tabindex="-1" type="button">
        ${icon(item.glyph)}<span class="cmd-item-title">${esc(item.title)}</span>
        <span class="cmd-item-tag">${esc(item.area)}</span>
      </button>`).join("");
    for(const btn of box.querySelectorAll("button")){
      btn.addEventListener("click",()=>executeCommand(Number(btn.dataset.cmdIdx)));
      btn.addEventListener("pointermove",()=>{
        const n=Number(btn.dataset.cmdIdx);
        if(n!==state.cmdSelected){state.cmdSelected=n;updateCmdSelectionDom(false);}
      });
    }
    updateCmdSelectionDom(false);
  }

  function updateCmdSelectionDom(scroll=true){
    for(const btn of $$("[data-cmd-idx]")){
      const on=Number(btn.dataset.cmdIdx)===state.cmdSelected;
      btn.classList.toggle("selected",on);
      btn.setAttribute("aria-selected",String(on));
      if(on){
        $("#cmd-input").setAttribute("aria-activedescendant",btn.id);
        if(scroll)btn.scrollIntoView({block:"nearest"});
      }
    }
  }

  function openCommandPalette() {
    const dlg = $("#cmd-palette");
    const inp = $("#cmd-input");
    if (!dlg || !inp) return;
    closeAllPopovers();
    if (dlg.open) {
      dlg.close();
      return;
    }
    inp.value = "";
    state.cmdSelected = 0;
    renderCommandResults();
    dlg.showModal();
    inp.focus();
  }

  function executeCommand(idx) {
    const item=state.cmdItems[idx];
    if(!item)return;
    const dlg = $("#cmd-palette");
    if (dlg?.open) dlg.close();
    if (item && typeof item.run === "function") item.run();
  }

  function initCommandPaletteAndShortcuts() {
    const dlg = $("#cmd-palette");
    const inp = $("#cmd-input");
    $("#btn-cmd-open")?.addEventListener("click", openCommandPalette);

    document.addEventListener("keydown", (e) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        if (!$("dialog[open]:not(#cmd-palette)")) openCommandPalette();
        return;
      }
      // `/` quick-focuses Settings search when not typing in an input/textarea/select
      if (e.key === "/" && !e.ctrlKey && !e.metaKey && !e.altKey) {
        const tag = (document.activeElement?.tagName || "").toUpperCase();
        const anyModalOpen = Boolean($("dialog[open]"));
        if (!anyModalOpen && !["INPUT", "TEXTAREA", "SELECT"].includes(tag)) {
          e.preventDefault();
          if (state.activeTab !== "settings") switchTab("settings");
          requestAnimationFrame(()=>{
            const input=$("#settings-search");
            input.focus();
            input.select();
          });
        }
      }
    });

    inp?.addEventListener("input", () => {
      state.cmdSelected = 0;
      renderCommandResults();
    });

    inp?.addEventListener("keydown", (e) => {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        if (state.cmdItems.length) {
          state.cmdSelected = (state.cmdSelected + 1) % state.cmdItems.length;
          updateCmdSelectionDom();
        }
      } else if (e.key === "ArrowUp") {
        e.preventDefault();
        if (state.cmdItems.length) {
          state.cmdSelected = (state.cmdSelected - 1 + state.cmdItems.length) % state.cmdItems.length;
          updateCmdSelectionDom();
        }
      } else if (e.key === "Enter") {
        e.preventDefault();
        executeCommand(state.cmdSelected);
      }
    });

    dlg?.addEventListener("click", (e) => {
      if (e.target === dlg) dlg.close();
    });
  }

  // ---- Wire Interactive Controls Across All 7 Views ----
  function wireControls() {
    $("#btn-refresh-health")?.addEventListener("click", () => loadHealth(true));
    $("#btn-sys-reprobe")?.addEventListener("click", () => loadHealth(true));
    $("#btn-hero-launch")?.addEventListener("click", launchGame);
    $("#btn-hero-stop")?.addEventListener("click", stopGame);
    $("#btn-auto-optimize")?.addEventListener("click", runAutoOptimize);
    $("#btn-crash-heal")?.addEventListener("click", () => runCrashDoctorAction("heal"));
    $("#btn-crash-dismiss")?.addEventListener("click", () => runCrashDoctorAction("dismiss"));

    // Folder open shortcuts
    $("#btn-saves-open-dir")?.addEventListener("click", () => openStudioPath("saves"));
    $("#btn-mods-open-dir")?.addEventListener("click", () => openStudioPath("mods"));
    $("#btn-bench-open-captures")?.addEventListener("click", () => openStudioPath("captures"));
    $("#btn-sys-open-logs")?.addEventListener("click", () => openStudioPath("logs"));

    // Settings
    $("#btn-settings-reload")?.addEventListener("click",async()=>{
      if(!state.settingsDirty || await confirmAction("Reload settings?", "This discards pending changes.", "Reload"))await loadSettings(true);
    });
    $("#btn-draft-apply")?.addEventListener("click", saveSettings);
    $("#btn-draft-discard")?.addEventListener("click", discardSettingsDraft);
    $("#settings-search")?.addEventListener("input", (e) => {
      $("#tab-settings").scrollTop=0;
      state.settingsSearch = e.target.value;
      applySettingsFilter();
    });
    $("#settings-search").addEventListener("keydown",e=>{
      if(e.key==="Escape"){
        e.preventDefault();
        clearFilters();
      }else if(e.key==="Enter" && e.target.value.trim()){
        e.preventDefault();
        const field=$("#tab-settings .set-row:not(.hidden) [data-field]");
        if(field)jumpToSetting(field.dataset.field);
        else if(!$("#settings-camera").hidden)$("#settings-camera").click();
      }
    });
    $("#btn-settings-changed-only")?.addEventListener("click", () => {
      $("#tab-settings").scrollTop=0;
      state.settingsChangedOnly = !state.settingsChangedOnly;
      $("#btn-settings-changed-only")?.classList.toggle("active", state.settingsChangedOnly);
      applySettingsFilter();
    });

    // 15s Keep/Revert dialog
    $("#btn-keep-changes")?.addEventListener("click", confirmKeepSettings);
    $("#btn-revert-now")?.addEventListener("click", revertAppliedSettings);
    $("#keep-revert-dialog")?.addEventListener("cancel", (e) => {
      e.preventDefault();
      revertAppliedSettings();
    });

    // Controls view
    $("#btn-controls-save")?.addEventListener("click", saveControls);
    $("#btn-controls-reset")?.addEventListener("click", resetControlsDefaults);

    // Saves view & Safe Restore dialog
    $("#btn-saves-refresh")?.addEventListener("click", loadSaves);
    $("#save-backup-form")?.addEventListener("submit", (e) => {
      e.preventDefault();
      createSaveBackup(($("#save-backup-label")?.value || "").trim());
    });
    $("#btn-restore-cancel")?.addEventListener("click", () => {
      state.pendingRestoreBackup = null;
      $("#restore-save-dialog")?.close();
    });
    $("#btn-restore-confirm")?.addEventListener("click", confirmRestoreSave);
    $("#restore-save-dialog")?.addEventListener("click", (e) => {
      if (e.target === $("#restore-save-dialog")) $("#restore-save-dialog")?.close();
    });

    // Benchmark & Logs
    $("#btn-bench-refresh")?.addEventListener("click", () => {
      loadBenchmarks();
      loadTelemetry();
      loadCaptures();
    });
    $("#btn-telemetry-refresh")?.addEventListener("click", loadTelemetry);
    $("#btn-captures-refresh")?.addEventListener("click", loadCaptures);
    $("#btn-log-copy")?.addEventListener("click", async () => {
      try {
        await navigator.clipboard?.writeText(state.logLines.join("\n"));
        toast("Console log copied", "ok");
      } catch {
        toast("Clipboard unavailable", "err");
      }
    });
    $("#btn-log-refresh")?.addEventListener("click", async () => {
      try{
        const d = await api("/api/logs/tail?limit=150");
        state.logLines = d.lines || [];
        renderLogs();
      }catch(err){toast(`Couldn’t reload the console. ${err.message}`,"err");}
    });
    $("#btn-log-clear")?.addEventListener("click", () => {
      state.logLines = [];
      renderLogs();
    });

    // Mods, vicerpf & OpenSix
    $("#btn-mods-refresh")?.addEventListener("click", () => {
      loadMods();
      loadViceRpf();
      loadRpf9();
      if(state.activePane.mods==="trainer")loadGarageAndBookmarks();
    });
    $("#btn-vicerpf-refresh")?.addEventListener("click", loadViceRpf);
    $("#btn-vicerpf-gui")?.addEventListener("click", async () => {
      try {
        const res = await api("/api/vicerpf/launch-gui", { method: "POST" });
        toast(`Launched vicerpf GUI (${res.exe_path})`, "ok");
      } catch (err) {
        toast(`vicerpf GUI failed: ${err.message}`, "err");
      }
    });
    $("#vicerpf-install-form")?.addEventListener("submit", async (e) => {
      e.preventDefault();
      const btn = $("#btn-vrpf-install");
      const sourceDir = ($("#vrpf-source-dir")?.value || "").trim();
      const donor = $("#vrpf-donor")?.value || "banshee";
      const name = ($("#vrpf-name")?.value || "").trim();
      const shown = ($("#vrpf-shown")?.value || "").trim();
      const colour = ($("#vrpf-colour")?.value || "").trim();
      if (!sourceDir) {
        toast("Enter or pick a GTA V Legacy car folder", "err");
        return;
      }
      if (btn) {
        btn.disabled = true;
        btn.textContent = "Converting & Installing…";
      }
      try {
        const res = await api("/api/vicerpf/install-addon", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ source_dir: sourceDir, donor, name, shown, colour }),
        });
        $("#vehicle-dialog").close();
        toast(`Installed add-on car (${res.shown || res.name || donor})`, "ok");
        if ($("#vrpf-source-dir")) $("#vrpf-source-dir").value = "";
        if ($("#vrpf-name")) $("#vrpf-name").value = "";
        if ($("#vrpf-shown")) $("#vrpf-shown").value = "";
        if ($("#vrpf-colour")) $("#vrpf-colour").value = "";
        if (res.status) {
          state.vicerpf = res.status;
          renderViceRpf(res.status);
          renderPlayFacts();
          updateHeroSummary();
        } else {
          await loadViceRpf();
        }
      } catch (err) {
        toast(err.message, "err");
      } finally {
        if (btn) {
          btn.textContent = "Convert & Install";
          btn.disabled = Boolean(state.vicerpf && (state.vicerpf.slots_full || !state.vicerpf.detected));
        }
      }
    });
    $("#btn-rpf9-refresh")?.addEventListener("click", loadRpf9);
    $("#btn-opensix-launch")?.addEventListener("click", async () => {
      try {
        const res = await api("/api/opensix/launch", { method: "POST" });
        toast(`Launched OpenSix (${res.exe_path})`, "ok");
      } catch (err) {
        toast(`OpenSix launch failed: ${err.message}`, "err");
      }
    });
    $("#mod-search")?.addEventListener("input", (e) => {
      state.modSearch = e.target.value;
      renderMods();
    });
    $$("#mod-mode-pills .pill").forEach((btn) =>
      btn.addEventListener("click", () => {
        state.modFilterMode = btn.dataset.mode;
        $$("#mod-mode-pills .pill").forEach((b) => b.classList.toggle("active", b === btn));
        renderMods();
      }),
    );

    initTrainer();
  }

  // ---- Bootstrap ----
  initDesktopBridge();
  renderThemePalettes();
  applyTheme(state.theme, false);
  window.SolsticeLeonidaCanvas?.init?.($("#leonida-canvas"));
  initNavigation();
  initCommandPaletteAndShortcuts();
  initDropzone();
  initViceRpfControls();
  initRpf9Dropzone();
  wireControls();

  loadHealth(false);
  loadVramSummary();
  loadPresets();
  loadBenchmarks();
  loadCrashDoctor();
  loadMods();
  loadViceRpf();
  loadRpf9();
  loadDebugSwitches();
  connectLogsSSE();
})();
