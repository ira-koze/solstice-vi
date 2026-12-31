//! Options that call the title's own code directly, where no script function
//! does the job: the story wallet and the title's cheat vehicles. Every place
//! is the one 1.0.2.1 has, and is used only once its code bytes match
//! ([`check`]); a place that doesn't match leaves its options doing nothing.
//! Pointers read out of the title's memory go through `ReadProcessMemory`, so
//! a bad one only fails.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::{Ctx, N, Thread, call, ent};

/// The local player's ped (a global the title's code reads everywhere).
const PLAYER_PED: usize = 0xab5_6e38;
/// `(ped id) -> inventory owner`; the story wallet is at +0x198 of it.
const INVENTORY_OWNER: usize = 0x50a_b0d0;
const INVENTORY_OWNER_CODE: &str = "48 83 EC 28 E8 ?? ?? ?? ?? 48 85 C0 74 09 48 8B 40 18 48 83 C4 28 C3";
const WALLET_AT: usize = 0x198;
/// `(wallet, &transaction, kind, amount, reason, &flag)`: a transaction id
/// other than the "none" one back means the money went in.
const ADD_CASH: usize = 0x11f_c930;
const ADD_CASH_CODE: &str = "4D 85 C9 0F 8F ?? ?? ?? ?? 8B 05 41 04 94 09 89 02 C3";
const NO_TRANSACTION: usize = 0xab3_cd80;
const CASH_KIND: u32 = 0x7c40_7083;
const CASH_REASON: u32 = 0xbc94_03c8;
/// The weapon inventory's add (`(weapons, &transaction, &desc, &callbacks)`; the weapons are
/// the inventory's at +0x190). Verified against `VI_GIVE_ITEM_TO_PED_ASYNC` (`0x192de36..0x192de70`),
/// `0x2ee4920`, and `0x5d192e0`:
/// - `Fit::Keep`:       `+0x28=1, +0x2c=1, +0x74=1, +0x7c=0, +0x81=0` (equip if room, refuse if full)
/// - `Fit::SwapRemove`: `+0x28=1, +0x2c=2, +0x74=1, +0x7c=2, +0x81=0` (zero-drop replace if full)
/// - `Fit::LegacySwap`: `+0x28=1, +0x2c=1, +0x74=1, +0x7c=2, +0x81=0` (Wave-13 fallback)
/// Never sets `+0x81=1` (`Fit::Store`), which skips carry slots and poisons the 2-copy locker cap.
const WEAPON_ADD: usize = 0x2ee_4c60;
const WEAPON_ADD_CODE: &str = "41 57 41 56 41 55 41 54 56 57 55 53 48 81 EC D8 00 00 00";
/// Its ammo add: `(weapons, &transaction, weapon id, amount i64, reason)`, the ammo the weapon
/// takes; the title caps the amount at what the weapon can carry.
const AMMO_ADD: usize = 0x2ee_4ff0;
const AMMO_ADD_CODE: &str = "41 56 56 57 53 48 83 EC 38 48 89 CB 44 89 C1 4C 89 CE";
/// Finds a weapon item record (`CInventoryItem*`) in `weapons` (`(weapons, &weapon_id, &where_filter, &state_filter)`):
/// - `where_filter = 1, state_filter = 0xFFFF_FFFF` -> carried on body (exact call of `IS_PED_CARRYING_WEAPON` @ `0x1aeea70`)
/// - `where_filter = 0xFFFF_FFFF, state_filter = 1` -> locker / uncarried record (exact call of `0x2ee4920` @ `0x2ee4bab`)
const FIND_WEAPON_ITEM: usize = 0x1ae_eb20;
const FIND_WEAPON_ITEM_CODE: &str = "41 56 56 57 55 53 48 81 EC D0 00 00 00 48 89 D6";
/// Permanently deletes an inventory item by its 16-byte GUID (`(inventory, &transaction, &guid, count_u64, reason)`):
/// exact engine call used by `_REMOVE_WEAPON_FROM_PED_BY_GUID` (`0x4aa5021`) and `SwapRemove` (`0x2ec0ca8`).
const REMOVE_ITEM_BY_GUID: usize = 0x114_a4c0;
const REMOVE_ITEM_BY_GUID_CODE: &str = "41 56 56 57 53 48 83 EC 58 48 89 CF 48 8B 49 10";
const REMOVE_REASON: u32 = 0x8f86_de4f;
/// Retail `1.0.2.1` instruction-byte proofs verifying our `WeaponDesc` offsets (`+0x28`, `+0x2c`, `+0x7c`, `+0x81`).
#[cfg(test)]
const WEAPON_FIT_PROOF_CODE: [(usize, &str); 4] = [
    // `VI_GIVE_ITEM_TO_PED_ASYNC` Fit -> Desc mapper (`0x192de36..0x192de70`):
    // Keep(0) => [rsi+0x28]=1, [rsi+0x2c]=1; Swap(1) => [rsi+0x28]=1, [rsi+0x2c]=2; Store(2) => [rsi+0x81]=1; [rsi+0x7c]=[rdi+0x2c]
    (
        0x192_de36,
        "8B 47 28 83 F8 02 74 25 83 F8 01 74 10 85 C0 75 23 48 B8 01 00 00 00 01 00 00 00 EB 0A 48 B8 01 00 00 00 02 00 00 00 48 89 46 28 EB 07 C6 86 81 00 00 00 01 8B 47 2C 89 46 7C",
    ),
    // `0x5d19306` (slot-full handler): rejects `0` (Keep), accepts `1` (Drop) or `2` (SwapRemove -> 0x2ec0c50).
    (0x5d1_9306, "8D 4B FF 83 F9 01 76 10 31 C0 48 83 C4 78 5B 5F"),
    // `0x2ee4af2` (`0x2ee4920`): `cmp byte ptr [rbx+0x81], 0; jne 0x2ee4b1c` (Store skips carry-slot check).
    (0x2ee_4af2, "80 BB 81 00 00 00 00 89 C5 75 1F"),
    // `0x2ee4b1c` (`0x2ee4920`): `call 0x2ec72c0` duplicate/cap check that fails when locker holds copies.
    (0x2ee_4b1c, "41 39 EF 48 89 F9 4C 89 F2 41 0F 94 C0 E8 92 27 FE FF 84 C0 0F 85"),
];
/// Read-only `CAN_ADD` (`0x2ee4920`), `TX_READY` (`0x4dd080`), `CONTAINER_LOCKER` (`0x2ebe130`), and
/// `CInventory::GetId` (`0x4e9b520`) for exact refusal diagnostics and active weapon-locker GUID lookup.
const CAN_ADD_FN: usize = 0x2ee_4920;
const CAN_ADD_CODE: &str = "41 57 41 56 56 57 55 53 48 83 EC 48 48 8B 01";
const TX_READY_FN: usize = 0x4dd_080;
const TX_READY_CODE: &str = "48 85 C9 74 13 48 83 79 70 00 74 0C 48 8D 0D 8D 98 6D 0A E9";
const CONTAINER_LOCKER_FN: usize = 0x2eb_e130;
const CONTAINER_LOCKER_CODE: &str = "81 FA 03 1C DE C4 75 09";
const CINV_GET_ID_FN: usize = 0x4e9_b520;
const CINV_GET_ID_CODE: &str = "8B 41 08 C3";
/// The ammo given with a weapon: more than any carries, so each is filled.
const AMMO: i64 = 999;
/// The reason the title's loadouts give with (`joaat("LoadOut")`).
const LOADOUT_REASON: u32 = 0x0665_32dd;
/// A character's inventory from its id (`[ped + 0x9c]`), as the title's own give finds it.
const INVENTORY_OF: usize = 0x4dd_470;
const INVENTORY_OF_CODE: &str = "48 83 EC 28 E8 17 00 00 00 48 85 C0 74 09 48 8B 40 18 48 83 C4 28 C3";
const WEAPONS_AT: usize = 0x190;
/// The reason the title adds a weapon with, and its slot hash.
const WEAPON_REASON: u32 = 0xbc94_03c8;
const WEAPON_SLOT: u32 = 0xa121_2100;
/// Kerosene / WorldSmith `joaat("default")` reason (used by `VI_GIVE_ITEM_TO_PED_ASYNC` with `slot = 0`).
const DEFAULT_REASON: u32 = 0xe4df_46d5;
/// `(ped entity id) -> CWeaponManager*`; byte `+0x1454` bit `0x20` is GTA VI's "weapons enabled" flag
/// (cleared in Chapter 1 / safehouses / restricted interiors, blocking even ground weapon pickups!).
/// Credits: `worldsmith by worldsmithh` (public `1.0.2.1` RVAs) + retail `1.0.2.1` disassembly of `0x4aa44c0`.
const WEAPON_MGR: usize = 0x4f3_a1d0;
const WEAPON_MGR_CODE: &str = "89 C8 25 00 00 3E 00 3D";
/// `(&ped_handle, enabled_u64)`: sets or clears bit `0x20` at `[CWeaponManager + 0x1454]` (0 `scrThread` reads).
const SET_WEAPONS_ENABLED: usize = 0x4aa_44c0;
const SET_WEAPONS_ENABLED_CODE: &str = "53 48 83 EC 30 48 8B 01";
const WEAPON_MGR_ENABLED_OFF: usize = 0x1454;
const WEAPON_MGR_ENABLED_BIT: u8 = 0x20;
/// Retail `1.0.2.1` `CWeaponInventory` (`inventory + 0x190`) carry-limit room-check proofs (`Kerosene/src/carry.cpp`,
/// MIT / VISE): `sub edi, [rsi + 0x234 / +0x238 / +0x244]`. Defaults at `+0x230..+0x250`: `[0, 2, 2, 2, 2, 1, 1, 50, 50]`.
const CARRY_LIMITS_PROOF: [(usize, &str); 3] = [
    (0x161_4bf8, "2B BE 34 02 00 00"),
    (0x161_4c39, "2B BE 38 02 00 00"),
    (0x161_4cd4, "2B BE 44 02 00 00"),
];
const CARRY_BLOCK_OFF: usize = 0x230;
const CARRY_LONG_OFF: usize = 0x234;
const CARRY_HANDGUN_OFF: usize = 0x238;
const CARRY_THIRD_OFF: usize = 0x244;
/// Global inventory transaction manager (`0x4dd08c: lea rcx, [rip + 0xa6d988d]` = `0xabb6920`),
/// `dword [+4]` (`0xabb6924`) == `3` when ready (`0x52d3d49`).
const INV_MGR_STATE_RVA: usize = 0xabb_6924;
/// The cheat dispatcher; its handler table is found from it (`lea rcx, [table]`
/// 27 bytes in).
const CHEAT_DISPATCH: usize = 0x301_35f0;
const CHEAT_DISPATCH_CODE: &str =
    "8B 01 48 8D 48 F0 48 83 F9 03 73 0C 48 8D 0D ?? ?? ?? ?? 80 34 08 01 C3 48 8D 0D ?? ?? ?? ?? 48 FF 24 C1";
