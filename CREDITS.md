# Credits

## Solstice VI (Native PC Edition)

Solstice VI stands directly on the shoulders of the open-source GTA VI PC runtime, AMD RDNA 2 graphics engineering, input, trainer, and community modding ecosystem. Every upstream project and community creator deserves full, prominent credit:

### Core Upstream Projects & Architecture

| Project | Author / Maintainer | Contribution to Solstice VI |
| --- | --- | --- |
| **Darner (`v2026.12.28.01`, `git.gtahub.st/trustno1/darner`)** | TrustNo1, Avngr001 (PR #1340) & Darner Contributors | Core Xbox-to-PC compatibility layer, F1 Control Center, F3 HUD overlay, mod loader, D3D12 runtime, AMD `DIRECT_QUEUE_COMMON` (`rest_near`, PR #1340), sampler word-12 LOD bias, WDDM eviction recovery, 5s empty heap hold, `hair_shadow`, rewritten-texture waits, leaves night GI, and TrueKeys phone/keypad/D-pad fixes |
| **Hustler** | CoinTosser | Direct RAGE-to-PC D3D12 native renderer architecture and shader pack pipeline |
| **hustler-amd (`v1.0 "Vice"`, `git.gtahub.st/Macko/hustler-amd`)** | Macko | Surgical RDNA 2 (`PerUav` coherence, `FINITE_PRODUCTS` precision, Wave64 conformance, shader optimizations), FSR 3.1.6 FG Trilogy (`between_car` foot-shadow/car-ghost/3x slot isolation), double-pane glass normal unification (`panes`), lifted FPS cap, high-speed `> 100 km/h` texture-mip throttle lift (`at_speed.rs`, PR #112), and concurrent listener-removal UAF lock (`listeners.rs`, PR #108) |
| **VCRR (`v0.7.6`, `github.com/sh4rron/vcrr`)** | sh4rron | Velocity Core Render Runtime settled-PSO `AtomicPtr` fast-path, per-list CBV raw-SRV dedup, 32-entry batched descriptor seqlock gathers, exponential startup heap seeding, hoisted bind plan, full-res reflection grid guard, and 30-frame FG hitch recovery |
| **clancy-larp (`v3.1.15`, `git.gtahub.st/ka1qux/clancy-larp`)** | ka1qux / middwestindigo | Radeon private driver scratch WDDM `MAXIMUM` priority lock (`drivers_own.rs`), Windows `MEM_WRITE_WATCH` hardware dirty-page uploads (`cached.rs`), BC1/3/5/7 block-packer GPU barriers (`waits_for_blocks`), 16-thread `job_share`, `559d` shadow LDS barrier fix, unaligned 16-byte CBV raw-byte reads, vacated typed null-UAV preservation, FG multiplier drain/pause, lock-elided texture snapshots, spilled-RT `MakeResident`, `tree_quality` & `child_guard`, and StickyKeys suppression |
| **Mandy (`git.gtahub.st/Mandy/Mandy`)** | Mandy & underlight3d | Off-thread `pc-frees` WDDM VRAM heap release (`On::Freeing`, PR #4319), Radeon WDDM driver scratch residency research (`c5c3da8f7e`), and missing vehicle-items null-page VEH recovery (`56024e93f1`) |
| **cobalt (`v1.0.1`, `git.gtahub.st/diesel/cobalt`)** | diesel | Stable local-lamp shadow-map atlas slot preservation (`engine/lamp_maps.rs`) and distance-scaled CPU software-occlusion edge-margin anti-blink (`engine/by_a_hair.rs`) |
| **tequila (`v1.1.0`, `github.com/recompdev/tequila`)** | recompdev, Zlizz3R (`fast_startup` 1.2.0 MIT) & Tequila Contributors | 4-way Lighting Split + Dynamic LPT Scheduler (`PopCredit::InheritInitial`), AMD Zen 1-4 `masked_stores` (`LAMPS` & `BATCHES`), TTAS+`PAUSE` critical-section & MPMC `QueuePop` spin fixes (`spins.rs`), 262k GPU/draw `release_lists`, 4× `job_room` / `object_room`, matching null SRV/UAV descriptors, 8-way sharded MRU PSO lookup, driver-dropped slow-PSO self-heal, 16× AF on embedded static samplers, FG `vblanks` disengage, `fast_startup` + in-memory `shaders.rpf`, 10m `tree_fade`, truncated `D3DSCache` check, and severe-hole compaction |
| **larp-more-better & cuddlyblanket/larp-frontier** | LMB & larp-frontier Contributors | Original 4-way Lighting Split, Dynamic LPT scheduler, TTAS critical-section (`+0x4B40`) & MPMC `QueuePop` (`+0x4D9DA60`) spin-fix architecture, KBM, and gameplay UX |
| **EngineHook (`dfd0ad8`)** | EngineHook Contributors | AMD Zen 1-4 `vpmaskmovd` batch-list plain AVX2 store replacement (`BATCHES`) |
| **Coroq (`git.gtahub.st/InternalEXE/coroq`) & Rum (`37a5c331a0`)** | InternalEXE & Rum Contributors | 40,000 -> 262,144 GPU/draw per-frame release-list expansion (`release_lists.rs`, `f0fef15e`) and 7-site missing vehicle-items VEH recovery (`vehicle_items.rs`, `2afd14b6`) |
| **Water (`v0.4.0`, `github.com/WaterFB/Water`)** | WaterFB | Default-on `ALLOW_TEARING` MPO Independent Flip policy for FreeSync / G-Sync VRR across FSR & XeSS Frame Generation |
| **larp-nerr (`git.gtahub.st/Nerr/larp-nerr`)** | Nerr | O(1) SM 6.5 `WaveMatch` ray-binning histograms and 5-queue vector-clock submit wait elision |
| **PengVIn (0.3.3, GPL-3.0-or-later)** | PengVIn Contributors | AVX2/FMA/POPCNT native-job accelerators and distance-scaled Fast Simulation architecture |
| **Mothercore (`v0.4.3`, `motherforge/mothercore`)** | ERROR890 & Mothercore Contributors | Task-graph `join_wake`, bit-exact AVX2+FMA `occlusion` rasterizer, `driver_threads` core isolation, and longest-first `phaseorder` render scheduling |
| **Sunset (`v2026.12.27.01`, `NoX/sunset`)** | NoX | Unified bindless descriptor-mirror architecture intel (`ResourceDescriptorHeap[]` / `SamplerDescriptorHeap[]`) and frame-batch stability research |
| **VODKA** | skuza | Pioneering GTA VI PC runtime research, input exploration, and community tooling |
| **larp-more-better** | LMB Contributors | KBM, gameplay UX, and runtime polish ideas |
| **TrueKeys** | FiveNine | Native per-state RAGE PC keyboard & mouse control layer (`truekeys.ini`) |
| **worldsmith by worldsmithh** (`WorldSmithTrainerVI`, `git.gtahub.st/WorldSmith/WorldSmithTrainerVI`) | worldsmithh | Native trainer architecture, Criminal Profile / Temper natives, Weapons Anywhere (`SET_WEAPONS_ENABLED` / `WEAPON_MGR` public `1.0.2.1` RVAs), and Lua/Rust RE |
| **Kerosene** (`github.com/ACDevkit/Kerosene`) | ACDevkit | Open-source ViceHook mod menu, `Fit::SwapRemove` zero-drop weapon research, and weapon catalog |
| **VISE** (`github.com/letilav0/VISE`) | letilav0 | Open-source VI Script Extender (C/C++ `.asi` and hot-reloadable Luau runtime) |
| **ViceHook (`v0.37.0`, `github.com/0x000NULL/vicehook`)** | 0x000NULL | Script Hook, `.asi` loader, ViceLuau bridge, developer SDK, and 23-slot true add-on vehicle registry |
| **vicerpf (`v0.17.0`) & `vicerpf_mods.dll` (`v0.2.8`)** (`github.com/0x000NULL/vicerpf`) | 0x000NULL | True Add-On Vehicle GTA V Legacy converter and loose `RSC8` streaming loader (zero stock car replacements) |
| **OpenSix** (`opensix.org` / `github.com/mybugga/OpenSix`) | mybugga & OpenSix Contributors | Open-source GTA VI modding toolkit, `O6LITE1` zero-copy virtual tail specification, and `.o6mod` ecosystem |
| **GTA 6 Real Vehicles Pack** (`github.com/Politohh/gta6-real-vehicles-pack`) | Politohh | 157-vehicle OpenSix Lite pack and GTA VI community vehicle modding pioneer |
| **PalmShift Car Marketplace** (`MIT` / GTABase vehicle renders) | PalmShift Contributors | Studio GTA VI vehicle thumbnail catalog (`162` car & motorcycle renders sliced into `mods/vehicle_thumbs/` for Solstice VI's F4 Vehicle Showroom) |
| **jf-pc-native-controls** | jf | PC native control research and RAGE input mapping insights |
| **AMD FidelityFX SDK** | AMD | FSR 4.1.2 upscaling, FSR 3.1.6 Frame Generation, RCAS sharpening, and standalone RTAO |

### Community 34-Mod Ecosystem (Solstice Mod Forge Catalog)

Solstice Studio's Mod Forge indexes and links directly to the official releases of these 34 community mods:

| # | Mod | Author | Category | Loader | Official Link |
| --- | --- | --- | --- | --- | --- |
| 1 | GTA 6 Real Vehicles Pack (157 Cars) | Politohh | Vehicles & World | RPF9 | https://github.com/Politohh/gta6-real-vehicles-pack |
| 2 | VI-CopBlips | IkBrian | HUD & Map | ASI | https://github.com/IkBrian/VI-CopBlips/releases |
| 3 | RewindVI | thomasScratch | Gameplay & Sandbox | ViceHook+Luau | https://github.com/thomasScratch/RewindVI |
| 4 | VISF Framework | VISF-build / froudump | Frameworks & Loaders | VISF | https://gtavi-mods.net/mods/gta-6-visf-framework-pc-mod/ |
| 5 | Modmee Character Editor | Modmee Team | Character & Wardrobe | VISE | https://gtavi-mods.net/guides/gta-6-modmee-character-editor/ |
| 6 | Kerosene Mod Menu | ACDevkit | Trainers & Menus | ViceHook | https://gtavi-mods.net/guides/gta-6-kerosene-mod-menu/ |
| 7 | Spotify Radio (VI-OpenWorld-Radio) | rural | Audio & Radio | VISE | https://gtavi-mods.net/mods/gta-6-spotify-radio-mod/ |
| 8 | GTA 6 Anime Mods (Goku, Gojo & NEXAVERSE) | bilelky / NEXAVERSE Community | Character & Wardrobe | VISE | https://gtavi-mods.net/mods/gta-6-anime-mods-goku-gojo/ |
| 9 | VI-Emotes | skicarver522 | Character & Wardrobe | VISE | https://gtavi-mods.net/guides/gta-6-vi-emotes-pc-mod/ |
| 10 | ExtendedShops | ExtendedShops Team | Character & Wardrobe | VISE | https://gtavi-mods.net/mods/gta-6-extendedshops-mod/ |
| 11 | Fight Club VI | Fight Club VI Authors | Activities & Missions | VISE | https://gtavi-mods.net/mods/gta-6-fight-club-vi-mod/ |
| 12 | QuicksilverVI | ApolloVulpez | Gameplay & Sandbox | VISE | https://gta6-mods.fr/en/quicksilvervi/ |
| 13 | Homestead — Buy & Customise Properties | seven | Properties & Economy | VISE | https://gta6-mods.fr/en/homestead-buy-and-customise-properties/ |
| 14 | VISE — VI Script Extender | letilav0 | Frameworks & Loaders | Core | https://gta6-mods.fr/en/vise-vi-script-extender/ |
| 15 | ViceHook — Script Hook, ASI Loader & Trainer | 0x000NULL | Frameworks & Loaders | Core | https://gta6-mods.fr/en/vicehook-gta-vi-script-hook-asi-loader-and-trainer/ |
| 16 | VICEHUSTLING | Sylvester404 | Activities & Missions | VISE | https://gta6-mods.fr/en/vicehustling/ |
| 17 | Open All Interiors | GTA6-Mods Community | Vehicles & World | VISE+Luau | https://gta6-mods.fr/en/open-all-interiors/ |
| 18 | NativeQuit | 0xAuro | HUD & Map | VISE | https://gta6-mods.fr/en/nativequit/ |
| 19 | Brian's Boat Works & Marina | sjackp | Properties & Economy | ViceHook | https://gta6-mods.fr/en/brians-boat-works-marina-boat-ownership-customizations-repair-storage/ |
| 20 | No Honor (Remove Honor) | Audacity6 | Gameplay & Sandbox | VISE+Luau | https://gta6-mods.fr/en/no-honor/ |
| 21 | The Contractor — Hitman Contracts & Disguises | ZazaTsar | Activities & Missions | VISE | https://gta6-mods.fr/en/the-contractor-hitman-contracts-disguise-system-gta-6-mod/ |
| 22 | Real Garages VI | GTA6-Mods Community | Properties & Economy | VISE | https://gta6-mods.fr/en/real-garages-vi/ |
| 23 | Leonida Interactive Map | Anarchy | HUD & Map | ViceHook | https://gta6-mods.fr/en/leonida-interactive-map-fr-carte-interactive-francaise-vicehook-v1-0-0/ |
| 24 | PalmShift — Car Marketplace | PalmShift Author | Properties & Economy | VISE+Luau | https://gta6-mods.fr/en/palmshift-car-marketplace/ |
| 25 | Ped Creator / Outfit & Body Manager | relevant3131 | Character & Wardrobe | ViceHook | https://gta6-mods.fr/en/outfit-body-manager/ |
| 26 | x3GPS — Better GPS & Minimap Zoom | x3GPS Author | HUD & Map | ASI | https://gta6-mods.fr/en/x3gps-gps-routes-that-make-sense-minimap-zoom/ |
| 27 | Leonida Dispatch / Patrol (Police, SWAT & Military) | Fritix8477 | Activities & Missions | VISE | https://gta6-mods.fr/en/leonida-patrol-fr/ |
| 28 | Better ATMs | Clockwork | Properties & Economy | VISE | https://gta6-mods.fr/en/better-atms/ |
| 29 | Leonida Exchange — Stock Market & Crypto | Geovannisz | Properties & Economy | VISE | https://gta6-mods.fr/en/leonida-exchange-dynamic-stock-market-crypto/ |
| 30 | Underground Arms Dealer | TUE-HOT | Activities & Missions | VISE | https://gta6-mods.fr/en/underground-arms-dealer/ |
| 31 | Two-Car Garages | DarthPotato | Properties & Economy | ViceHook | https://gta6-mods.fr/en/two-car-garages/ |
| 32 | Kingy's GTA 6 Phone Unlock (1000+ App Limit) | Kingy420 | HUD & Map | ViceHook | https://gta6-mods.fr/en/kingys-gta-6-phone-unlock-1000-app-limit-just-scroll/ |
| 33 | The Y Hotel — Chapter 4 Safehouse | sjackp | Properties & Economy | ViceHook | https://gta6-mods.fr/en/the-y-hotel-chapter-4-safehouse/ |
| 34 | Too Much Baggage — Stash Bag Customization | sjackp | Character & Wardrobe | ViceHook | https://gta6-mods.fr/en/too-much-baggage-stash-bag-customization/ |

---

## Upstream Darner Contributors

Darner is the work of everyone below, who wrote its commits: on the line restarted with a single
first commit on 2026-12-01, and on the new base main moved to on 2026-12-10. The projects Darner
takes code or findings from, with their licences, are named in [NOTICE.md](NOTICE.md). Thank you.

The fps increase of the native version is credited to mitto#8477. That version is built on Hustler by CoinTosser (named in NOTICE.md).

The idea to build Darner with profile-guided optimization (PGO) came from StayPRO#4404.

How NVIDIA's Frame Warp runtime is called was learned from chasmlol's open-source work (named in NOTICE.md).

The graphics-heap twin, the 256-byte constant buffers and the conditional flag stores come from a contributor's performance fork (2026-12-02).

The name Darner was suggested by [u/Virtual_Spare_3037](https://www.reddit.com/user/Virtual_Spare_3037/).

- 0x4e454f
- 0xkn0wh3r3
- 101Leafy
- 1mosce
- 73N1X
- 9hvn9yt2vk-netizen
- a
- Abdellah K.
- abilliontokens
- Abolfazl Montazer
- ACSchafer
- adam
- Adamit0
- adelmosabba
- adhd-speed
- Advait Palve
- adwen-007
- Afutuga
- AgneyaK
- Ahyildiz
- aidanthehorrible
- AlanQiang0418
- ALeCs1080
- alessiodeia
- Alex Pogorov
- Alilou92
- Alxspb
- Andrea Casale
- Andrew Song
- andrewpozdnakov7-jpg
- Andreww2009
- AnoHunted
- armin
- ArnoX5
- artor410
- ashrafsdrop
- AsterionXeity
- aventureroestelar-source
- AwkGrep256
- Aws
- Babu Akhil
- BackseatDrivers-Unbound
- BaggyALPHA
- ballsimulation
- banaanpapa
- Barbital11111
- BastienRdz
- BE29ZZ
- bigboss22869
- Bionov
- Biskwit
- BlackBookOfficial
- Blitzball996
- Bloxive
- Bora Sevim
- borntofrag
- Brazzo978
- broccolize
- brucegrapes
- Bruno Magalhães
- Burak Bayraktaroglu
- burgmarcos
- bvtterbroot
- cadfan
- cafeoh
- Caillou
- Calvix2k
- Cannnabis
- cansevenhalim0-ui
- Capt-Speed
- Carlos Sant'Anna
- cccw
- CDworks-Design
- chaseb64
- Chris James
- Claude
- cnuonr
- codec_d
- Coder629nx
- Codex
- Codex Assistant
- Colin Leahy
- compaccount1-coder
- cosminn1337
- CowboyBingus
- CpyBad
- CristianCiubancan
- Cuon7
- CuteBooty
- cwWwWwW
- cxccxc
- cxchhh
- CyberCroissant
- Czer0xx
- Damokles2
- danielibabet
- Darner contributor
- Darner performance research
- darner-4060
- darner-contributor
- Darnerwillbeours222
- Dathinel
- Davetheshrew-git
- David Palacios
- Davide
- dcastell1
- Dek
- Demos974
- Denkiyaa
- DenseCow
- derkoch1337
- Devin
- DexNom
- dheerajc8073
- Diego
- Diego Casares
- DiosET3RN0
- ditugapt
- divyeshganta
- DocBlack89
- Dominik Fuchs
- DoubleD17
- dsh38
- duckey-dev
- DueTonight
- Duff
- DuskyProjects
- dys
- dyshay
- EatCodeSleep2
- Eduardo Bertozzi
- Eduardo Oliveira
- egehan9129
- eipastel
- Electricrocks
- ElectroBroskie
- Elijah Rosen
- elsi06
- Enzo Souza Duarte
- erax4193
- Erwan Leboucher
- Escarribur
- EspressU
- Ethan Anderson
- Exorion
- FaLLenSkiLL
- Fama Roman
- fever308
- FIocker
- flav
- Fleurrenza
- fluffyflattershy-afk
- fox-5090
- fromrivertothesea
- fuzeofficial
- fxceless
- g25367329-alt
- Gabriele Cabrini
- GANESH.G R
- Gauss999
- Gaussian
- gertvw23
- ghptc
- Gilles
- gilmar-sales
- gilmarcs
- Giuseppe Rainone
- GraVI
- grosterr
- HailLucifer666
- Hamody47YT
- Harnoor Singh
- harrisotiropoulos-jpg
- hatch
- henriazz10
- Henrique Bueno
- heresfilly09
- Hermes Agent
- heromike405-arch
- hingeowl
- holoslicer
- HolyRoses
- hophaver
- HQasper
- hussainmussa
- iBooM72
- icdmkg2
- ifBars
- igoroliveiradevv
- illuminatedfellow
- imjustprism
- Indy2l
- invismann
- IRennie74
- iridiumlotus
- IridiumLotus
- IronMan
- isgti07-hub
- ismailchaka1
- ItsMK1
- itsRevela
- Jake
- James
- JARVIX
- jaschinski97-ops
- JCreecher
- jensmonne
- Jeremy Goldberg
- Jeremy Ruiz
- Jesper-Andersson
- jhon17parizotto-byte
- Jineggegg
- JoeY54
- joeypercia
- John
- Jonathan
- Jose
- JRamos1993
- JuanF007
- julio
- Junior Farias
- justrealyme
- k0ma
- Kajcsi
- kc01-8
- KelvinSilvaDev
- Kenzi
- Keshav Bihani
- kewb
- Khaled Abbas
- Kikoarl
- kkrlock
- KoLolX3
- kp
- krofty
- Kyle Soderlund
- L-696
- lameloball2813-ui
- LaunchDoesntCode
- ldanyyl
- Leonardo Capitani Pansonato
- LF2000 Builder
- Local engineering
- Local Test
- lordon1a
- Louis Faust
- Luca121
- LucaruluDev
- Lucas Caldeira
- LUIS LARIOS
- Luiz Gustavo Benicio Neves
- Luiz Neves
- Luiz Otavio Mello de Campos
- Lyrnc
- M4gnif1cus
- Maledetto
- Manley.B
- Manuel Pérez
- Maraco91
- marquezini
- marquezlale-creator
- Marvis
- masteraapjes
- Mateo
- Mateus Biegalski
- Matheus
- mattiolocoding
- mdrzn
- MeckeDev
- Mehmet Can Özcan
- Melow-code
- meower
- Mericas77
- mgunes1311-lab
- Michael Caxias
- Michael Strassburger
- Mikael Järvinen
- mikan123pro
- mikey
- mint17
- Mit1123
- mizzied
- MMaddoux
- moe-miau
- MrSquirrel489
- mstrmoos
- Mumogg
- Murillo Jorge Nóbrega de Melo
- nathanbzrr
- Nazzgy
- NemesisDawn
- Nick Bell
- nidea1
- nino-exe
- Nixitov
- noahp
- Noelmo Melo
- Noname0202
- Nosheboo
- Nostyxx
- NotADonky43
- NotGomenesai
- notquiteog
- NuraadGit
- Nyutt
- nyxctura
- oddiums
- OGShotz
- okone
- Omeya Sawant
- Ondra97
- openragee
- P2GR
- Paul Hachmang
- Pedro Castro
- Pedro Fortunato
- pes7
- Peter Großmann
- pgm1207
- pharos-off
- Pierrespeick
- Pietro
- popsterrs
- Pototoooo
- psttt432454
- PsyloZ
- qlfu
- qramiq
- quaternion
- r4.
- Rafa7046
- raffclar
- RanoGames
- Rayane Daoudi
- RB-404
- readmet3xt-lab
- regiumlepidi
- Remag501
- remijn
- Richard
- Robbie Groenewoudt
- robzombie91
- RVZO6
- Sadounet01
- Saitken91
- saltdam36
- sansj24k
- Santiago Quiceno Puerta
- Saul5662
- sdelectron
- seabed-dev
- Sebastian
- Sebastian Kondratowicz
- ShalakZ
- sharan104
- Shawn
- shreezzz
- shym_v
- simbaui4life
- Sinan Mutlu
- SkivHisink
- sklzygit
- skuza
- SlopComp
- slyde
- SmallDevBigNothing
- smolpupperino
- spacede
- spk
- spook40
- Starchaser1024
- Stas Darevskiy
- steven-seagull27
- superboynick
- superhero-520
- Surendher R
- T1bolus
- t90
- tedin7
- Tex
- TG0000
- tharun-37
- thatb1end
- thatblend
- The-DarkMatter
- Theconesfm
- TheDarkDnKTv
- theOleksiyHoncharov
- TheOriginalF
- ThePerfomance
- thesubtleties
- Thomas Askharoun
- Tigran Zhampeissov
- tikD1337
- timorjay
- Togicx
- Tolko
- Travis Johnson
- tribbedev
- Trillazill
- Tristan1019-user
- trustno1-code
- trustno1-coder
- tupacfan04
- txmazing
- tyr0nsur
- uiliannn
- unueberlegt
- upipibi
- usehoplite[bot]
- Vanthys
- Vax
- VI Personal
- vilanxVI
- vilaris
- viper-community
- VIREX
- Vladimir
- Vladislav
- vvzxcvv
- Vyacheslav Venglovsky
- Walid ben miled
- Walking Sim Game
- warmooff-ops
- Wazzabeee
- whoalin1
- wike1701
- Wiktorxd-1
- wish131400
- worldsmithh
- wrq2007
- wzl271
- Xiaobonor
- xiepeixuan
- xrobau
- xss3009
- xteral67
- Yaekai
- yanggx98
- yeedgrthfgv
- Yorivel
- Yoruiopz
- Yoshi-233
- YounesAH15
- Your Name
- Your Name Here
- Yuanzer
- yujqitm
- Yumaste
- Yusuf Al-Khawaldeh
- Yve
- ZazaJr24
- ZBZD-p
- zicrwang
- 李雨峰
- 王锐琪
- 给伊莉雅补魔
- 蜃晞芒