/// A vehicle cheat's handler: `sub rsp, 28h; mov rcx, <model key>; call <spawn>`.
const VEHICLE_CHEAT_CODE: &str = "48 83 EC 28 48 B9 ?? ?? ?? ?? ?? ?? ?? ?? E8";
/// The spawn function's start, and the calls in it this module makes itself, at their
/// offsets: the model's index from its key, a load request of the model, whether the
/// request's model is in, and the request's release. The spawn function gives up when the
/// model is not in yet, so the model is asked for and held here until it is.
const SPAWN_CODE: &str = "56 48 81 EC E0 07 00 00";
const SPAWN_CALLS: [usize; 4] = [0x22, 0x81, 0x89, 0x251];
/// The index the lookup leaves for a key it doesn't know.
const NO_INDEX: u32 = 0x3f_ffff;
/// How long a model is waited for.
const LOAD_WAIT: Duration = Duration::from_secs(10);
/// How long a spawned vehicle is looked for near the player.
const SPAWN_LOOK: Duration = Duration::from_secs(10);
const SPAWN_REACH: f32 = 30.0;
/// GET_CLOSEST_VEHICLE's flags as the title's scripts pass them (0 faults).
const CLOSEST_FLAGS: u64 = 70;

/// The amounts the cash actions add.
pub(super) const CASH: [(&str, u64); 3] = [("add_cash_10k", 10_000), ("add_cash_100k", 100_000), ("add_cash_1m", 1_000_000)];

static CHECKED: AtomicBool = AtomicBool::new(false);
static CASH_OK: AtomicBool = AtomicBool::new(false);
static WEAPONS_OK: AtomicBool = AtomicBool::new(false);
static WEAPON_CLEAN_OK: AtomicBool = AtomicBool::new(false);
static WEAPON_DIAG_OK: AtomicBool = AtomicBool::new(false);
static WEAPONS_ANYWHERE_OK: AtomicBool = AtomicBool::new(false);
static CARRY_LIFT_OK: AtomicBool = AtomicBool::new(false);
static WEAPONS_ANYWHERE_LOGGED: AtomicBool = AtomicBool::new(false);
static CHEATS_OK: AtomicBool = AtomicBool::new(false);

/// A vehicle asked for: its model held until it is in, then looked for until it shows up
/// near the player.
pub(super) struct Spawning {
    key: u64,
    /// The model's load request (the title writes a small handle in it), while it loads.
    request: Option<Box<[u64; 4]>>,
    /// The vehicle the player was in and the one nearest them when it was made: a vehicle
    /// other than these that turns up is the new one, whatever its model reads.
    before: (Option<[u64; 2]>, Option<[u64; 2]>),
    logged: bool,
    until: Instant,
    next: Instant,
}

/// The spawn function and the four it calls (`SPAWN_CALLS`' order).
#[derive(Clone, Copy)]
struct Spawner {
    spawn: usize,
    index_of: usize,
    request: usize,
    loaded: usize,
    release: usize,
}

pub(super) fn base() -> usize {
    crate::scripthook::base()
}

/// Reads `T` from the title's memory; `None` when it can't be read.
pub(super) fn read<T: Copy + Default>(at: usize) -> Option<T> {
    if at < 0x10000 {
        return None;
    }
    let mut v = T::default();
    let mut got = 0usize;
    // SAFETY: a read of our own process; a bad address only fails.
    let ok = unsafe {
        windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            at as *const _,
            (&raw mut v).cast(),
            size_of::<T>(),
            &mut got,
        )
    };
    (ok != 0 && got == size_of::<T>()).then_some(v)
}

pub(super) fn plausible(p: usize) -> bool {
    (0x10000..0x7fff_ffff_0000).contains(&p) && p.is_multiple_of(8)
}

/// Whether the image has `pattern` (hex bytes, `??` any) at `rva`.
pub(super) fn code_at(rva: usize, pattern: &str) -> bool {
    let b = base();
    b != 0
        && pattern.split_whitespace().enumerate().all(|(i, t)| {
            t == "??" || (u8::from_str_radix(t, 16).ok().is_some_and(|want| read::<u8>(b + rva + i) == Some(want)))
        })
}

/// Checks every place once the update is hooked.
fn check() {
    if CHECKED.load(Ordering::Relaxed) || base() == 0 {
        return;
    }
    CHECKED.store(true, Ordering::Relaxed);
    CASH_OK.store(code_at(ADD_CASH, ADD_CASH_CODE) && code_at(INVENTORY_OWNER, INVENTORY_OWNER_CODE), Ordering::Relaxed);
    WEAPONS_OK.store(
        code_at(WEAPON_ADD, WEAPON_ADD_CODE) && code_at(AMMO_ADD, AMMO_ADD_CODE) && code_at(INVENTORY_OF, INVENTORY_OF_CODE),
        Ordering::Relaxed,
    );
    WEAPON_CLEAN_OK.store(
        code_at(FIND_WEAPON_ITEM, FIND_WEAPON_ITEM_CODE) && code_at(REMOVE_ITEM_BY_GUID, REMOVE_ITEM_BY_GUID_CODE),
        Ordering::Relaxed,
    );
    WEAPON_DIAG_OK.store(
        code_at(CAN_ADD_FN, CAN_ADD_CODE)
            && code_at(TX_READY_FN, TX_READY_CODE)
            && code_at(CONTAINER_LOCKER_FN, CONTAINER_LOCKER_CODE)
            && code_at(CINV_GET_ID_FN, CINV_GET_ID_CODE),
        Ordering::Relaxed,
    );
    WEAPONS_ANYWHERE_OK.store(
        code_at(WEAPON_MGR, WEAPON_MGR_CODE) && code_at(SET_WEAPONS_ENABLED, SET_WEAPONS_ENABLED_CODE),
        Ordering::Relaxed,
    );
    CARRY_LIFT_OK.store(
        CARRY_LIMITS_PROOF.iter().all(|&(rva, code)| code_at(rva, code)),
        Ordering::Relaxed,
    );
    CHEATS_OK.store(code_at(CHEAT_DISPATCH, CHEAT_DISPATCH_CODE) && spawner().is_some(), Ordering::Relaxed);
    tracing::info!(
        cash = CASH_OK.load(Ordering::Relaxed),
        weapons = WEAPONS_OK.load(Ordering::Relaxed),
        weapon_clean = WEAPON_CLEAN_OK.load(Ordering::Relaxed),
        weapons_anywhere = WEAPONS_ANYWHERE_OK.load(Ordering::Relaxed),
        carry_lift = CARRY_LIFT_OK.load(Ordering::Relaxed),
        vehicles = CHEATS_OK.load(Ordering::Relaxed),
        "trainer: direct options"
    );
}

/// The spawn function the vehicle cheats all call (`None` unless at least two handlers
/// agree on it and its code is as 1.0.2.1 has it), and the functions it calls.
fn spawner() -> Option<Spawner> {
    let b = base();
    let disp = b + CHEAT_DISPATCH;
    let table = (disp + 31).wrapping_add_signed(read::<i32>(disp + 27)? as isize);
    let size = crate::scripthook::image_size(b);
    let (mut target, mut n) = (0usize, 0usize);
    for i in 0..16 {
        let h = read::<usize>(table + i * 8)?;
        if h < b || h + 19 > b + size || !code_at(h - b, VEHICLE_CHEAT_CODE) {
            continue;
        }
        let to = (h + 19).wrapping_add_signed(read::<i32>(h + 15)? as isize);
        if target != 0 && to != target {
            return None;
        }
        target = to;
        n += 1;
    }
    if n < 2 || target < b || target >= b + size || !code_at(target - b, SPAWN_CODE) {
        return None;
    }
    let mut calls = [0usize; 4];
    for (to, at) in calls.iter_mut().zip(SPAWN_CALLS) {
        let site = target + at;
        if read::<u8>(site)? != 0xe8 {
            return None;
        }
        *to = (site + 5).wrapping_add_signed(read::<i32>(site + 1)? as isize);
        if *to < b || *to >= b + size {
            return None;
        }
    }
    Some(Spawner { spawn: target, index_of: calls[0], request: calls[1], loaded: calls[2], release: calls[3] })
}

/// Asks for a vehicle of model `key` (one of `super::vehicles::CLASSES`): its model is
/// asked to load, and the vehicle made once it is in ([`frame`]).
pub(super) fn spawn(t: &mut Thread, key: u64) -> &'static str {
    check();
    let Some(sp) = CHEATS_OK.load(Ordering::Relaxed).then(spawner).flatten() else { return "trainer.done.not_matched" };
    if let Some(old) = t.spawning.take() {
        release(sp, old.request);
    }
    super::set_spawn_stage(None);
    // The tracker types looked for meanwhile, if they aren't known yet.
    super::tracker::keys_known();
    let mut index = NO_INDEX;
    // SAFETY: the functions the title's own spawn calls, found through its checked code,
    // called as it calls them; on the script thread.
    let index_of: extern "system" fn(u64, *mut u32, u64) = unsafe { std::mem::transmute(sp.index_of) };
    index_of(key, &mut index, 0);
    if !index & NO_INDEX == 0 {
        return "trainer.done.no_model";
    }
    let mut request = Box::new([0u64; 4]);
    // SAFETY: as above.
    let ask: extern "system" fn(*mut u64, u32) -> usize = unsafe { std::mem::transmute(sp.request) };
    ask(request.as_mut_ptr(), index);
    let now = Instant::now();
    t.spawning = Some(Spawning { key, request: Some(request), before: (None, None), logged: false, until: now + LOAD_WAIT, next: now });
    super::set_spawn_stage(Some(super::SpawnStage::Loading));
    "trainer.done.spawning"
}

/// The vehicle nearest the player (within [`SPAWN_REACH`]).
pub(super) fn nearest(c: &Ctx) -> Option<[u64; 2]> {
    let at = ent(N::GetEntityCoords, c.ped, &[0])?;
    closest_to([at[0], at[1]], SPAWN_REACH)
}

/// Scans up to `max` distinct nearby vehicles within `radius` metres of `center` using VEH-guarded
/// [`closest_to`] across radial sample points (never triggers missing-modelInfo faults).
pub(super) fn nearby_vehicles(center: [f32; 3], exclude: Option<[u64; 2]>, radius: f32, max: usize) -> Vec<[u64; 2]> {
    let cap = max.min(16);
    if cap == 0 || !center[0].is_finite() || !center[1].is_finite() || !center[2].is_finite() {
        return Vec::new();
    }
    let mut found = Vec::with_capacity(cap);
    let r_mid = (radius * 0.45).clamp(6.0, 22.0);
    let r_far = (radius * 0.80).clamp(12.0, 34.0);
    let probes: [[f32; 3]; 13] = [
        [0.0, 0.0, 0.0],
        [r_mid, 0.0, 0.0],
        [-r_mid, 0.0, 0.0],
        [0.0, r_mid, 0.0],
        [0.0, -r_mid, 0.0],
        [r_mid * 0.7, r_mid * 0.7, 0.0],
        [-r_mid * 0.7, r_mid * 0.7, 0.0],
        [r_mid * 0.7, -r_mid * 0.7, 0.0],
        [-r_mid * 0.7, -r_mid * 0.7, 0.0],
        [r_far, 0.0, 0.0],
        [-r_far, 0.0, 0.0],
        [0.0, r_far, 0.0],
        [0.0, -r_far, 0.0],
    ];
    let probe_reach = (radius * 0.55).clamp(10.0, 26.0);
    for off in probes {
        if found.len() >= cap {
            break;
        }
        let pt = super::v3([center[0] + off[0], center[1] + off[1], center[2] + off[2]]);
        if let Some(v) = closest_to(pt, probe_reach)
            && Some(v) != exclude
            && !found.contains(&v)
            && super::truthy(ent(N::DoesEntityExist, v, &[]))
        {
            found.push(v);
        }
    }
    found
}

/// Where the title's spawn may have put a vehicle, as offsets from the player (right,
/// forward, up): searched when the vehicle nearest the player is one that was there before.
const AROUND: [[f32; 3]; 6] = [[0.0, 5.0, 0.0], [0.0, 10.0, 0.0], [4.0, 4.0, 0.0], [-4.0, 4.0, 0.0], [0.0, -5.0, 0.0], [0.0, 5.0, 4.0]];
/// The reach of each [`AROUND`] search.
const AROUND_REACH: f32 = 6.0;

/// The vehicle nearest a point (a packed vector, as GET_ENTITY_COORDS gives it).
fn closest_to(at: [u64; 2], reach: f32) -> Option<[u64; 2]> {
    guard_closest_filter();
    IN_CLOSEST.with(|f| f.set(true));
    let r = call(N::GetClosestVehicle, &[at[0], at[1], super::f(reach), 0, CLOSEST_FLAGS]);
    IN_CLOSEST.with(|f| f.set(false));
    let r = r?;
    (r[0] != 0).then_some([r[0], r[1]])
}

/// A read in GET_CLOSEST_VEHICLE's per-vehicle filter (1.0.2.1) of a
/// vehicle's model info, looked up by its id with no null check. A vehicle
/// whose id no longer resolves (one being taken away) faulted there, and
/// with it the game, as the trainer looked for the vehicle nearest the
/// player before a spawn. Only while [`closest_to`] runs on this thread, a
/// fault at that instruction ends the filter at its own "not this vehicle"
/// exit instead.
struct Unchecked {
    /// The faulting instruction and the code from it on.
    fault: usize,
    code: &'static str,
    /// The filter's "no" exit, in the same frame as the fault.
    reject: usize,
    reject_code: &'static str,
    /// The register the lookup's result is in, null at the fault.
    info: fn(&windows_sys::Win32::System::Diagnostics::Debug::CONTEXT) -> u64,
}

const UNCHECKED: [Unchecked; 2] = [
    // Of the vehicle itself (a player's log, 2026-12-16: read of 0x650):
    // `mov rax, [rax+0x650]`, `movsxd rcx, [rax+0x10]`; the exit
    // `xor edi, edi; mov eax, edi; add rsp, 0x28; pop ...`.
    Unchecked {
        fault: 0x4be_bb60,
        code: "48 8B 80 50 06 00 00 48 63 48 10",
        reject: 0x4be_bbb1,
        reject_code: "31 FF 89 F8 48 83 C4 28 5B 5D 5F 5E C3",
        info: |c| c.Rax,
    },
    // Before the walk over its seats (a player's log, 2026-12-17: read of
    // 0x8): `mov rcx, [r14+8]; call ...; cmp ebx, eax`; the exit
    // `xor ebp, ebp; mov eax, ebp; add rsp, 0x78; pop ...`.
    Unchecked {
        fault: 0x4aa_d563,
        code: "49 8B 4E 08 E8 14 8D 30 00 39 C3 0F 83",
        reject: 0x4aa_d5e9,
        reject_code: "31 ED 89 E8 48 83 C4 78 5B 5D 5F 5E 41 5C 41 5D 41 5E 41 5F C3",
        info: |c| c.R14,
    },
];
/// Which of [`UNCHECKED`] this image has, as 1.0.2.1 has them (a bit each).
static UNCHECKED_OK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Where a fault at `rva` resumes, if it is one of [`UNCHECKED`] that `ok`
/// has the bit of, with its lookup's result null.
fn rejected_at(ok: u32, rva: usize, ctx: &windows_sys::Win32::System::Diagnostics::Debug::CONTEXT) -> Option<usize> {
    let (i, u) = UNCHECKED.iter().enumerate().find(|(_, u)| u.fault == rva)?;
    (ok & 1 << i != 0 && (u.info)(ctx) == 0).then_some(u.reject)
}

thread_local! {
    static IN_CLOSEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn guard_closest_filter() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn skip_vehicle(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched and its context.
        let (r, ctx) = unsafe { (&*(*info).ExceptionRecord, &mut *(*info).ContextRecord) };
        let b = base();
        if b == 0
            || r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || !IN_CLOSEST.try_with(|f| f.get()).unwrap_or(false)
        {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        let rva = (r.ExceptionAddress as usize).wrapping_sub(b);
        let Some(reject) = rejected_at(UNCHECKED_OK.load(Ordering::Relaxed), rva, ctx) else {
            return EXCEPTION_CONTINUE_SEARCH;
        };
        let n = SKIPPED.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 4 {
            tracing::warn!(n, at = format_args!("{rva:#x}"), "trainer: a vehicle near the player has no model info; left out of the nearest-vehicle search");
        }
        ctx.Rip = (b + reject) as u64;
        EXCEPTION_CONTINUE_EXECUTION
    }
    static SKIPPED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let ok = UNCHECKED.iter().enumerate().filter(|(_, u)| code_at(u.fault, u.code) && code_at(u.reject, u.reject_code));
        let ok = ok.fold(0, |all, (i, _)| all | 1 << i);
        UNCHECKED_OK.store(ok, Ordering::Relaxed);
        if ok != 0 {
            // SAFETY: a handler that only acts on a fault at a checked
            // instruction, during the trainer's own call on this thread, and
            // resumes at the same function's exit with the frame as it is there.
            unsafe { AddVectoredExceptionHandler(1, Some(skip_vehicle)) };
        }
    });
}

fn release(sp: Spawner, request: Option<Box<[u64; 4]>>) {
    if let Some(mut r) = request {
        // SAFETY: as in `spawn`.
        let let_go: extern "system" fn(*mut u64) = unsafe { std::mem::transmute(sp.release) };
        let_go(r.as_mut_ptr());
    }
}

/// Adds `amount` to the played character's story wallet.
fn add_cash(amount: u64) -> &'static str {
    let b = base();
    let Some(ped) = read::<usize>(b + PLAYER_PED).filter(|&p| plausible(p)) else { return "trainer.done.not_done" };
    let Some(id) = read::<u32>(ped + 0x9c).filter(|id| id & 0x1ffff != 0x1ffff) else { return "trainer.done.not_done" };
    // SAFETY: checked by its code bytes; on the script thread, as the title calls it.
    let owner_of: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(b + INVENTORY_OWNER) };
    let owner = owner_of(id);
    if !plausible(owner) {
        return "trainer.done.no_wallet";
    }
    let Some(wallet) = read::<usize>(owner + WALLET_AT).filter(|&w| plausible(w)) else { return "trainer.done.no_wallet" };
    let Some(none) = read::<u32>(b + NO_TRANSACTION) else { return "trainer.done.not_done" };
    let (mut done, mut flag) = (none, 0u8);
    // SAFETY: as above.
    let add: extern "system" fn(usize, *mut u32, u32, u64, u32, *mut u8) = unsafe { std::mem::transmute(b + ADD_CASH) };
    add(wallet, &mut done, CASH_KIND, amount, CASH_REASON, &mut flag);
    if done == none { "trainer.done.wallet_refused" } else { "trainer.done.cash_added" }
}

/// Retail `1.0.2.1` `WEAPON_ADD` (`0x2ee4c60`) landing mode, verified at `0x192de36..0x192de70`
/// and `0x5d19306`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WeaponFit {
    /// Equip only if a carry slot is free; refuse if full (zero swap, zero drop).
    Keep,
    /// Equip; if carry slot is full, silently remove/stow one carried weapon of the same class
    /// via `0x5d193e1 -> 0x2ec0c50` (zero drop animation, zero ground pickup).
    SwapRemove,
    /// Wave-13 fallback (`+0x28=1, +0x2c=1, +0x7c=2`).
    LegacySwap,
}

#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WeaponDesc([u8; 0x90]);

/// Returns true for throwable weapon IDs (the only class that reads `[desc + 0x74]` as quantity at `0x2ee4ce0`).
fn is_throwable_weapon(id: u32) -> bool {
    super::weapons::CLASSES
        .iter()
        .find(|c| c.key == "throwables")
        .is_some_and(|c| c.weapons.iter().any(|&(_, w)| w == id))
}

impl WeaponDesc {
    /// Builds a byte-verified retail `1.0.2.1` `WEAPON_ADD` descriptor for weapon `id` and `fit`.
    /// Keeps `+0x74 = 0` for firearms/melee (matching the proven original `HEAD` descriptor byte-for-byte)
    /// and sets `+0x74 = 1` strictly for throwables (`0x2ee4ce0`).
    pub(crate) fn for_weapon(id: u32, fit: WeaponFit) -> Self {
        Self::for_weapon_with(id, fit, WEAPON_REASON, WEAPON_SLOT)
    }

    /// Builds a byte-verified retail `1.0.2.1` `WEAPON_ADD` descriptor with explicit `(reason, slot)`.
    pub(crate) fn for_weapon_with(id: u32, fit: WeaponFit, reason: u32, slot: u32) -> Self {
        let mut desc = Self([0; 0x90]);
        let (mode_2c, overflow_7c) = match fit {
            WeaponFit::Keep => (1u32, 0u32),
            WeaponFit::SwapRemove => (2u32, 2u32),
            WeaponFit::LegacySwap => (1u32, 2u32),
        };
        let qty_74 = u32::from(is_throwable_weapon(id));
        // +0x81 = 0 (NEVER Fit::Store — always lands on the player's usable carried wheel!).
        for (at, v) in [
            (0x28, 1u32),
            (0x2c, mode_2c),
            (0x64, id),
            (0x70, reason),
            (0x74, qty_74),
            (0x78, slot),
            (0x7c, overflow_7c),
        ] {
            desc.0[at..at + 4].copy_from_slice(&v.to_le_bytes());
        }
        desc
    }
}

/// Result of one synchronous `direct::give_weapon_step(id)` attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GiveOutcome {
    /// Weapon is already carried on the player's body; ammo was topped up.
    AlreadyCarried { ammo: bool },
    /// `WEAPON_ADD` accepted the weapon (async inventory transaction submitted).
    Given { fit: WeaponFit, ammo: bool },
    /// `WEAPON_ADD` was blocked by existing uncarried locker/ghost record(s), which have now been
    /// submitted for permanent removal via `REMOVE_ITEM_BY_GUID` (`0x114a4c0`) — caller should
    /// retry in 3–4 ticks after the remove transaction commits!
    LockerCleared { removed: u32 },
    /// `WEAPON_ADD` refused and no uncarried locker record was found to clear.
    Refused,
}

fn player_inventory() -> Option<(usize, usize, u32)> {
    let b = base();
    let ped = read::<usize>(b + PLAYER_PED).filter(|&p| plausible(p))?;
    let pid = read::<u32>(ped + 0x9c).filter(|id| id & 0x1ffff != 0x1ffff)?;
    let none = read::<u32>(b + NO_TRANSACTION)?;
    // SAFETY: checked by its code bytes; the title's own give calls it with the ped's id.
    let inventory_of: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(b + INVENTORY_OF) };
    let inventory = inventory_of(pid);
    plausible(inventory).then_some((b, inventory, none))
}

fn find_weapon_item(b: usize, weapons: usize, id: u32, where_filter: u32, state_filter: u32) -> usize {
    if !WEAPON_CLEAN_OK.load(Ordering::Relaxed) {
        return 0;
    }
    // SAFETY: byte-verified `0x1aeeb20` on script thread with valid `weapons = inventory + 0x190`.
    let find_fn: extern "system" fn(usize, *const u32, *const u32, *const u32) -> usize =
        unsafe { std::mem::transmute(b + FIND_WEAPON_ITEM) };
    find_fn(weapons, &id, &where_filter, &state_filter)
}

fn is_carried_direct(b: usize, weapons: usize, id: u32) -> bool {
    // Exact filter arguments used by `IS_PED_CARRYING_WEAPON` (`0x1aeea70`): where=1 (carried), state=0xFFFF_FFFF.
    plausible(find_weapon_item(b, weapons, id, 1, u32::MAX))
}

fn remove_item_guid(b: usize, inventory: usize, none: u32, guid: [u64; 2]) -> bool {
    if !WEAPON_CLEAN_OK.load(Ordering::Relaxed) || guid == [0, 0] {
        return false;
    }
    let mut tx = none;
    // SAFETY: byte-verified `0x114a4c0` (`_REMOVE_WEAPON_FROM_PED_BY_GUID` / `SwapRemove` target).
    let remove_fn: extern "system" fn(usize, *mut u32, *const [u64; 2], u64, u32) =
        unsafe { std::mem::transmute(b + REMOVE_ITEM_BY_GUID) };
    remove_fn(inventory, &mut tx, &guid, 1, REMOVE_REASON);
    tx != none
}

/// Removes one uncarried locker/ghost record for weapon `id` (NEVER touches carried weapons!).
/// Returns `true` if a blocking locker record was found and submitted for removal.
pub(super) fn purge_uncarried_locker_record(id: u32) -> bool {
    check();
    if !WEAPONS_OK.load(Ordering::Relaxed) || !WEAPON_CLEAN_OK.load(Ordering::Relaxed) {
        return false;
    }
    let Some((b, inventory, none)) = player_inventory() else { return false };
    let weapons = inventory + WEAPONS_AT;
    if is_carried_direct(b, weapons, id) {
        return false;
    }
    // Try `0x2ee4920` locker filter (`where=ANY, state=1/2`) and `0x12007d0` (`where=0, state=ANY`).
    let item = [(u32::MAX, 1u32), (u32::MAX, 2u32), (0u32, u32::MAX), (u32::MAX, u32::MAX)]
        .into_iter()
        .map(|(wf, sf)| find_weapon_item(b, weapons, id, wf, sf))
        .find(|&p| plausible(p))
        .unwrap_or(0);
    if item == 0 {
        return false;
    }
    let Some(guid) = read::<[u64; 2]>(item + 0x20).filter(|&g| g != [0, 0]) else {
        return false;
    };
    let ok = remove_item_guid(b, inventory, none, guid);
    if ok {
        tracing::info!(weapon = format_args!("{id:#x}"), "trainer: purged blocking uncarried locker/ghost weapon record");
    }
    ok
}

/// Tops up reserve ammo for weapon `id` directly via `AMMO_ADD` (`0x2ee4ff0`).
pub(super) fn fill_weapon_ammo_direct(id: u32) -> bool {
    check();
    if !WEAPONS_OK.load(Ordering::Relaxed) {
        return false;
    }
    let Some((b, inventory, none)) = player_inventory() else { return false };
    let weapons = inventory + WEAPONS_AT;
    let mut tx = none;
    // SAFETY: checked by its code bytes; on the script thread, on the same weapons.
    let add_ammo: extern "system" fn(usize, *mut u32, u32, i64, u32) = unsafe { std::mem::transmute(b + AMMO_ADD) };
    add_ammo(weapons, &mut tx, id, AMMO, LOADOUT_REASON);
    tx != none
}

/// Unlocks weapon usage anywhere (safehouses, interiors, Chapter 1 zones) when GTA VI clears bit `0x20`
/// on `[CWeaponManager + 0x1454]`, restoring both trainer-given weapons and ground pickups!
/// Returns `true` if weapons were re-enabled on this call.
pub(super) fn unlock_weapons_anywhere(ped: [u64; 2]) -> bool {
    check();
    if !WEAPONS_ANYWHERE_OK.load(Ordering::Relaxed) || ped == [0, 0] {
        return false;
    }
    let b = base();
    let Some(p) = read::<usize>(b + PLAYER_PED).filter(|&p| plausible(p)) else { return false };
    let Some(pid) = read::<u32>(p + 0x9c).filter(|id| id & 0x1ffff != 0x1ffff) else { return false };
    // SAFETY: byte-verified `WEAPON_MGR` (`0x4f3a1d0`) on the script thread (leaf ECS lookup).
    let wm_of: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(b + WEAPON_MGR) };
    let wm = wm_of(pid);
    if !plausible(wm) {
        return false;
    }
    let Some(flags) = read::<u8>(wm + WEAPON_MGR_ENABLED_OFF) else { return false };
    if (flags & WEAPON_MGR_ENABLED_BIT) != 0 {
        return false;
    }
    // SAFETY: byte-verified `SET_WEAPONS_ENABLED` (`0x4aa44c0`) on the script thread (0 `scrThread` reads).
    let set_enabled: extern "system" fn(*const [u64; 2], u64) = unsafe { std::mem::transmute(b + SET_WEAPONS_ENABLED) };
    set_enabled(&ped, 1);
    if !WEAPONS_ANYWHERE_LOGGED.swap(true, Ordering::Relaxed) {
        tracing::info!(
            wm = format_args!("{wm:#x}"),
            flags_before = format_args!("{flags:#x}"),
            "trainer: Weapons Anywhere unlocked disabled player weapons (safehouse/restricted zone bit 0x20 restored)"
        );
    }
    true
}

/// Returns the active player's retail `CInventory` integer ID (`[inventory + 8]`, verified at `0x4e9b520`),
/// used by the safe `INVENTORY_*` tree-walk natives in `trainer::ext`.
pub(super) fn player_inventory_id() -> Option<i32> {
    check();
    if !WEAPON_DIAG_OK.load(Ordering::Relaxed) {
        return None;
    }
    let (_, inventory, _) = player_inventory()?;
    read::<i32>(inventory + 8)
}

/// Returns the 16-byte GUID of the active player's weapon locker (when `tools == false`, slot `0x7a78c04d`)
/// or tools container (when `tools == true`, slot `0xc4de1c03`), directly from `CONTAINER_LOCKER` (`0x2ebe130`).
pub(super) fn active_container_guid(tools: bool) -> Option<[u64; 2]> {
    check();
    if !WEAPON_DIAG_OK.load(Ordering::Relaxed) {
        return None;
    }
    let (b, inventory, _) = player_inventory()?;
    let slot = if tools { 0xc4de_1c03u32 } else { 0x7a78_c04du32 };
    let mut guid = [0u64; 2];
    // SAFETY: byte-verified `0x2ebe130` on the script thread with valid `CInventory*` and out-GUID buffer.
    let get_container: extern "system" fn(usize, u32, *mut [u64; 2]) -> usize =
        unsafe { std::mem::transmute(b + CONTAINER_LOCKER_FN) };
    let node = get_container(inventory, slot, &mut guid);
    (plausible(node) && guid != [0, 0]).then_some(guid)
}

/// Removes an arbitrary inventory item by its 16-byte GUID via `REMOVE_ITEM_BY_GUID` (`0x114a4c0`).
pub(super) fn remove_inventory_guid(guid: [u64; 2]) -> bool {
    check();
    if !WEAPON_CLEAN_OK.load(Ordering::Relaxed) || guid == [0, 0] {
        return false;
    }
    let Some((b, inventory, none)) = player_inventory() else { return false };
    remove_item_guid(b, inventory, none, guid)
}

/// Restores `CWeaponInventory` carry limits (`+0x234` long guns = `2`, `+0x238` handguns = `2`,
/// `+0x244` melee/third = `1`) back to GTA VI's retail body attach-slot counts whenever they were
/// previously inflated (e.g., to `50/50/50`). Keeping `2/2/1` ensures `CARRY_CHECK` (`0x1614b50`)
/// properly invokes `Fit::SwapRemove` (`0x5d193e1`) so every given weapon lands on the usable wheel
/// instead of silently overflowing past the 2+2+1 physical body attach slots (`Kerosene/research/weapons/NOTES.md`).
pub(super) fn restore_retail_carry_limits() -> bool {
    check();
    if !CARRY_LIFT_OK.load(Ordering::Relaxed) || !WEAPONS_OK.load(Ordering::Relaxed) {
        return false;
    }
    let Some((_, inventory, _)) = player_inventory() else { return false };
    let wp = inventory + WEAPONS_AT;
    let Some(v) = read::<[u32; 9]>(wp + CARRY_BLOCK_OFF) else { return false };
    // Exact retail 1.0.2.1 invariant from `Kerosene/src/carry.cpp`: defaults `2/2/1`, hard caps `50/50`.
    if v[3] != 2 || v[4] != 2 || v[6] != 1 || v[7] != 50 || v[8] != 50 {
        return false;
    }
    let mut changed = false;
    for (cur, want, off) in [(v[1], 2u32, CARRY_LONG_OFF), (v[2], 2u32, CARRY_HANDGUN_OFF), (v[5], 1u32, CARRY_THIRD_OFF)] {
        if cur != want {
            // SAFETY: validated writable `CWeaponInventory` fields matching retail `1.0.2.1` signature proofs.
            unsafe { ((wp + off) as *mut u32).write_volatile(want) };
            changed = true;
        }
    }
    if changed {
        tracing::info!(
            inv = format_args!("{inventory:#x}"),
            before = format_args!("{}/{}/{}", v[1], v[2], v[5]),
            after = "2/2/1",
            "trainer: restored retail weapon carry limits so Fit::SwapRemove equips onto wheel"
        );
    }
    true
}

/// Runs one verified weapon-give attempt for weapon `id`:
/// 1. Restores retail `2/2/1` carry limits so `Fit::SwapRemove` (`0x5d193e1`) triggers cleanly when slots are full.
/// 2. If already carried on body (`FIND_WEAPON_ITEM` carried filter), tops up ammo immediately.
/// 3. Tries `VI_GIVE_ITEM_TO_PED_ASYNC`'s exact `(DEFAULT_REASON, WEAPON_SLOT)` first, then
///    `(WEAPON_REASON, WEAPON_SLOT)`, across `Keep -> SwapRemove -> LegacySwap` (NEVER `slot = 0`!).
/// 4. If all refuse, clears any blocking uncarried locker/ghost record by GUID (`FIND_WEAPON_ITEM` AND
///    full `INVENTORY_*` tree walk via `ext::purge_locker_ghost_records`) so the retry succeeds cleanly!
pub(super) fn give_weapon_step(id: u32) -> Option<GiveOutcome> {
    check();
    if !WEAPONS_OK.load(Ordering::Relaxed) {
        return None;
    }
    let _ = restore_retail_carry_limits();
    let (b, inventory, none) = player_inventory()?;
    let weapons = inventory + WEAPONS_AT;

    // SAFETY: checked by its code bytes; on the script thread, with the arguments the title's own callers pass.
    let add: extern "system" fn(usize, *mut u32, *const WeaponDesc, *const Callbacks) =
        unsafe { std::mem::transmute(b + WEAPON_ADD) };
    let add_ammo: extern "system" fn(usize, *mut u32, u32, i64, u32) = unsafe { std::mem::transmute(b + AMMO_ADD) };
    #[repr(C, align(16))]
    struct Callbacks([u8; 0x110]);
    let callbacks = Callbacks([0; 0x110]);

    if is_carried_direct(b, weapons, id) {
        let mut ammo_tx = none;
        add_ammo(weapons, &mut ammo_tx, id, AMMO, LOADOUT_REASON);
        let ammo = ammo_tx != none;
        tracing::info!(weapon = format_args!("{id:#x}"), carried = true, ammo, "trainer: weapon already carried (ammo topped up)");
        return Some(GiveOutcome::AlreadyCarried { ammo });
    }

    // Both reasons MUST pass `WEAPON_SLOT` (`0xa1212100`) so `0x181a384` runs automatic slot lookup (`0x2ebdc40`)!
    for (reason, fits) in [
        (DEFAULT_REASON, [WeaponFit::Keep, WeaponFit::SwapRemove, WeaponFit::LegacySwap].as_slice()),
        (WEAPON_REASON, [WeaponFit::Keep, WeaponFit::SwapRemove, WeaponFit::LegacySwap].as_slice()),
    ] {
        for &fit in fits {
            let desc = WeaponDesc::for_weapon_with(id, fit, reason, WEAPON_SLOT);
            let mut tx = none;
            add(weapons, &mut tx, &desc, &callbacks);
            if tx != none {
                let mut ammo_tx = none;
                add_ammo(weapons, &mut ammo_tx, id, AMMO, LOADOUT_REASON);
                let ammo = ammo_tx != none;
                tracing::info!(
                    weapon = format_args!("{id:#x}"),
                    ?fit,
                    reason = format_args!("{reason:#x}"),
                    given = true,
                    ammo,
                    "trainer: weapon given"
                );
                return Some(GiveOutcome::Given { fit, ammo });
            }
        }
    }

    // All carried-give modes returned NO_TRANSACTION while the weapon is NOT carried:
    // check for an uncarried locker/ghost record via `0x1aeeb20` (`filter[3]=2`) first!
    // (`trainer::ext::step_weapon_jobs` ALSO walks the full `INVENTORY_*` tree to catch records hidden from `0x1aeeb20`!)
    let mut removed = 0u32;
    if WEAPON_CLEAN_OK.load(Ordering::Relaxed) {
        for (wf, sf) in [(u32::MAX, 1u32), (u32::MAX, 2u32), (0u32, u32::MAX), (u32::MAX, u32::MAX)] {
            let item = find_weapon_item(b, weapons, id, wf, sf);
            if !plausible(item) {
                continue;
            }
            let Some(guid) = read::<[u64; 2]>(item + 0x20).filter(|&g| g != [0, 0]) else {
                continue;
            };
            if remove_item_guid(b, inventory, none, guid) {
                removed += 1;
                break;
            }
        }
    }
    if removed > 0 {
        tracing::info!(
            weapon = format_args!("{id:#x}"),
            removed,
            "trainer: cleared blocking locker/ghost record; retrying weapon give"
        );
        return Some(GiveOutcome::LockerCleared { removed });
    }

    // Exact step-level diagnostics so a refusal always tells us WHICH retail gate said no!
    let mut ammo_tx = none;
    add_ammo(weapons, &mut ammo_tx, id, AMMO, LOADOUT_REASON);
    let ammo = ammo_tx != none;
    let wallet = read::<usize>(weapons + 8).unwrap_or(0);
    let inv_inner = if plausible(wallet) { read::<usize>(wallet + 0x10).unwrap_or(0) } else { 0 };
    let inv_tx_owner = if plausible(inv_inner) { read::<usize>(inv_inner + 0x70).unwrap_or(0) } else { 0 };
    let mgr_state = read::<u32>(b + INV_MGR_STATE_RVA).unwrap_or(u32::MAX);
    let inv_id = read::<i32>(inventory + 8).unwrap_or(-1);
    let carry_v = read::<[u32; 9]>(weapons + CARRY_BLOCK_OFF).unwrap_or([0; 9]);
    let (can_add_keep, can_add_swap, existing_ptr, tx_ready) = if WEAPON_DIAG_OK.load(Ordering::Relaxed) {
        // SAFETY: byte-verified read-only `0x2ee4920` (`CAN_ADD`) and `0x4dd080` (`TX_READY`) on script thread.
        let can_add_fn: extern "system" fn(usize, *mut WeaponDesc, *mut usize) -> u8 =
            unsafe { std::mem::transmute(b + CAN_ADD_FN) };
        let tx_ready_fn: extern "system" fn(usize) -> u8 = unsafe { std::mem::transmute(b + TX_READY_FN) };
        let mut d_keep = WeaponDesc::for_weapon_with(id, WeaponFit::Keep, DEFAULT_REASON, WEAPON_SLOT);
        let mut ex_keep = 0usize;
        let ok_keep = can_add_fn(weapons, &mut d_keep, &mut ex_keep) != 0;
        let mut d_swap = WeaponDesc::for_weapon_with(id, WeaponFit::SwapRemove, DEFAULT_REASON, WEAPON_SLOT);
        let mut ex_swap = 0usize;
        let ok_swap = can_add_fn(weapons, &mut d_swap, &mut ex_swap) != 0;
        let ready = plausible(inv_inner) && tx_ready_fn(inv_inner) != 0;
        (ok_keep, ok_swap, if ex_keep != 0 { ex_keep } else { ex_swap }, ready)
    } else {
        (false, false, 0, false)
    };
    let wm_flags = read::<usize>(b + PLAYER_PED)
        .filter(|&p| plausible(p))
        .and_then(|p| read::<u32>(p + 0x9c))
        .filter(|_| WEAPONS_ANYWHERE_OK.load(Ordering::Relaxed))
        .and_then(|pid| {
            // SAFETY: byte-verified `WEAPON_MGR` leaf ECS lookup.
            let wm_of: extern "system" fn(u32) -> usize = unsafe { std::mem::transmute(b + WEAPON_MGR) };
            let wm = wm_of(pid);
            plausible(wm).then(|| read::<u8>(wm + WEAPON_MGR_ENABLED_OFF)).flatten()
        })
        .unwrap_or(0xff);
    tracing::info!(
        weapon = format_args!("{id:#x}"),
        given = false,
        ammo,
        can_add_keep,
        can_add_swap,
        existing_ptr = format_args!("{existing_ptr:#x}"),
        tx_ready,
        inv_id,
        inv = format_args!("{inventory:#x}"),
        wallet = format_args!("{wallet:#x}"),
        inv_tx_owner = format_args!("{inv_tx_owner:#x}"),
        mgr_state,
        carry = format_args!("{}/{}/{}", carry_v[1], carry_v[2], carry_v[5]),
        wm_flags = format_args!("{wm_flags:#x}"),
        "trainer: weapon refused"
    );
    Some(GiveOutcome::Refused)
}

/// Gives weapon `id` (one of `super::weapons::CLASSES`) to the played character, with its
/// ammo: tries `Fit::Keep` first, then zero-drop `Fit::SwapRemove`, and automatically queues
/// self-healing locker-record cleanup + post-commit ammo refill through `trainer::ext`!
pub(super) fn give_weapon(id: u32) -> &'static str {
    check();
    if !WEAPONS_OK.load(Ordering::Relaxed) {
        return "trainer.done.not_matched";
    }
    match give_weapon_step(id) {
        Some(GiveOutcome::AlreadyCarried { .. } | GiveOutcome::Given { .. }) => {
            super::ext::notify_weapon_given(id, false);
            "trainer.done.weapon_given"
        }
        Some(GiveOutcome::LockerCleared { .. }) => {
            super::ext::queue_weapon_retry(id, false, 4);
            "trainer.done.weapon_given"
        }
        Some(GiveOutcome::Refused) => {
            // Queue immediate inventory-tree ghost/locker cleanup + slot-free retry on the same tick!
            super::ext::queue_weapon_retry(id, false, 0);
            "trainer.done.weapon_given"
        }
        None => "trainer.done.not_done",
    }
}

/// How far the road may be for a spawned vehicle to be put on it (else it stays in front).
const ROAD_NEAR: f32 = 60.0;

/// Remove tracker asked for while the trackers were still being looked for.
static UNTRACK_ASKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// How long the trackers of a vehicle just spawned are tried to be taken off.
const UNTRACK_FOR: Duration = Duration::from_secs(60);

/// Each update after a spawn: its trackers off, once the player is in it and the tracker
/// types are known.
pub(super) fn untrack(t: &mut Thread, now: Instant) {
    if UNTRACK_ASKED.swap(false, std::sync::atomic::Ordering::Relaxed) {
        t.untrack = Some((now + UNTRACK_FOR, now));
    }
    let Some((until, next)) = t.untrack else { return };
    if now < next {
        return;
    }
    t.untrack = Some((until, now + Duration::from_millis(500)));
    match super::tracker::remove() {
        super::tracker::Removed::Later | super::tracker::Removed::NoVehicle if now < until => {}
        r => {
            t.untrack = None;
            if let super::tracker::Removed::Done(n) = r {
                tracing::info!(n, "trainer: the vehicle's trackers taken off");
                super::note("trainer.done.tracker_removed".to_owned());
            }
        }
    }
}

/// An action of this module; `None` when `key` isn't one of them.
pub(super) fn run(key: &str) -> Option<&'static str> {
    if key == "remove_tracker" {
        return Some(match super::tracker::remove() {
            super::tracker::Removed::Done(_) => "trainer.done.tracker_removed",
            // Taken off once the trackers are found (the update keeps trying, as after a spawn).
            super::tracker::Removed::Later => {
                UNTRACK_ASKED.store(true, std::sync::atomic::Ordering::Relaxed);
                "trainer.done.tracker_looking"
            }
            super::tracker::Removed::None => "trainer.done.no_tracker",
            super::tracker::Removed::NoVehicle => "trainer.done.no_vehicle",
            super::tracker::Removed::NotMatched => "trainer.done.not_matched",
        });
    }
    if let Some(&(_, amount)) = CASH.iter().find(|(k, _)| *k == key) {
        check();
        return Some(if CASH_OK.load(Ordering::Relaxed) { add_cash(amount) } else { "trainer.done.not_matched" });
    }
    None
}

/// Each update while a vehicle is asked for: once it is near the player, it
/// is made theirs (not stolen, nothing reported) and they are put in it.
pub(super) fn frame(t: &mut Thread, c: &Ctx, now: Instant) {
    let Some(s) = t.spawning.as_mut() else { return };
    if now < s.next {
        return;
    }
    s.next = now + Duration::from_millis(300);
    if s.request.is_some() {
        let Some(sp) = spawner() else {
            t.spawning = None;
            return;
        };
        let request = s.request.as_mut().map_or(std::ptr::null_mut(), |r| r.as_mut_ptr());
        // SAFETY: as in `spawn`.
        let loaded: extern "system" fn(*mut u64) -> u8 = unsafe { std::mem::transmute(sp.loaded) };
        if loaded(request) == 0 {
            if now >= s.until {
                let r = s.request.take();
                t.spawning = None;
                release(sp, r);
                super::set_spawn_stage(None);
                tracing::info!("trainer: the vehicle's model did not load in time");
                super::note("trainer.done.no_load".to_owned());
            }
            return;
        }
        // In: the title's own spawn now makes it in front of the player.
        // SAFETY: as in `spawn`.
        let make: extern "system" fn(u64) = unsafe { std::mem::transmute(sp.spawn) };
        s.before = (c.veh, nearest(c));
        make(s.key);
        let r = s.request.take();
        release(sp, r);
        s.until = now + SPAWN_LOOK;
        super::set_spawn_stage(Some(super::SpawnStage::Placing));
        tracing::info!("trainer: the vehicle's model is in; spawned");
        return;
    }
    let model = |v: [u64; 2]| ent(N::GetEntityModel, v, &[]).map_or(0, |r| r[0]);
    let near = nearest(c);
    if !s.logged {
        s.logged = true;
        tracing::info!(
            key = format_args!("{:#x}", s.key),
            in_model = format_args!("{:#x}", c.veh.map_or(0, model)),
            near_model = format_args!("{:#x}", near.map_or(0, model)),
            new_seat = c.veh.is_some() && c.veh != s.before.0,
            new_near = near.is_some() && near != s.before.1,
            "trainer: looking for the spawned vehicle"
        );
    }
    // Of its model first; else new since it was made (the vehicle the player is in, then
    // the nearest). Never one that was there before the spawn: a saved car of the same
    // model parked nearest was taken for the new one, moved under the player, and the new
    // one left in the air (a player, 2026-12-17).
    let old = |v: &[u64; 2]| Some(*v) == s.before.0 || Some(*v) == s.before.1;
    let found = [c.veh, near]
        .into_iter()
        .flatten()
        .find(|v| model(*v) == s.key && !old(v))
        // The nearest is one that was there before (a saved car of the same model, driven
        // just before): search around the player for a new one of the model.
        .or_else(|| {
            AROUND.iter().find_map(|o| {
                let at = ent(N::GetOffsetFromEntityInWorldCoords, c.ped, &super::v3(*o))?;
                closest_to([at[0], at[1]], AROUND_REACH).filter(|v| model(*v) == s.key && !old(v))
            })
        })
        .or_else(|| c.veh.filter(|v| Some(*v) != s.before.0))
        .or_else(|| near.filter(|v| Some(*v) != s.before.1));
    let Some(v) = found else {
        if now >= s.until {
            t.spawning = None;
            super::set_spawn_stage(None);
            tracing::info!("trainer: the spawned vehicle was not found near the player");
            super::note("trainer.done.spawn_not_found".to_owned());
        }
        return;
    };
    // The title's spawn leaves it up in the air, its physics asleep: on the road nearest the
    // player (when one is near), on its wheels, woken, and nudged down so that it lands.
    if let Some(home) = super::more::coords(c.ped)
        && let Some(n) = super::more::road_node(home)
        && (n[0] - home[0]).hypot(n[1] - home[1]) < ROAD_NEAR
    {
        super::put(v, [n[0], n[1], n[2] + 0.5]);
    }
    ent(N::SetVehicleOnGroundProperly, v, &[0, 0, 0]);
    ent(N::FreezeEntityPosition, v, &[0]);
    let down = super::v3([0.0, 0.0, -1.5]);
    ent(N::SetEntityVelocity, v, &[down[0], down[1]]);
    ent(N::SetVehicleIsStolen, v, &[0]);
    ent(N::SetVehicleHasBeenOwnedByPlayer, v, &[1]);
    ent(N::SetVehicleInfluencesWantedLevel, v, &[0]);
    call(N::CancelAllPoliceReports, &[]);
    if super::ext::warp_in_spawn() && c.veh != Some(v) {
        call(N::SetPedIntoVehicle, &[c.ped[0], c.ped[1], v[0], v[1], u64::MAX]);
    }
    super::ext::on_vehicle_spawned(v);
    t.spawning = None;
    t.untrack = Some((now + UNTRACK_FOR, now));
    super::set_spawn_stage(None);
    tracing::info!("trainer: the spawned vehicle is the player's");
    super::note("trainer.done.spawned".to_owned());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every script function and every place of 1.0.2.1's that the trainer uses is in the game's program where the tables say.
    #[test]
    #[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
    fn every_place_is_the_programs() {
        let file = std::fs::read(std::env::var("HUSTLER_TEST_PROGRAM").unwrap()).unwrap();
        let info = darner_pe::ImageInfo::parse(&file).unwrap();
        let mut image = vec![0u8; info.size_of_image as usize];
        image[..0x1000].copy_from_slice(&file[..0x1000]);
        for section in &info.sections {
            let (from, len) = (section.file_offset as usize, section.file_size.min(section.virtual_size) as usize);
            let len = len.min(file.len().saturating_sub(from));
            if len > 0 {
                image[section.rva as usize..][..len].copy_from_slice(&file[from..][..len]);
            }
        }
        let base = image.as_ptr() as usize;
        assert!(crate::scripthook::begins_as_known(&image));
        // The table of the cheats' handlers has addresses, which go with where the program is.
        let to = i32::from_le_bytes(image[CHEAT_DISPATCH + 27..][..4].try_into().unwrap());
        let table = (CHEAT_DISPATCH + 31).wrapping_add_signed(to as isize);
        for row in image[table..][..8 * 64].chunks_exact_mut(8) {
            let at = u64::from_le_bytes((&*row).try_into().unwrap()).wrapping_sub(info.image_base);
            if at < u64::from(info.size_of_image) {
                row.copy_from_slice(&(base as u64 + at).to_le_bytes());
            }
        }
        crate::scripthook::pretend(base);
        let missing: Vec<_> = super::super::TABLE.iter().filter(|n| !crate::scripthook::check(std::slice::from_ref(n))).collect();
        assert!(missing.is_empty(), "{missing:x?}");
        let ext_missing: Vec<_> = super::super::ext::EXT_TABLE.iter().filter(|n| !crate::scripthook::check(std::slice::from_ref(n))).collect();
        assert!(ext_missing.is_empty(), "ext natives missing: {ext_missing:x?}");
        check();
        let found = [&CASH_OK, &WEAPONS_OK, &WEAPON_CLEAN_OK, &WEAPON_DIAG_OK, &WEAPONS_ANYWHERE_OK, &CARRY_LIFT_OK, &CHEATS_OK]
            .map(|ok| ok.load(Ordering::Relaxed));
        assert_eq!(
            found,
            [true; 7],
            "the wallet, the weapons, the weapon cleaner, weapon diagnostics/locker, weapons anywhere, carry lift, the vehicles"
        );
        assert!(
            WEAPON_FIT_PROOF_CODE.iter().all(|&(rva, code)| code_at(rva, code)),
            "retail 1.0.2.1 WEAPON_ADD / VI_GIVE_ITEM_TO_PED_ASYNC Fit dispatch bytes must match"
        );
        assert!(UNCHECKED.iter().all(|u| code_at(u.fault, u.code) && code_at(u.reject, u.reject_code)));
        assert!(super::super::WIND_VECTOR_CODE.iter().all(|&(rva, code)| code_at(rva, code)));
        assert!(crate::engine::cutscene_bars::is_in(&image));
    }

    #[test]
    fn only_a_null_lookup_at_a_checked_place_is_stepped_over() {
        use windows_sys::Win32::System::Diagnostics::Debug::CONTEXT;
        let ctx = |rax, r14| CONTEXT { Rax: rax, R14: r14, ..Default::default() };
        let at = super::rejected_at;
        assert_eq!(at(3, 0x4be_bb60, &ctx(0, 9)), Some(0x4be_bbb1));
        assert_eq!(at(3, 0x4aa_d563, &ctx(9, 0)), Some(0x4aa_d5e9));
        // The lookup gave something: another fault, left alone.
        assert_eq!(at(3, 0x4be_bb60, &ctx(9, 0)), None);
        assert_eq!(at(3, 0x4aa_d563, &ctx(0, 9)), None);
        // Code that isn't 1.0.2.1's, or another place.
        assert_eq!(at(1, 0x4aa_d563, &ctx(9, 0)), None);
        assert_eq!(at(2, 0x4be_bb60, &ctx(0, 9)), None);
        assert_eq!(at(3, 0x4aa_d567, &ctx(0, 0)), None);
    }

    #[test]
    fn the_actions_are_named_and_counted() {
        assert_eq!(super::CASH.len(), 3);
        assert!(super::plausible(0x1_4000_0000) && !super::plausible(0x1_4000_0001) && !super::plausible(8));
    }

    #[test]
    fn weapon_desc_matches_retail_fit_keep_swap_remove_and_never_sets_store() {
        let rd32 = |d: &WeaponDesc, off: usize| u32::from_le_bytes(d.0[off..off + 4].try_into().unwrap());
        let glr40 = 0x7115_d13au32;
        let frag = 0xc24e_18bfu32;

        let keep = WeaponDesc::for_weapon(glr40, WeaponFit::Keep);
        assert_eq!(rd32(&keep, 0x28), 1);
        assert_eq!(rd32(&keep, 0x2c), 1);
        assert_eq!(rd32(&keep, 0x64), glr40);
        assert_eq!(rd32(&keep, 0x6c), 0);
        assert_eq!(rd32(&keep, 0x70), WEAPON_REASON);
        assert_eq!(rd32(&keep, 0x74), 0); // firearms keep +0x74=0 matching original HEAD descriptor
        assert_eq!(rd32(&keep, 0x78), WEAPON_SLOT);
        assert_eq!(rd32(&keep, 0x7c), 0); // 0x5d19306: refuse when full (Keep)
        assert_eq!(keep.0[0x81], 0); // NEVER Fit::Store!

        let swap = WeaponDesc::for_weapon(glr40, WeaponFit::SwapRemove);
        assert_eq!(rd32(&swap, 0x28), 1);
        assert_eq!(rd32(&swap, 0x2c), 2);
        assert_eq!(rd32(&swap, 0x74), 0);
        assert_eq!(rd32(&swap, 0x7c), 2); // 0x5d193e1 -> 0x2ec0c50 (zero-drop swap!)
        assert_eq!(swap.0[0x81], 0);

        let legacy = WeaponDesc::for_weapon(glr40, WeaponFit::LegacySwap);
        assert_eq!(rd32(&legacy, 0x28), 1);
        assert_eq!(rd32(&legacy, 0x2c), 1);
        assert_eq!(rd32(&legacy, 0x74), 0);
        assert_eq!(rd32(&legacy, 0x7c), 2);
        assert_eq!(legacy.0[0x81], 0);

        let throwable = WeaponDesc::for_weapon(frag, WeaponFit::Keep);
        assert_eq!(rd32(&throwable, 0x74), 1); // quantity=1 strictly for throwables (0x2ee4ce0)
    }
}
