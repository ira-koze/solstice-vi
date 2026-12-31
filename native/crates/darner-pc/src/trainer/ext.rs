//! Solstice VI (`F4`) Native Trainer extension engine: 66 live-PE-verified `1.0.2.1` script
//! natives (all audited for zero `scrThread::GetActiveThread()` crash hazards!) + byte-verified
//! `g_clockPausedByScript` (`+0x92E_0031`) clock pause + Kerosene PI Super Run & Super Jump
//! (with 0.12 s takeoff + world-space PI gravity cancellation + Explosive Landing) + Self-Healing
//! Usable-Wheel Weapon Delivery (Fit::Keep -> Fit::SwapRemove + Locker Ghost Purge + Max Ammo +
//! Post-Commit Equip) + Explosive Melee + LS Customs Paint/Tint/Max-Upgrade/Rocket-Boost/Vehicle-Jump/
//! Drive-on-Water + Persistent Personal Garage + Criminal Profile + 12 s Rewind Time + Bodyguard
//! Squad + Gravity/Density + Built-In Cop Proximity Radar + Emotes + Clean Quit.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::scripthook::{self, Native};

use super::{
    Ctx, N as BaseN, Thread, call as base_call, direct, ent as base_ent, f, garage, joaat, profile, put, rewind, squad, start_landing, to_v3, truthy, v3,
    weapons,
};

#[derive(Clone, Copy)]
#[repr(usize)]
pub(super) enum ExtN {
    GetClockHours,
    GetClockMinutes,
    SetTimeScale,
    SetPedInfiniteAmmoClip,
    SetArmourProfile,
    ViGetPedVital,
    ViGetPedVitalMax,
    ViSetPedVital,
    GetEntityMaxHealth,
    ClearPedBloodDamage,
    SetPedMoveRateOverride,
    GetEntitySpeedVector,
    GetEntityForwardVector,
    ApplyForceToEntity,
    IsEntityInAir,
    IsPedFalling,
    IsPedJumping,
    IsPedOnFoot,
    IsPedSprinting,
    IsPedRunning,
    IsPedWalking,
    GetSafeCoordForPed,
    GetWaterHeightNoWaves,
    ClearArea,
    // --- Wave 14 Solstice VI verified safe 1.0.2.1 natives (zero GetActiveThread!) ---
    ApplyForceToEntityCenterOfMass,
    ClearPedTasks,
    ClearPedTasksImmediately,
    SetEntityCanBeDamaged,
    IsEntityInWater,
    GetEntityHealth,
    IsEntityDead,
    SetGravityLevel,
    TaskStartScenarioInPlaceHash,
    SetCurrentPedWeapon,
    RemoveAllPedWeaponsOfCategory,
    GetVehicleModSlotItem,
    AddVehicleCustomItem3,
    RemoveVehicleCustomItem,
    GetPedNearbyPeds,
    GetPedGroupIndex,
    SetPedAsGroupMember,
    TaskFollowToOffsetOfEntity,
    TaskCombatPed,
    SetBlockingOfNonTemporaryEvents,
    SetPedKeepTask,
    IsPedAPlayer,
    IsPedHuman,
    IsPedSwimming,
    IsPedClimbing,
    IsPedInMeleeCombat,
    SetPedLawBehaviour,
    IsPedACop,
    GetEntityHeading,
    SetEntityHeading,
    SetEntityCoordsNoOffset,
    GetPlayerCharacterHash,
    SetParkedVehicleDensity,
    GetEntityUprightValue,
    SetVehicleDoorShut,
    OverrideNitrousCapacity,
    // --- Wave 17 verified safe 1.0.2.1 weapon/ammo natives (depth-6 CFG audited: 0 GetActiveThread!) ---
    IsPedCarryingWeapon,
    GetCurrentPedWeapon,
    GetPedAmmoTypeFromWeapon,
    GetMaxAmmo,
    SetPedAmmoByType,
    RemovePedWeaponsOfType,
    // --- Wave 29 verified safe 1.0.2.1 inventory-tree & GUID weapon natives (0 GetActiveThread!) ---
    SetCurrentPedWeaponByGuid,
    RemoveWeaponFromPedByGuid,
    InventoryGetGuidFromItemid,
    InventoryGetInventoryItem,
    InventoryGetInventoryItemChild,
}

pub(crate) const EXT_COUNT: usize = 71;

/// All 66 Wave 13–17 extension script natives verified safe on retail build `1.0.2.1` outside a
/// live `scrThread`. Unsafe `scrThread`-dereferencing natives (`PAUSE_CLOCK`, `SET_ENTITY_AS_MISSION_ENTITY`,
/// `DELETE_ENTITY`, `REMOVE_BLIP`, `BLIP_ADD_FOR_COORDS`) and crashing `SET_AMMO_IN_CLIP` are
/// strictly excluded and guarded by unit tests.
pub(crate) const EXT_TABLE: [Native; EXT_COUNT] = [
    Native { rva: 0x3cd0e10, hash: 0x3d4e6e6637d30df7 }, // GET_CLOCK_HOURS
    Native { rva: 0x3cd0e60, hash: 0x47dc2440b1e9ddce }, // GET_CLOCK_MINUTES
    Native { rva: 0x3e91720, hash: 0xaf7ab7a9697d509f }, // SET_TIME_SCALE
    Native { rva: 0x4a90c30, hash: 0x494358be0455e1f9 }, // SET_PED_INFINITE_AMMO_CLIP
    Native { rva: 0x4bd7960, hash: 0x3a50383585bb93aa }, // SET_ARMOUR_PROFILE
    Native { rva: 0x4bcb960, hash: 0x8a0d044446e8fb87 }, // VI_GET_PED_VITAL
    Native { rva: 0x4bcd1b0, hash: 0x9b2b5774602469a3 }, // VI_GET_PED_VITAL_MAX
    Native { rva: 0x4bd79e0, hash: 0xc3357af4a6e5dec9 }, // VI_SET_PED_VITAL
    Native { rva: 0x3c0a3e0, hash: 0x92e8f3c3ea28a89f }, // GET_ENTITY_MAX_HEALTH
    Native { rva: 0x4bc7ca0, hash: 0x5a5ba7e8701dd98a }, // CLEAR_PED_BLOOD_DAMAGE
    Native { rva: 0x4bd6370, hash: 0x5af5c62ef7a407f0 }, // SET_PED_MOVE_RATE_OVERRIDE
    Native { rva: 0x3c0a880, hash: 0x95be623a0d24f67e }, // GET_ENTITY_SPEED_VECTOR
    Native { rva: 0x3c09e60, hash: 0xa44f6468dbed263f }, // GET_ENTITY_FORWARD_VECTOR
    Native { rva: 0x3c05850, hash: 0xccc0f63b0ea170a2 }, // APPLY_FORCE_TO_ENTITY
    Native { rva: 0x3c0ded0, hash: 0xb68dff497791c813 }, // IS_ENTITY_IN_AIR
    Native { rva: 0x4bd0500, hash: 0x0e3b205c046d5efd }, // IS_PED_FALLING
    Native { rva: 0x4bd0ea0, hash: 0xff5f4068312543a6 }, // IS_PED_JUMPING
    Native { rva: 0x4bd1280, hash: 0x4c80a64dfe011982 }, // IS_PED_ON_FOOT
    Native { rva: 0x44c14b0, hash: 0xd3f03e97a81ba832 }, // IS_PED_SPRINTING
    Native { rva: 0x44c1430, hash: 0xe890d75d3ad79003 }, // IS_PED_RUNNING
    Native { rva: 0x44c09c0, hash: 0xd464f8e521b3e7b4 }, // IS_PED_WALKING
    Native { rva: 0x4bce580, hash: 0x75be663549e37178 }, // GET_SAFE_COORD_FOR_PED
    Native { rva: 0x4a87930, hash: 0x5d9d3fc0230c96f5 }, // GET_WATER_HEIGHT_NO_WAVES
    Native { rva: 0x3e82f40, hash: 0x15882a4ec477d569 }, // CLEAR_AREA
    // Wave 14 Solstice VI verified safe additions:
    Native { rva: 0x3c057c0, hash: 0xaccb24c8ce258313 }, // APPLY_FORCE_TO_ENTITY_CENTER_OF_MASS
    Native { rva: 0x44bd630, hash: 0xe9500d321e10c3ed }, // CLEAR_PED_TASKS
    Native { rva: 0x44bd5c0, hash: 0x834cdf67555cb075 }, // CLEAR_PED_TASKS_IMMEDIATELY
    Native { rva: 0x3c13310, hash: 0x46f179e0f2f92add }, // SET_ENTITY_CAN_BE_DAMAGED
    Native { rva: 0x3c0e0a0, hash: 0x53bb98dc221a3eda }, // IS_ENTITY_IN_WATER
    Native { rva: 0x3c09f50, hash: 0x158c3f087dc97878 }, // GET_ENTITY_HEALTH
    Native { rva: 0x3c0ddb0, hash: 0x18afb44582a4e077 }, // IS_ENTITY_DEAD
    Native { rva: 0x3e907e0, hash: 0x469b4d7149a5cd26 }, // SET_GRAVITY_LEVEL
    Native { rva: 0x44c85f0, hash: 0xedd6eab0adb4abc9 }, // TASK_START_SCENARIO_IN_PLACE_HASH
    Native { rva: 0x4a8eca0, hash: 0xab6883f352096d4d }, // SET_CURRENT_PED_WEAPON
    Native { rva: 0x4a8be80, hash: 0xb6bd7f776a5b4aec }, // REMOVE_ALL_PED_WEAPONS_OF_CATEGORY
    Native { rva: 0x4a82780, hash: 0x5f92584040affa8b }, // GET_VEHICLE_MOD_SLOT_ITEM
    Native { rva: 0x4a7e390, hash: 0xf8d9720ab9633c40 }, // ADD_VEHICLE_CUSTOM_ITEM_3
    Native { rva: 0x4a8cf40, hash: 0xbaf45734dd937c4e }, // REMOVE_VEHICLE_CUSTOM_ITEM
    Native { rva: 0x4bcb640, hash: 0x8173b594dc070a03 }, // GET_PED_NEARBY_PEDS
    Native { rva: 0x4bcc890, hash: 0x4b18598a0e9d1ecc }, // GET_PED_GROUP_INDEX
    Native { rva: 0x4bd7b80, hash: 0x9a24ce4a60cb7f01 }, // SET_PED_AS_GROUP_MEMBER
    Native { rva: 0x44c58a0, hash: 0xca847381cfb51bd1 }, // TASK_FOLLOW_TO_OFFSET_OF_ENTITY
    Native { rva: 0x44c4990, hash: 0xf8453b7b0e991b7b }, // TASK_COMBAT_PED
    Native { rva: 0x4bd5cb0, hash: 0x9268240b607556b2 }, // SET_BLOCKING_OF_NON_TEMPORARY_EVENTS
    Native { rva: 0x4bd95e0, hash: 0xf043fd1068e2c789 }, // SET_PED_KEEP_TASK
    Native { rva: 0x4bcfb50, hash: 0x73934974edacb3cb }, // IS_PED_A_PLAYER
    Native { rva: 0x4bd0a10, hash: 0x566d8862467ff9e2 }, // IS_PED_HUMAN
    Native { rva: 0x4bd1ab0, hash: 0xed6a4b3d621cd89c }, // IS_PED_SWIMMING
    Native { rva: 0x4bcff40, hash: 0xb74019dcac1734b0 }, // IS_PED_CLIMBING
    Native { rva: 0x4bd0af0, hash: 0xe152aea6b1df64d3 }, // IS_PED_IN_MELEE_COMBAT
    Native { rva: 0x3e90cc0, hash: 0x0e8bd0b87e6522a1 }, // SET_PED_LAW_BEHAVIOUR
    Native { rva: 0x3e8c080, hash: 0xcc532654bf7ae433 }, // IS_PED_A_COP
    Native { rva: 0x3c09ed0, hash: 0x91d0aaf83dcf226a }, // GET_ENTITY_HEADING
    Native { rva: 0x3c13b80, hash: 0xba3b9ae430d463f9 }, // SET_ENTITY_HEADING
    Native { rva: 0x3c136d0, hash: 0x53e25c7adc65ccae }, // SET_ENTITY_COORDS_NO_OFFSET
    Native { rva: 0x4500a90, hash: 0x6bb683fc651cce47 }, // GET_PLAYER_CHARACTER_HASH
    Native { rva: 0x4a908c0, hash: 0xc729e2b501205689 }, // SET_PARKED_VEH_DENSITY
    Native { rva: 0x3c0aa40, hash: 0xae9f3c41a9c67419 }, // GET_ENTITY_UPRIGHT_VALUE
    Native { rva: 0x4a92e90, hash: 0xe02f15f695c3db46 }, // SET_VEHICLE_DOOR_SHUT
    Native { rva: 0x4a8c300, hash: 0x20040cd6e8318d64 }, // OVERRIDE_NITROUS_CAPACITY
    // Wave 17 verified safe weapon carry/ammo/removal natives (0 GetActiveThread hits to depth 6):
    Native { rva: 0x4a892b0, hash: 0x2bd74aad0d65e791 }, // IS_PED_CARRYING_WEAPON
    Native { rva: 0x4a82950, hash: 0x465fe2abc5781bb4 }, // GET_CURRENT_PED_WEAPON
    Native { rva: 0x4a84fb0, hash: 0xcd94608b80152c74 }, // GET_PED_AMMO_TYPE_FROM_WEAPON
    Native { rva: 0x4a842e0, hash: 0x85df36cc23e9edd3 }, // GET_MAX_AMMO
    Native { rva: 0x4a90910, hash: 0xee189281a02e1e0f }, // SET_PED_AMMO_BY_TYPE
    Native { rva: 0x4a8c060, hash: 0xea2bb98924c11e6c }, // _REMOVE_PED_WEAPONS_OF_TYPE
    // Wave 29 verified safe inventory-tree & GUID weapon natives (CFG audited: 0 GetActiveThread!):
    Native { rva: 0x4a8ebe0, hash: 0xc2a86dc7ed046a01 }, // SET_CURRENT_PED_WEAPON_BY_GUID
    Native { rva: 0x4a8d3d0, hash: 0x6e7eeb7aae3c48ea }, // _REMOVE_WEAPON_FROM_PED_BY_GUID
    Native { rva: 0x3e8a200, hash: 0xe7a37576779202c1 }, // INVENTORY_GET_GUID_FROM_ITEMID
    Native { rva: 0x3e8a4b0, hash: 0x3b546f7668ff1710 }, // INVENTORY_GET_INVENTORY_ITEM
    Native { rva: 0x3e8a3f0, hash: 0xd4c7c4bb3265b7a0 }, // _INVENTORY_GET_INVENTORY_ITEM_CHILD
];

/// Writable `.data` byte `g_clockPausedByScript` in retail build `1.0.2.1` (`+0x92E_0031`).
const CLOCK_PAUSED_RVA: usize = 0x92E_0031;
pub(crate) const CLOCK_PAUSED_CODE: [(usize, &str); 2] = [
    (0x301_3890, "8A 05 9B C7 2C 06 0A 05 C4 0C FF 04 24 01 C3"),
    (0x299_74E0, "88 15 4B 8B 94 06"),
];

fn set_clock_paused_flag(paused: bool) -> bool {
    if !CLOCK_PAUSED_CODE.iter().all(|&(rva, code)| direct::code_at(rva, code)) {
        return false;
    }
    let base = direct::base();
    if base == 0 {
        return false;
    }
    // SAFETY: byte-verified `1.0.2.1` writable `.data` byte `g_clockPausedByScript` (`+0x92E_0031`),
    // written on the title's script thread.
    unsafe { ((base + CLOCK_PAUSED_RVA) as *mut u8).write_volatile(u8::from(paused)) };
    true
}

static EXT_VALID: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
static EXT_CHECKED: AtomicBool = AtomicBool::new(false);

pub(super) fn install() {
    ensure_checked();
}

fn ensure_checked() {
    if EXT_CHECKED.swap(true, AcqRel) {
        return;
    }
    let mut masks = [0u64; 2];
    for (i, n) in EXT_TABLE.iter().enumerate() {
        if scripthook::check(std::slice::from_ref(n)) {
            masks[i / 64] |= 1u64 << (i % 64);
        }
    }
    EXT_VALID[0].store(masks[0], Release);
    EXT_VALID[1].store(masks[1], Release);
    let verified = masks[0].count_ones() + masks[1].count_ones();
    tracing::info!(verified, total = EXT_COUNT, "trainer::ext: 1.0.2.1 natives verified");
}

fn has(n: ExtN) -> bool {
    let idx = n as usize;
    (EXT_VALID[idx / 64].load(Acquire) >> (idx % 64)) & 1 != 0
}

fn ext_call(n: ExtN, args: &[u64]) -> Option<[u64; 4]> {
    has(n).then(|| {
        // SAFETY: on the title's script thread with native verified by `scripthook::check`.
        unsafe { scripthook::call(EXT_TABLE[n as usize], args) }
    })
}

pub(super) fn ext_ent(n: ExtN, e: [u64; 2], rest: &[u64]) -> Option<[u64; 4]> {
    let mut args = Vec::with_capacity(2 + rest.len());
    args.extend_from_slice(&e);
    args.extend_from_slice(rest);
    ext_call(n, &args)
}

pub(super) fn ext_yes(n: ExtN, e: [u64; 2], rest: &[u64]) -> bool {
    truthy(ext_ent(n, e, rest))
}

// --- Verified 1.0.2.1 LS Customs Mod Slot & Part Hashes (`Kerosene/data/vehicle_parts.txt`) ---
pub const SLOT_PRIMARY_PAINT: u32 = 0xFDB5_08CB;
pub const SLOT_SECONDARY_PAINT: u32 = 0x9685_3611;
pub const SLOT_WINDOW_TINT: u32 = 0x7513_9CD6;
pub const SLOT_BODY_ARMOUR: u32 = 0x7669_4229;
pub const SLOT_TYRE_ARMOUR: u32 = 0xC496_B855;
pub const SLOT_WINDOWS: u32 = 0xBF7D_CC43;
pub const SLOT_BOOST: u32 = 0xCF23_7743;
pub const SLOT_ENGINE: u32 = 0x1324_C9DA;

pub const PART_ARMOUR_MAX: u32 = 0x06F8_B9A9;
pub const PART_BULLETPROOF_TYRES: u32 = 0x814A_5969;
pub const PART_BULLETPROOF_GLASS: u32 = 0xB8F2_3806;
pub const PART_NITROUS_BASIC: u32 = 0x587B_20F4;
pub const PART_ENGINE_STAGE4: u32 = 0x05F7_B77F;
pub const PART_TURBO_UPGRADE: u32 = 0x03B0_DBD7;

/// Curated verified `1.0.2.1` paint item presets `(label, item_hash)`.
pub const PAINT_PRESETS: &[(&str, u32)] = &[
    ("Stock", 0),
    ("Crimson Red", 0x6959_3638),
    ("Solar Gold (24K)", 0x0A64_B598),
    ("Brushed 22K Gold", 0x1942_E8B0),
    ("Midnight Black", 0x353C_6CCE),
    ("Deep Midnight", 0x63BD_5AAD),
    ("Ruby Crimson", 0xD9DA_C9AA),
    ("Neon Custom", 0x0A01_7FFD),
];

/// Verified `1.0.2.1` window tint presets `(label, item_hash)`.
pub const TINT_PRESETS: &[(&str, u32)] = &[
    ("Stock", 0),
    ("Light Smoke", 0x65F5_E3D7),
    ("Dark Smoke", 0x1B1B_682D),
    ("Limo Black", 0xCA30_C7B9),
];

/// Curated verified `1.0.2.1` Emote / Scenario hashes (`Kerosene/src/animations_data.inc`).
pub const EMOTE_PRESETS: &[(&str, u32)] = &[
    ("Arms Crossed (Cool)", 0x03F4_C5C7),
    ("Arms Crossed (Gang Vibe)", 0x209C_E39D),
    ("Cheer / Celebrate", 0x739E_C644),
    ("Check Map", 0xE7FE_060B),
    ("Drink Protein Shake", 0x9D69_6A5A),
    ("Eat Sandwich", 0xA399_EA23),
    ("Fishing", 0x9BD4_50A8),
    ("Guard Rifle Stance", 0x8FB2_74F4),
    ("Police Guard Stance", 0x7973_21EB),
    ("Read Magazine", 0x4525_2D74),
    ("Write Notebook", 0x3460_9DAC),
    ("Bar Stool Chill", 0x6AA8_ED08),
];

// --- Live Settings & Atomics ---

/// Allowed slow-motion time scales (index 0 = 1.0 stock).
pub const TIME_SCALES: &[f32] = &[1.0, 0.75, 0.50, 0.25, 0.10];
/// Allowed Super Run multipliers (`1.0` = off).
pub const RUN_MULTS: &[f32] = &[1.0, 1.25, 1.5, 2.0, 2.5, 3.0];
/// Allowed Super Jump target heights in meters (`0.0` = off; dramatic GTA V-class heights!).
pub const JUMP_HEIGHTS: &[f32] = &[0.0, 4.0, 8.0, 15.0, 25.0, 40.0];
/// Allowed gravity presets `(label, level_int)`.
pub const GRAVITY_PRESETS: &[(&str, u8)] = &[("Normal", 0), ("Moon", 1), ("Very Low", 2), ("Zero-G", 3)];
/// Allowed traffic & ped density multipliers (`1.0` = stock).
pub const DENSITY_STEPS: &[f32] = &[0.0, 0.25, 0.50, 1.0, 1.50, 2.0];

static SUPER_RUN: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static SUPER_JUMP_HEIGHT: AtomicU32 = AtomicU32::new(0.0f32.to_bits());
static SUPER_JUMP_FORWARD: AtomicBool = AtomicBool::new(false);
static EXPLOSIVE_LANDING: AtomicBool = AtomicBool::new(false);
static NO_RELOAD: AtomicBool = AtomicBool::new(false);
static WEAPONS_ANYWHERE: AtomicBool = AtomicBool::new(true);
static EXPLOSIVE_MELEE: AtomicBool = AtomicBool::new(false);
static FREEZE_CLOCK: AtomicBool = AtomicBool::new(false);
static TIME_SCALE: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static GRAVITY_LEVEL: AtomicU8 = AtomicU8::new(0);
static TRAFFIC_DENSITY: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static PED_DENSITY: AtomicU32 = AtomicU32::new(1.0f32.to_bits());
static WARP_IN_SPAWN: AtomicBool = AtomicBool::new(true);
static DRIVE_ON_WATER: AtomicBool = AtomicBool::new(false);
static RAINBOW_PAINT: AtomicBool = AtomicBool::new(false);
static COP_RADAR: AtomicBool = AtomicBool::new(false);
static TELEMETRY_WANTED: AtomicBool = AtomicBool::new(false);

/// Pending one-shot commands queued from the UI thread to the script thread.
static ASK_FULL_ARMOR: AtomicBool = AtomicBool::new(false);
static ASK_CLEAR_AREA: AtomicU32 = AtomicU32::new(0);
static ASK_WANTED_SET: AtomicU8 = AtomicU8::new(u8::MAX);
static ASK_CLOCK_HM: AtomicU32 = AtomicU32::new(u32::MAX);
static ASK_UNDO_TP: AtomicBool = AtomicBool::new(false);
static ASK_REMOVE_ALL_WEAPONS: AtomicBool = AtomicBool::new(false);
static ASK_CLEAR_CARRIED_SLOTS: AtomicBool = AtomicBool::new(false);
static ASK_VEH_MAX_UPGRADE: AtomicBool = AtomicBool::new(false);
static ASK_VEH_PAINT_PRIMARY: AtomicU32 = AtomicU32::new(u32::MAX);
static ASK_VEH_TINT: AtomicU32 = AtomicU32::new(u32::MAX);
static ASK_VEH_ROCKET_BOOST: AtomicBool = AtomicBool::new(false);
static ASK_VEH_JUMP: AtomicBool = AtomicBool::new(false);
static ASK_VEH_DOOR_CMD: AtomicU8 = AtomicU8::new(0); // 1=open all, 2=shut all, 3=hood, 4=trunk
static ASK_GARAGE_SAVE: AtomicBool = AtomicBool::new(false);
static ASK_GARAGE_SUMMON: AtomicU8 = AtomicU8::new(u8::MAX);
static ASK_GARAGE_TP_INTO: AtomicBool = AtomicBool::new(false);
static ASK_EMOTE_HASH: AtomicU32 = AtomicU32::new(0);
static ASK_EMOTE_STOP: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WeaponJobStage {
    /// Submit `direct::give_weapon_step(id)` (`Fit::Keep` -> `Fit::SwapRemove` -> locker ghost clear).
    Give,
    /// Wait up to `wait_frames` ticks for GTA VI's async inventory transaction to land in carried slots.
    WaitCommit,
    /// Fill reserve ammo to max (`AMMO_ADD` + `SET_PED_AMMO_BY_TYPE`) and equip if requested.
    Finish,
    /// Confirm `SET_CURRENT_PED_WEAPON` took effect (up to 4 ticks).
    VerifyEquip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WeaponJob {
    id: u32,
    equip: bool,
    delay_frames: u8,
    retries_left: u8,
    wait_frames: u8,
    stage: WeaponJobStage,
}

impl WeaponJob {
    fn give(id: u32, equip: bool, delay_frames: u8) -> Self {
        Self { id, equip, delay_frames, retries_left: 4, wait_frames: 0, stage: WeaponJobStage::Give }
    }

    fn post_commit(id: u32, equip: bool) -> Self {
        Self { id, equip, delay_frames: 1, retries_left: 2, wait_frames: 20, stage: WeaponJobStage::WaitCommit }
    }
}

static PENDING_TP: Mutex<Option<(f32, f32, Option<f32>)>> = Mutex::new(None);
static WEAPON_JOBS: Mutex<VecDeque<WeaponJob>> = Mutex::new(VecDeque::new());
static LOCKER_PURGE_QUEUE: Mutex<VecDeque<u32>> = Mutex::new(VecDeque::new());
const UNDO_CAP: usize = 10;
static UNDO_STACK: Mutex<Vec<[f32; 3]>> = Mutex::new(Vec::new());

/// Live Cop Proximity Radar readout for the F4 footer (zero `scrThread` blip hazard!).
#[derive(Clone, Copy, Debug, Default)]
pub struct CopRadar {
    pub count: u32,
    pub nearest_m: f32,
    pub bearing: &'static str,
}

/// Live snapshot of player world state for the F4 Solstice Native Trainer footer.
#[derive(Clone, Copy, Debug, Default)]
pub struct Telemetry {
    pub valid: bool,
    pub coords: [f32; 3],
    pub heading_deg: f32,
    pub speed_kmh: f32,
    pub in_vehicle: bool,
    pub wanted: u8,
    pub hour: u8,
    pub minute: u8,
    pub armor: f32,
    pub max_armor: f32,
    pub cops: CopRadar,
}

static TELEMETRY: Mutex<Telemetry> = Mutex::new(Telemetry {
    valid: false,
    coords: [0.0; 3],
    heading_deg: 0.0,
    speed_kmh: 0.0,
    in_vehicle: false,
    wanted: 0,
    hour: 12,
    minute: 0,
    armor: 0.0,
    max_armor: 0.0,
    cops: CopRadar { count: 0, nearest_m: 0.0, bearing: "" },
});

// --- Public Control API ---

pub fn set_super_run(mult: f32) {
    let clamped = if mult.is_finite() { mult.clamp(1.0, 3.0) } else { 1.0 };
    SUPER_RUN.store(clamped.to_bits(), Release);
}

pub fn super_run() -> f32 {
    f32::from_bits(SUPER_RUN.load(Acquire))
}

pub fn set_super_jump_height(meters: f32) {
    let clamped = if meters.is_finite() { meters.clamp(0.0, 50.0) } else { 0.0 };
    SUPER_JUMP_HEIGHT.store(clamped.to_bits(), Release);
}

pub fn super_jump_height() -> f32 {
    f32::from_bits(SUPER_JUMP_HEIGHT.load(Acquire))
}

pub fn set_super_jump_forward(on: bool) {
    SUPER_JUMP_FORWARD.store(on, Release);
}

pub fn super_jump_forward() -> bool {
    SUPER_JUMP_FORWARD.load(Acquire)
}

pub fn set_explosive_landing(on: bool) {
    EXPLOSIVE_LANDING.store(on, Release);
}

pub fn explosive_landing() -> bool {
    EXPLOSIVE_LANDING.load(Acquire)
}

pub fn set_no_reload(on: bool) {
    NO_RELOAD.store(on, Release);
}

pub fn no_reload() -> bool {
    NO_RELOAD.load(Acquire)
}

pub fn set_weapons_anywhere(on: bool) {
    WEAPONS_ANYWHERE.store(on, Release);
}

pub fn weapons_anywhere() -> bool {
    WEAPONS_ANYWHERE.load(Acquire)
}

pub fn set_explosive_melee(on: bool) {
    EXPLOSIVE_MELEE.store(on, Release);
}

pub fn explosive_melee() -> bool {
    EXPLOSIVE_MELEE.load(Acquire)
}

pub fn set_freeze_clock(on: bool) {
    FREEZE_CLOCK.store(on, Release);
}

pub fn freeze_clock() -> bool {
    FREEZE_CLOCK.load(Acquire)
}

pub fn set_time_scale(scale: f32) {
    let clamped = if scale.is_finite() { scale.clamp(0.10, 1.0) } else { 1.0 };
    TIME_SCALE.store(clamped.to_bits(), Release);
}

pub fn time_scale() -> f32 {
    f32::from_bits(TIME_SCALE.load(Acquire))
}

pub fn set_gravity_level(lvl: u8) {
    GRAVITY_LEVEL.store(lvl.min(3), Release);
}

pub fn gravity_level() -> u8 {
    GRAVITY_LEVEL.load(Acquire)
}

pub fn set_traffic_density(mult: f32) {
    let clamped = if mult.is_finite() { mult.clamp(0.0, 2.0) } else { 1.0 };
    TRAFFIC_DENSITY.store(clamped.to_bits(), Release);
}

pub fn traffic_density() -> f32 {
    f32::from_bits(TRAFFIC_DENSITY.load(Acquire))
}

pub fn set_ped_density(mult: f32) {
    let clamped = if mult.is_finite() { mult.clamp(0.0, 2.0) } else { 1.0 };
    PED_DENSITY.store(clamped.to_bits(), Release);
}

pub fn ped_density() -> f32 {
    f32::from_bits(PED_DENSITY.load(Acquire))
}

pub fn set_warp_in_spawn(on: bool) {
    WARP_IN_SPAWN.store(on, Release);
}

pub fn warp_in_spawn() -> bool {
    WARP_IN_SPAWN.load(Acquire)
}

pub fn set_drive_on_water(on: bool) {
    DRIVE_ON_WATER.store(on, Release);
}

pub fn drive_on_water() -> bool {
    DRIVE_ON_WATER.load(Acquire)
}

pub fn set_rainbow_paint(on: bool) {
    RAINBOW_PAINT.store(on, Release);
}

pub fn rainbow_paint() -> bool {
    RAINBOW_PAINT.load(Acquire)
}

pub fn set_cop_radar(on: bool) {
    COP_RADAR.store(on, Release);
}

pub fn cop_radar() -> bool {
    COP_RADAR.load(Acquire)
}

pub fn set_telemetry_wanted(on: bool) {
    TELEMETRY_WANTED.store(on, Release);
}

pub fn telemetry() -> Telemetry {
    *TELEMETRY.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn request_full_armor() {
    ASK_FULL_ARMOR.store(true, Release);
}

pub fn request_clear_area(radius_m: f32) {
    let r = if radius_m.is_finite() && radius_m > 0.0 { radius_m.clamp(10.0, 500.0) } else { 80.0 };
    ASK_CLEAR_AREA.store(r.to_bits(), Release);
}

pub fn request_wanted_level(level: u8) {
    ASK_WANTED_SET.store(level.min(5), Release);
}

pub fn request_clock_time(hour: u8, minute: u8) {
    let packed = (u32::from(hour % 24) << 8) | u32::from(minute % 60);
    ASK_CLOCK_HM.store(packed, Release);
}

/// Queues a single weapon to be reliably given (`Fit::Keep` first -> zero-drop `Fit::SwapRemove`
/// if full -> self-healing locker ghost purge), topped up to max ammo, and equipped in hand!
pub fn request_give_and_equip_weapon(id: u32) {
    if id == 0 {
        return;
    }
    let mut q = WEAPON_JOBS.lock().unwrap_or_else(PoisonError::into_inner);
    q.retain(|j| j.id != id);
    q.push_back(WeaponJob::give(id, true, 0));
}

/// Called by `direct::give_weapon` (F1 Trainer / `LOADOUTS`) after a weapon add transaction was
/// submitted so reserve ammo is reliably filled once the async transaction commits.
pub(super) fn notify_weapon_given(id: u32, equip: bool) {
    if id == 0 {
        return;
    }
    let mut q = WEAPON_JOBS.lock().unwrap_or_else(PoisonError::into_inner);
    if !q.iter().any(|j| j.id == id) {
        q.push_back(WeaponJob::post_commit(id, equip));
    }
}

/// Called by `direct::give_weapon` when a blocking uncarried locker/ghost record was purged or
/// needs an automatic async inventory-tree heal + retry (`delay_frames = 0` runs on the same tick).
pub(super) fn queue_weapon_retry(id: u32, equip: bool, delay_frames: u8) {
    if id == 0 {
        return;
    }
    let mut q = WEAPON_JOBS.lock().unwrap_or_else(PoisonError::into_inner);
    q.retain(|j| j.id != id);
    q.push_back(WeaponJob::give(id, equip, delay_frames));
}

/// Equips the full curated usable-wheel Combat Arsenal (`weapons::FULL_ARSENAL`: 2 Long Guns,
/// 2 Handguns, 1 Melee, + all 4 Combat Throwables) directly onto the player's body with max ammo!
/// Never wipes carried slots up front (`Fit::Keep` -> `Fit::SwapRemove` -> `Fit::LegacySwap`
/// replaces slots in place without losing existing guns if the game is currently in a weapon-locked state).
pub fn request_give_all_weapons() {
    let mut q = WEAPON_JOBS.lock().unwrap_or_else(PoisonError::into_inner);
    q.clear();
    for (idx, &id) in weapons::FULL_ARSENAL.iter().enumerate() {
        q.push_back(WeaponJob::give(id, idx == 0, 0));
    }
    // Re-equip the primary Long Gun once the full arsenal is in place.
    if let Some(&primary) = weapons::FULL_ARSENAL.first() {
        q.push_back(WeaponJob::post_commit(primary, true));
    }
}

/// Equips a curated tactical loadout (`weapons::LOADOUTS[index]`) into usable carried slots with
/// full ammo and self-healing locker-ghost cleanup (never strips existing weapons before giving).
pub fn request_give_loadout(index: usize) {
    let Some(loadout) = weapons::LOADOUTS.get(index) else { return };
    let mut q = WEAPON_JOBS.lock().unwrap_or_else(PoisonError::into_inner);
    q.clear();
    for &id in loadout.weapons {
        q.push_back(WeaponJob::give(id, false, 0));
    }
    if let Some(&primary) = loadout.weapons.first() {
        q.push_back(WeaponJob::post_commit(primary, true));
    }
}

/// Clears all carried weapons (classes 1/2/3) AND sweeps stuck uncarried locker duplicates cleanly.
pub fn request_remove_all_weapons() {
    WEAPON_JOBS.lock().unwrap_or_else(PoisonError::into_inner).clear();
    ASK_CLEAR_CARRIED_SLOTS.store(false, Release);
    ASK_REMOVE_ALL_WEAPONS.store(true, Release);
    let mut purge = LOCKER_PURGE_QUEUE.lock().unwrap_or_else(PoisonError::into_inner);
    purge.clear();
    for cls in weapons::CLASSES {
        for &(_, id) in cls.weapons {
            purge.push_back(id);
        }
    }
}

pub fn request_veh_max_upgrade() {
    ASK_VEH_MAX_UPGRADE.store(true, Release);
}

pub fn request_veh_paint_primary(item_hash: u32) {
    ASK_VEH_PAINT_PRIMARY.store(item_hash, Release);
}

pub fn request_veh_tint(item_hash: u32) {
    ASK_VEH_TINT.store(item_hash, Release);
}

pub fn request_veh_rocket_boost() {
    ASK_VEH_ROCKET_BOOST.store(true, Release);
}

pub fn request_veh_jump() {
    ASK_VEH_JUMP.store(true, Release);
}

pub fn request_veh_door_cmd(cmd: u8) {
    ASK_VEH_DOOR_CMD.store(cmd, Release);
}

pub fn request_garage_save() {
    ASK_GARAGE_SAVE.store(true, Release);
}

pub fn request_garage_summon(index: usize) {
    if index < garage::MAX_SLOTS {
        ASK_GARAGE_SUMMON.store(index as u8, Release);
    }
}

pub fn request_garage_tp_into() {
    ASK_GARAGE_TP_INTO.store(true, Release);
}

pub fn request_emote(scenario_hash: u32) {
    ASK_EMOTE_HASH.store(scenario_hash, Release);
}

pub fn request_emote_stop() {
    ASK_EMOTE_STOP.store(true, Release);
}

pub fn request_teleport(x: f32, y: f32, z: Option<f32>) {
    if !(x.is_finite() && y.is_finite() && z.is_none_or(f32::is_finite)) {
        return;
    }
    *PENDING_TP.lock().unwrap_or_else(PoisonError::into_inner) = Some((x, y, z));
}

pub fn request_undo_teleport() {
    ASK_UNDO_TP.store(true, Release);
}

pub fn push_undo(pos: [f32; 3]) {
    if !pos.iter().all(|v| v.is_finite()) {
        return;
    }
    let mut stack = UNDO_STACK.lock().unwrap_or_else(PoisonError::into_inner);
    if stack.last().is_some_and(|p| (p[0] - pos[0]).hypot(p[1] - pos[1]) < 1.0 && (p[2] - pos[2]).abs() < 1.0) {
        return;
    }
    stack.push(pos);
    if stack.len() > UNDO_CAP {
        let excess = stack.len() - UNDO_CAP;
        stack.drain(0..excess);
    }
}

pub fn undo_depth() -> usize {
    UNDO_STACK.lock().unwrap_or_else(PoisonError::into_inner).len()
}

/// Clean Quit to Desktop (`NativeQuit` style) — flushes trainer state and exits cleanly.
pub fn quit_to_desktop() {
    tracing::info!("Solstice VI Native Trainer: clean quit to desktop requested");
    std::process::exit(0);
}

/// Resets all Solstice VI extension toggles back to stock defaults.
pub fn reset_all_toggles() {
    set_super_run(1.0);
    set_super_jump_height(0.0);
    set_super_jump_forward(false);
    set_explosive_landing(false);
    set_no_reload(false);
    set_explosive_melee(false);
    set_freeze_clock(false);
    set_time_scale(1.0);
    set_gravity_level(0);
    set_traffic_density(1.0);
    set_ped_density(1.0);
    set_drive_on_water(false);
    super::kinetic::reset_all_toggles();
    set_rainbow_paint(false);
    set_cop_radar(false);
    profile::reset_locks();
}

/// Hook called by `direct::frame` right after a spawned vehicle is placed on the road.
pub(super) fn on_vehicle_spawned(v: [u64; 2]) {
    if let Some(saved) = garage::take_pending_mods() {
        garage::set_active_handle(Some(v));
        apply_garage_mods(v, &saved);
    }
}

fn fit_mod_slot(v: [u64; 2], slot: u32, item: u32) {
    if item == 0 {
        return;
    }
    let cur = ext_ent(ExtN::GetVehicleModSlotItem, v, &[u64::from(slot)]).map_or(0, |r| r[0] as u32);
    if cur == item {
        return;
    }
    if cur != 0 && cur != slot {
        ext_ent(ExtN::RemoveVehicleCustomItem, v, &[u64::from(cur)]);
    }
    ext_ent(ExtN::AddVehicleCustomItem3, v, &[u64::from(item), 0]);
}

/// Applies verified `1.0.2.1` Benny's / LS Customs powertrain parts for Kinetic Engine Boost tiers.
pub(super) fn apply_engine_tuner_parts(v: [u64; 2], tier: u8) {
    if tier >= 1 {
        fit_mod_slot(v, SLOT_ENGINE, PART_ENGINE_STAGE4);
    }
    if tier >= 2 {
        ext_ent(ExtN::AddVehicleCustomItem3, v, &[u64::from(PART_TURBO_UPGRADE), 0]);
    }
    if tier >= 3 {
        fit_mod_slot(v, SLOT_BOOST, PART_NITROUS_BASIC);
        ext_ent(ExtN::OverrideNitrousCapacity, v, &[f(if tier >= 4 { 4.0 } else { 2.5 })]);
    }
}

fn apply_garage_mods(v: [u64; 2], car: &garage::GarageCar) {
    fit_mod_slot(v, SLOT_PRIMARY_PAINT, car.primary_paint);
    fit_mod_slot(v, SLOT_SECONDARY_PAINT, car.secondary_paint);
    fit_mod_slot(v, SLOT_WINDOW_TINT, car.tint);
    fit_mod_slot(v, SLOT_BODY_ARMOUR, car.armor);
    fit_mod_slot(v, SLOT_TYRE_ARMOUR, car.tyres);
    fit_mod_slot(v, SLOT_WINDOWS, car.glass);
    fit_mod_slot(v, SLOT_BOOST, car.boost);
}

// --- Pure Physics Helpers (Unit Tested!) ---

/// Pure PI ground-force step for Super Run (Kerosene-verified for GTA VI root motion).
pub(crate) fn compute_run_force(base_speed: f32, current_speed: f32, mult: f32, dt: f32, integ: &mut f32, ramp: &mut f32) -> f32 {
    const PER_UNIT: f32 = 0.8;
    const MAX_FORCE: f32 = 70.0;
    const INTEGRAL: f32 = 2.5;
    const RAMP_TIME: f32 = 0.3;
    if mult <= 1.001 || base_speed <= 0.0 || current_speed < 0.5 * base_speed {
        *integ = 0.0;
        *ramp = 0.0;
        return 0.0;
    }
    let target = base_speed * mult;
    let ff = (target - base_speed) / PER_UNIT;
    *integ = (*integ + INTEGRAL * (target - current_speed) * dt / PER_UNIT).clamp(-ff, MAX_FORCE);
    *ramp = (*ramp + dt / RAMP_TIME).min(1.0);
    ((ff + *integ) * *ramp).clamp(0.0, MAX_FORCE)
}

/// Pure PI world-space force step for Super Jump flight (cancels GTA VI's 3x in-air gravity!).
pub(crate) fn compute_jump_flight_force(
    up_vel: f32,
    flight_t: f32,
    cur_vel: [f32; 3],
    carry: bool,
    target_h: [f32; 2],
    dt: f32,
    integ: &mut [f32; 3],
) -> [f32; 3] {
    const G: f32 = 9.81;
    const SAFE_FALL: f32 = 15.0;
    const PUSH_P: f32 = 0.8;
    const PUSH_I: f32 = 2.0;
    const PUSH_I_GROUND: f32 = 4.0;
    const PUSH_MAX: f32 = 20.0;

    let ex = if carry { target_h[0] - cur_vel[0] } else { 0.0 };
    let ey = if carry { target_h[1] - cur_vel[1] } else { 0.0 };
    let ez = if cur_vel[2] < -SAFE_FALL { 0.0 } else { (up_vel - G * flight_t) - cur_vel[2] };
    integ[0] = if carry { (integ[0] + ex * dt).clamp(-PUSH_MAX, PUSH_MAX) } else { 0.0 };
    integ[1] = if carry { (integ[1] + ey * dt).clamp(-PUSH_MAX, PUSH_MAX) } else { 0.0 };
    integ[2] = (integ[2] + ez * dt).clamp(-PUSH_MAX, PUSH_MAX);
    [
        (PUSH_P * ex + PUSH_I_GROUND * integ[0]).clamp(-PUSH_MAX, PUSH_MAX),
        (PUSH_P * ey + PUSH_I_GROUND * integ[1]).clamp(-PUSH_MAX, PUSH_MAX),
        (PUSH_P * ez + PUSH_I * integ[2]).clamp(-PUSH_MAX, PUSH_MAX),
    ]
}

fn compass_bearing(dx: f32, dy: f32) -> &'static str {
    let angle = dx.atan2(dy).to_degrees().rem_euclid(360.0);
    match ((angle + 22.5) / 45.0) as usize % 8 {
        0 => "N",
        1 => "NE",
        2 => "E",
        3 => "SE",
        4 => "S",
        5 => "SW",
        6 => "W",
        _ => "NW",
    }
}

// --- Per-Frame Runtime State ---

#[derive(Default)]
struct JumpState {
    ped: [u64; 2],
    active: bool,
    lifted: bool,
    in_air: f32,
    landed: f32,
    hx: f32,
    hy: f32,
    dx: f32,
    dy: f32,
    carry: bool,
    blocked: u32,
    last_pos: [f32; 3],
    top_z: f32,
    up: f32,
    flight: f32,
    integ: [f32; 3],
    prev_v: [f32; 3],
    have_prev: bool,
    touched: bool,
    ready_again: bool,
    blasted: bool,
}

#[derive(Default)]
pub(super) struct ExtState {
    last_tick: Option<Instant>,
    last_telemetry: Option<Instant>,
    last_profile: Option<Instant>,
    last_rewind: Option<Instant>,
    last_squad: Option<Instant>,
    last_rainbow: Option<Instant>,
    rainbow_idx: usize,
    last_melee_blast: Option<Instant>,
    // Super Run PI state
    run_ped: [u64; 2],
    run_integ: f32,
    run_ramp: f32,
    run_ground_speed: f32,
    run_since_push: f32,
    // Super Jump full Kerosene PI flight state
    jump: JumpState,
    // Vehicle Jump short top-up state
    vjump_veh: [u64; 2],
    vjump_until: Option<Instant>,
    vjump_want: f32,
    // Restore tracking
    no_reload_was: bool,
    clock_frozen_was: bool,
    frozen_hm: Option<(u64, u64)>,
    time_scale_was: bool,
    gravity_was: u8,
    door_hood_open: bool,
    door_trunk_open: bool,
}

impl ExtState {
    pub(super) fn idle(&self) -> bool {
        !TELEMETRY_WANTED.load(Relaxed)
            && !COP_RADAR.load(Relaxed)
            && !DRIVE_ON_WATER.load(Relaxed)
            && !RAINBOW_PAINT.load(Relaxed)
            && !EXPLOSIVE_MELEE.load(Relaxed)
            && super_run() <= 1.001
            && super_jump_height() <= 0.1
            && !self.jump.active
            && self.vjump_until.is_none()
            && !no_reload()
            && !self.no_reload_was
            && !weapons_anywhere()
            && !freeze_clock()
            && !self.clock_frozen_was
            && time_scale() >= 0.999
            && !self.time_scale_was
            && gravity_level() == 0
            && self.gravity_was == 0
            && (traffic_density() - 1.0).abs() < 0.01
            && (ped_density() - 1.0).abs() < 0.01
            && !ASK_FULL_ARMOR.load(Relaxed)
            && ASK_CLEAR_AREA.load(Relaxed) == 0
            && ASK_WANTED_SET.load(Relaxed) == u8::MAX
            && ASK_CLOCK_HM.load(Relaxed) == u32::MAX
            && !ASK_UNDO_TP.load(Relaxed)
            && !ASK_REMOVE_ALL_WEAPONS.load(Relaxed)
            && !ASK_CLEAR_CARRIED_SLOTS.load(Relaxed)
            && !ASK_VEH_MAX_UPGRADE.load(Relaxed)
            && ASK_VEH_PAINT_PRIMARY.load(Relaxed) == u32::MAX
            && ASK_VEH_TINT.load(Relaxed) == u32::MAX
            && !ASK_VEH_ROCKET_BOOST.load(Relaxed)
            && !ASK_VEH_JUMP.load(Relaxed)
            && ASK_VEH_DOOR_CMD.load(Relaxed) == 0
            && !ASK_GARAGE_SAVE.load(Relaxed)
            && ASK_GARAGE_SUMMON.load(Relaxed) == u8::MAX
            && !ASK_GARAGE_TP_INTO.load(Relaxed)
            && ASK_EMOTE_HASH.load(Relaxed) == 0
            && !ASK_EMOTE_STOP.load(Relaxed)
            && !profile::has_work()
            && !rewind::has_work()
            && !squad::has_work()
            && PENDING_TP.lock().unwrap_or_else(PoisonError::into_inner).is_none()
            && WEAPON_JOBS.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
            && LOCKER_PURGE_QUEUE.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
    }
}

fn jump_protect(ped: [u64; 2], on: bool, on_bits: u128) {
    if on {
        base_ent(BaseN::SetEntityInvincible, ped, &[1]);
        ext_ent(ExtN::SetEntityCanBeDamaged, ped, &[0]);
        base_ent(BaseN::SetPedCanRagdoll, ped, &[0]);
        base_ent(BaseN::SetPedFallDamageScale, ped, &[f(-1.0)]);
    } else {
        let god = (on_bits >> super::idx("invincible")) & 1 == 1;
        if !god {
            base_ent(BaseN::SetEntityInvincible, ped, &[0]);
            ext_ent(ExtN::SetEntityCanBeDamaged, ped, &[1]);
        }
        let no_rag = (on_bits >> super::idx("no_ragdoll")) & 1 == 1;
        if !no_rag {
            base_ent(BaseN::SetPedCanRagdoll, ped, &[1]);
        }
        let no_fall = (on_bits >> super::idx("no_fall_damage")) & 1 == 1;
        if !no_fall {
            base_ent(BaseN::SetPedFallDamageScale, ped, &[f(1.0)]);
        }
    }
}

fn jump_end(j: &mut JumpState, on_bits: u128) {
    if j.active && j.ped != [0, 0] && truthy(base_ent(BaseN::DoesEntityExist, j.ped, &[])) {
        jump_protect(j.ped, false, on_bits);
    }
    j.active = false;
    j.lifted = false;
}

fn jump_start(j: &mut JumpState, ped: [u64; 2], on_bits: u128) {
    j.ped = ped;
    j.active = true;
    j.lifted = false;
    j.in_air = 0.0;
    j.landed = 0.0;
    j.hx = 0.0;
    j.hy = 0.0;
    j.carry = false;
    j.blocked = 0;
    j.touched = false;
    j.ready_again = false;
    j.blasted = false;
    let v0 = ext_ent(ExtN::GetEntitySpeedVector, ped, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
    let h0 = v0[0].hypot(v0[1]);
    let fw = ext_ent(ExtN::GetEntityForwardVector, ped, &[]).map(|r| to_v3(&r)).unwrap_or([0.0, 1.0, 0.0]);
    let hf = fw[0].hypot(fw[1]).max(0.001);
    j.dx = if h0 > 1.0 { v0[0] / h0 } else { fw[0] / hf };
    j.dy = if h0 > 1.0 { v0[1] / h0 } else { fw[1] / hf };
    j.last_pos = base_ent(BaseN::GetEntityCoords, ped, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
    j.top_z = j.last_pos[2];
    jump_protect(ped, true, on_bits);
}

fn nearby_peds(ped: [u64; 2], max: usize) -> Vec<[u64; 2]> {
    let n = max.min(32);
    // RAGE script array header: slot 0 = capacity, followed by `n` 2-word entity handles.
    let mut buf = vec![0u64; 1 + n * 2];
    buf[0] = n as u64;
    ext_ent(ExtN::GetPedNearbyPeds, ped, &[buf.as_mut_ptr() as u64, u64::MAX]);
    let mut out = Vec::new();
    for pair in buf[1..].chunks_exact(2) {
        if pair[0] != 0 {
            let h = [pair[0], pair[1]];
            if h != ped && truthy(base_ent(BaseN::DoesEntityExist, h, &[])) {
                out.push(h);
            }
        }
    }
    out
}

fn is_ped_carrying(ped: [u64; 2], weapon_id: u32) -> bool {
    ext_yes(ExtN::IsPedCarryingWeapon, ped, &[u64::from(weapon_id)])
}

fn current_ped_weapon(ped: [u64; 2]) -> u32 {
    let mut out = [0u64; 2];
    ext_ent(ExtN::GetCurrentPedWeapon, ped, &[out.as_mut_ptr() as u64, 0, 0]);
    out[0] as u32
}

/// Fills reserve ammunition for `weapon_id` using BOTH direct `AMMO_ADD` (`0x2ee4ff0`) and
/// Kerosene/WorldSmith's safe `1.0.2.1` script sequence (`GET_PED_AMMO_TYPE_FROM_WEAPON` -> `GET_MAX_AMMO`
/// -> `SET_PED_AMMO_BY_TYPE` with retail reason `0x4EB1_D11A`) so firearms, launchers, and throwables arrive loaded.
fn fill_ammo_for_weapon(ped: [u64; 2], weapon_id: u32) {
    const AMMO_REASON: u64 = 0x4EB1_D11A;
    let _ = direct::fill_weapon_ammo_direct(weapon_id);
    let ammo_type = ext_ent(ExtN::GetPedAmmoTypeFromWeapon, ped, &[u64::from(weapon_id)]).map_or(0, |r| r[0] as u32);
    if ammo_type == 0 {
        return;
    }
    let mut max_ammo = 0i32;
    ext_ent(ExtN::GetMaxAmmo, ped, &[(&raw mut max_ammo) as u64, u64::from(weapon_id)]);
    let want = if max_ammo > 0 { max_ammo } else { 9999 };
    ext_ent(ExtN::SetPedAmmoByType, ped, &[u64::from(ammo_type), u64::from(want as u32), AMMO_REASON]);
    ext_ent(ExtN::SetPedAmmoByType, ped, &[u64::from(ammo_type), u64::from(want as u32), 0]);
}

/// Clears carried weapon slots across GTA VI's 3 real carry classes (`1` melee/special, `2` handguns,
/// `3` long guns) using the verified 1-argument `REMOVE_ALL_PED_WEAPONS_OF_CATEGORY` (`0x4a8be80`).
fn clear_carried_weapon_slots(ped: [u64; 2]) {
    for carry_class in [1u64, 2, 3] {
        ext_ent(ExtN::RemoveAllPedWeaponsOfCategory, ped, &[carry_class]);
    }
}

/// Retail `1.0.2.1` inventory item record returned by `INVENTORY_GET_INVENTORY_ITEM` (`0x3e8a4b0`) and
/// `_INVENTORY_GET_INVENTORY_ITEM_CHILD` (`0x3e8a3f0`): `+0x00` 16-byte GUID, `+0x10` item hash,
/// `+0x14` 16-byte parent GUID, `+0x24` slot hash, `+0x28` worn/fitted, `+0x38` child count (Kerosene `inv::PartRec`, MIT).
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct InvRec([u8; 128]);

impl InvRec {
    fn zeroed() -> Self {
        Self([0u8; 128])
    }
    fn u32_at(&self, off: usize) -> u32 {
        u32::from_le_bytes(self.0[off..off + 4].try_into().unwrap())
    }
    fn guid(&self) -> [u64; 2] {
        [
            u64::from_le_bytes(self.0[0..8].try_into().unwrap()),
            u64::from_le_bytes(self.0[8..16].try_into().unwrap()),
        ]
    }
    fn parent_guid(&self) -> [u64; 2] {
        [
            u64::from_le_bytes(self.0[0x14..0x1c].try_into().unwrap()),
            u64::from_le_bytes(self.0[0x1c..0x24].try_into().unwrap()),
        ]
    }
    fn item(&self) -> u32 {
        self.u32_at(0x10)
    }
    fn slot(&self) -> u32 {
        self.u32_at(0x24)
    }
    fn kids(&self) -> u32 {
        self.u32_at(0x38).min(512)
    }
}

fn inv_get_item(inv_id: i32, guid: [u64; 2]) -> Option<InvRec> {
    if guid == [0, 0] || !has(ExtN::InventoryGetInventoryItem) {
        return None;
    }
    let g: [u64; 4] = [guid[0], guid[1], 0, 0];
    let mut rec = InvRec::zeroed();
    let ok = truthy(ext_call(
        ExtN::InventoryGetInventoryItem,
        &[u64::from(inv_id as u32), g.as_ptr() as u64, rec.0.as_mut_ptr() as u64, 0],
    ));
    ok.then_some(rec)
}

fn inv_get_child(inv_id: i32, parent: [u64; 2], index: u32) -> Option<InvRec> {
    if parent == [0, 0] || !has(ExtN::InventoryGetInventoryItemChild) {
        return None;
    }
    let g: [u64; 4] = [parent[0], parent[1], 0, 0];
    let mut rec = InvRec::zeroed();
    let ok = truthy(ext_call(
        ExtN::InventoryGetInventoryItemChild,
        &[u64::from(inv_id as u32), g.as_ptr() as u64, u64::from(index), rec.0.as_mut_ptr() as u64],
    ));
    ok.then_some(rec)
}

/// Collects all live Weapon Locker (`0x7A2BBA25`) and character-node container GUIDs in the player's
/// shared story inventory (active character first via `CONTAINER_LOCKER`, then tree walk from root).
fn collect_weapon_containers(inv_id: i32) -> Vec<[u64; 2]> {
    const K_WARDROBE: u32 = 0x350b_cc77;
    const K_WARDROBE_SLOT: u32 = 0x3dab_bfa7;
    const K_WALLET: u32 = 0x7c40_7083;
    const K_WALLET_SLOT: u32 = 0xf824_8dc6;
    const K_CHARACTER_ITEM: u32 = 0x4f31_c2d3;
    const K_WEAPON_LOCKER: u32 = 0x7a2b_ba25;

    let mut containers = Vec::new();
    for tools in [false, true] {
        if let Some(g) = direct::active_container_guid(tools) && !containers.contains(&g) {
            containers.push(g);
        }
    }
    if has(ExtN::InventoryGetGuidFromItemid) && has(ExtN::InventoryGetInventoryItem) && has(ExtN::InventoryGetInventoryItemChild) {
        let zero = [0u64; 4];
        let mut seed = [0u64; 4];
        let found_seed = truthy(ext_call(
            ExtN::InventoryGetGuidFromItemid,
            &[u64::from(inv_id as u32), zero.as_ptr() as u64, u64::from(K_WARDROBE), u64::from(K_WARDROBE_SLOT), seed.as_mut_ptr() as u64],
        )) || truthy(ext_call(
            ExtN::InventoryGetGuidFromItemid,
            &[u64::from(inv_id as u32), zero.as_ptr() as u64, u64::from(K_WALLET), u64::from(K_WALLET_SLOT), seed.as_mut_ptr() as u64],
        ));
        if found_seed {
            let mut cur = [seed[0], seed[1]];
            for _ in 0..16 {
                let Some(r) = inv_get_item(inv_id, cur) else { break };
                let p = r.parent_guid();
                if p == [0, 0] {
                    break;
                }
                cur = p;
            }
            if let Some(root) = inv_get_item(inv_id, cur) {
                for i in 0..root.kids() {
                    let Some(ch) = inv_get_child(inv_id, cur, i) else { continue };
                    if ch.item() != K_CHARACTER_ITEM {
                        continue;
                    }
                    let ch_guid = ch.guid();
                    if ch_guid != [0, 0] && !containers.contains(&ch_guid) {
                        containers.push(ch_guid);
                    }
                    for j in 0..ch.kids() {
                        let Some(k) = inv_get_child(inv_id, ch_guid, j) else { continue };
                        if k.item() == K_WEAPON_LOCKER {
                            let lg = k.guid();
                            if lg != [0, 0] && !containers.contains(&lg) {
                                containers.push(lg);
                            }
                        }
                    }
                }
            }
        }
    }
    containers
}

/// Finds the first inventory GUID for weapon `weapon_id` in the player's locker or character nodes
/// (including one level of nested sub-containers).
fn find_weapon_guid_in_tree(weapon_id: u32) -> Option<([u64; 2], u32, usize)> {
    let inv_id = direct::player_inventory_id()?;
    let active_locker = direct::active_container_guid(false);
    let containers = collect_weapon_containers(inv_id);
    let mut total_locker_items = 0usize;
    let mut matched = None;
    for cg in containers {
        let Some(c) = inv_get_item(inv_id, cg) else { continue };
        let kids = c.kids();
        if c.item() == 0x7a2b_ba25 || active_locker == Some(cg) {
            total_locker_items += kids as usize;
        }
        for i in 0..kids {
            let Some(child) = inv_get_child(inv_id, cg, i) else { continue };
            let g = child.guid();
            if child.item() == weapon_id && matched.is_none() && g != [0, 0] {
                matched = Some((g, child.slot()));
            } else if matched.is_none() && g != [0, 0] && child.kids() > 0 {
                for j in 0..child.kids().min(64) {
                    let Some(grand) = inv_get_child(inv_id, g, j) else { continue };
                    let gg = grand.guid();
                    if grand.item() == weapon_id && gg != [0, 0] {
                        matched = Some((gg, grand.slot()));
                        break;
                    }
                }
            }
        }
    }
    matched.map(|(g, slot)| (g, slot, total_locker_items))
}

/// Walks the real `CInventory` tree (`INVENTORY_*` natives + active locker GUID) to find and remove
/// uncarried ghost/duplicate records of `weapon_id` that `0x1aeeb20` (`filter[3]=2`) misses (Kerosene #338!).
/// Also, if `evict_bloat_if_full` is true and no exact match was found while the locker is bloated
/// (`>= 32` items left over from earlier full-catalog Give-All dumps), evicts up to 4 uncarried non-arsenal
/// locker items so `CAN_ADD_SLOT` (`0x8f7c00`) has room again!
fn purge_locker_records_for_weapon(ped: [u64; 2], weapon_id: u32, evict_bloat_if_full: bool) -> u32 {
    const REMOVE_REASON: u64 = 0x8f86_de4f;
    if is_ped_carrying(ped, weapon_id) {
        return 0;
    }
    let Some(inv_id) = direct::player_inventory_id() else {
        return u32::from(direct::purge_uncarried_locker_record(weapon_id));
    };
    let active_locker = direct::active_container_guid(false);
    let containers = collect_weapon_containers(inv_id);
    let mut removed = 0u32;
    let mut locker_total = 0usize;
    let mut bloat_guids: Vec<([u64; 2], u32)> = Vec::new();

    for cg in containers {
        let Some(c) = inv_get_item(inv_id, cg) else { continue };
        let is_locker = c.item() == 0x7a2b_ba25 || active_locker == Some(cg);
        let kids = c.kids();
        if is_locker {
            locker_total += kids as usize;
        }
        for i in 0..kids {
            let Some(child) = inv_get_child(inv_id, cg, i) else { continue };
            let item = child.item();
            let g = child.guid();
            if g == [0, 0] {
                continue;
            }
            if item == weapon_id {
                let g4: [u64; 4] = [g[0], g[1], 0, 0];
                let mut ok = false;
                if has(ExtN::RemoveWeaponFromPedByGuid) {
                    ext_ent(ExtN::RemoveWeaponFromPedByGuid, ped, &[g4.as_ptr() as u64, REMOVE_REASON]);
                    ok = true;
                }
                if direct::remove_inventory_guid(g) {
                    ok = true;
                }
                if ok {
                    removed += 1;
                    tracing::info!(
                        weapon = format_args!("{weapon_id:#x}"),
                        slot = format_args!("{:#x}", child.slot()),
                        locker_total,
                        "trainer: removed uncarried inventory-tree ghost/locker record by GUID"
                    );
                }
                if removed >= 4 {
                    return removed;
                }
            } else if child.kids() > 0 {
                // Inspect one level of nested sub-containers (e.g. character holster / sub-locker node).
                for j in 0..child.kids().min(64) {
                    let Some(grand) = inv_get_child(inv_id, g, j) else { continue };
                    let gg = grand.guid();
                    if grand.item() == weapon_id && gg != [0, 0] {
                        let g4: [u64; 4] = [gg[0], gg[1], 0, 0];
                        let mut ok = false;
                        if has(ExtN::RemoveWeaponFromPedByGuid) {
                            ext_ent(ExtN::RemoveWeaponFromPedByGuid, ped, &[g4.as_ptr() as u64, REMOVE_REASON]);
                            ok = true;
                        }
                        if direct::remove_inventory_guid(gg) {
                            ok = true;
                        }
                        if ok {
                            removed += 1;
                            tracing::info!(
                                weapon = format_args!("{weapon_id:#x}"),
                                slot = format_args!("{:#x}", grand.slot()),
                                locker_total,
                                "trainer: removed nested uncarried inventory-tree ghost record by GUID"
                            );
                        }
                        if removed >= 4 {
                            return removed;
                        }
                    }
                }
            } else if is_locker
                && evict_bloat_if_full
                && bloat_guids.len() < 4
                && !weapons::FULL_ARSENAL.contains(&item)
                && !is_ped_carrying(ped, item)
            {
                bloat_guids.push((g, item));
            }
        }
    }

    if removed == 0 && evict_bloat_if_full && locker_total >= 32 && !bloat_guids.is_empty() {
        for (g, item) in bloat_guids {
            let g4: [u64; 4] = [g[0], g[1], 0, 0];
            if has(ExtN::RemoveWeaponFromPedByGuid) {
                ext_ent(ExtN::RemoveWeaponFromPedByGuid, ped, &[g4.as_ptr() as u64, REMOVE_REASON]);
            }
            let _ = direct::remove_inventory_guid(g);
            removed += 1;
            tracing::info!(
                evicted = format_args!("{item:#x}"),
                for_weapon = format_args!("{weapon_id:#x}"),
                locker_total,
                "trainer: evicted uncarried bloated locker weapon to free slot capacity"
            );
        }
    }
    if removed == 0 && direct::purge_uncarried_locker_record(weapon_id) {
        removed = 1;
    }
    removed
}

/// Maps weapon `id` to GTA VI's carry class (`3` long gun, `2` handgun, `1` melee, `0` unlimited/throwable)
/// for Kerosene-style zero-drop `_REMOVE_PED_WEAPONS_OF_TYPE(ped, class)` slot freeing.
fn carry_class_for_weapon(id: u32) -> u64 {
    for cls in weapons::CLASSES {
        if cls.weapons.iter().any(|&(_, w)| w == id) {
            return match cls.key {
                "handguns" => 2,
                "melee" => 1,
                "throwables" | "tools" => 0,
                _ => 3,
            };
        }
    }
    3
}

/// Steps the front async weapon-delivery job by one script tick.
fn step_weapon_jobs(ped: [u64; 2]) {
    let mut job = {
        let mut q = WEAPON_JOBS.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(front) = q.pop_front() else { return };
        front
    };

    if job.delay_frames > 0 {
        job.delay_frames -= 1;
        WEAPON_JOBS.lock().unwrap_or_else(PoisonError::into_inner).push_front(job);
        return;
    }

    let requeue = match job.stage {
        WeaponJobStage::Give => {
            let _ = direct::unlock_weapons_anywhere(ped);
            if is_ped_carrying(ped, job.id) {
                job.stage = WeaponJobStage::Finish;
                Some(job)
            } else {
                match direct::give_weapon_step(job.id) {
                    Some(direct::GiveOutcome::AlreadyCarried { .. }) => {
                        job.stage = WeaponJobStage::Finish;
                        Some(job)
                    }
                    Some(direct::GiveOutcome::Given { .. }) => {
                        job.stage = WeaponJobStage::WaitCommit;
                        job.wait_frames = 20;
                        Some(job)
                    }
                    Some(direct::GiveOutcome::LockerCleared { .. }) => {
                        if job.retries_left > 0 {
                            job.retries_left -= 1;
                            job.delay_frames = 6;
                            Some(job)
                        } else {
                            None
                        }
                    }
                    Some(direct::GiveOutcome::Refused) => {
                        if job.retries_left > 0 {
                            job.retries_left -= 1;
                            // Retry 3: purge exact ghost/locker record in the real `INVENTORY_*` tree (Kerosene #338!).
                            // Retry 2: also evict bloated uncarried locker items if locker >= 32!
                            // Retry 1: free 1 carried body slot of this weapon's carry class with zero drop animation!
                            let purged = purge_locker_records_for_weapon(ped, job.id, job.retries_left <= 2);
                            if purged == 0 && job.retries_left <= 1 && has(ExtN::RemovePedWeaponsOfType) {
                                let cls = carry_class_for_weapon(job.id);
                                if cls > 0 {
                                    ext_ent(ExtN::RemovePedWeaponsOfType, ped, &[cls]);
                                    tracing::info!(
                                        weapon = format_args!("{:#x}", job.id),
                                        carry_class = cls,
                                        "trainer: freed 1 carried slot via _REMOVE_PED_WEAPONS_OF_TYPE before retry"
                                    );
                                }
                            }
                            job.delay_frames = 6;
                            Some(job)
                        } else {
                            None
                        }
                    }
                    None => None,
                }
            }
        }
        WeaponJobStage::WaitCommit => {
            if is_ped_carrying(ped, job.id) {
                job.stage = WeaponJobStage::Finish;
                Some(job)
            } else if job.wait_frames > 1 {
                job.wait_frames -= 1;
                Some(job)
            } else if job.retries_left > 0 && purge_locker_records_for_weapon(ped, job.id, true) > 0 {
                job.retries_left -= 1;
                job.delay_frames = 6;
                job.stage = WeaponJobStage::Give;
                Some(job)
            } else {
                job.stage = WeaponJobStage::Finish;
                Some(job)
            }
        }
        WeaponJobStage::Finish => {
            let _ = direct::unlock_weapons_anywhere(ped);
            fill_ammo_for_weapon(ped, job.id);
            if job.equip {
                // WorldSmith / retail 1.0.2.1 args: (ped, weapon, forceInHand=1, attachPoint=0, 0, 0, 4).
                ext_ent(ExtN::SetCurrentPedWeapon, ped, &[u64::from(job.id), 1, 0, 0, 0, 4]);
                job.stage = WeaponJobStage::VerifyEquip;
                job.wait_frames = 6;
                Some(job)
            } else {
                None
            }
        }
        WeaponJobStage::VerifyEquip => {
            if current_ped_weapon(ped) == job.id || job.wait_frames <= 1 {
                None
            } else {
                job.wait_frames -= 1;
                if job.wait_frames == 4 {
                    ext_ent(ExtN::SetCurrentPedWeapon, ped, &[u64::from(job.id), 1, 0, 0, 0, 0]);
                } else if job.wait_frames == 2 && has(ExtN::SetCurrentPedWeaponByGuid) {
                    if let Some((guid, _, _)) = find_weapon_guid_in_tree(job.id) {
                        let g4: [u64; 4] = [guid[0], guid[1], 0, 0];
                        ext_ent(ExtN::SetCurrentPedWeaponByGuid, ped, &[g4.as_ptr() as u64, 1, 0, 0, 0, 0]);
                    }
                }
                Some(job)
            }
        }
    };

    if let Some(next) = requeue {
        WEAPON_JOBS.lock().unwrap_or_else(PoisonError::into_inner).push_front(next);
    }
}

/// Runs all Solstice VI Native Trainer extensions on the title's script thread.
pub(super) fn tick(t: &mut Thread, c: &Ctx, now: Instant, slow: bool, on_bits: u128) {
    ensure_checked();
    let dt = t.ext.last_tick.map_or(1.0 / 60.0, |prev| now.duration_since(prev).as_secs_f32().clamp(0.0, 0.1));
    t.ext.last_tick = Some(now);

    // 1. Full Armor + Full Health + Clean Blood
    if ASK_FULL_ARMOR.swap(false, AcqRel) {
        if let Some(max_hp) = ext_ent(ExtN::GetEntityMaxHealth, c.ped, &[]).map(|r| u64::from(r[0] as u32)).filter(|&m| m > 0) {
            base_ent(BaseN::SetEntityHealth, c.ped, &[max_hp, 0, 0, 1, 1]);
        }
        ext_ent(ExtN::ClearPedBloodDamage, c.ped, &[]);
        ext_ent(ExtN::SetArmourProfile, c.ped, &[u64::from(joaat("standard_player_armour"))]);
        for vital in 0u64..6 {
            let max_v = ext_ent(ExtN::ViGetPedVitalMax, c.ped, &[vital]).map_or(0.0, |r| f32::from_bits(r[0] as u32));
            if max_v.is_finite() && max_v > 0.0 {
                ext_ent(ExtN::ViSetPedVital, c.ped, &[f(max_v), vital]);
            }
        }
    }

    // 2. Direct Wanted Level Set (0..=5)
    let want_stars = ASK_WANTED_SET.swap(u8::MAX, AcqRel);
    if want_stars <= 5 {
        if want_stars == 0 {
            super::clear_wanted(c);
        } else {
            let nw = super::idx("never_wanted");
            if super::is_on(nw) {
                super::set_on(nw, false);
            }
            base_call(BaseN::SetMaxWantedLevel, &[5]);
            base_ent(BaseN::SetWantedLevelForPed, c.ped, &[u64::from(want_stars)]);
        }
    }

    // 3. Instant Clock Time Preset (H:M)
    let hm = ASK_CLOCK_HM.swap(u32::MAX, AcqRel);
    if hm != u32::MAX {
        let h = u64::from((hm >> 8) & 0xff);
        let m = u64::from(hm & 0xff);
        base_call(BaseN::SetClockTime, &[h, m, 0, 0]);
        if t.ext.frozen_hm.is_some() {
            t.ext.frozen_hm = Some((h, m));
        }
    }

    // 4. Freeze Clock (zero-crash direct `g_clockPausedByScript` flag with `SetClockTime` fallback)
    if freeze_clock() {
        let flagged = (!t.ext.clock_frozen_was || slow) && set_clock_paused_flag(true);
        if !flagged && !CLOCK_PAUSED_CODE.iter().all(|&(rva, code)| direct::code_at(rva, code)) {
            let (h, m) = *t.ext.frozen_hm.get_or_insert_with(|| {
                let h = ext_call(ExtN::GetClockHours, &[]).map_or(12, |r| u64::from(r[0] as u32 % 24));
                let m = ext_call(ExtN::GetClockMinutes, &[]).map_or(0, |r| u64::from(r[0] as u32 % 60));
                (h, m)
            });
            base_call(BaseN::SetClockTime, &[h, m, 0, 0]);
        }
        t.ext.clock_frozen_was = true;
    } else if t.ext.clock_frozen_was {
        let _ = set_clock_paused_flag(false);
        t.ext.frozen_hm = None;
        t.ext.clock_frozen_was = false;
    }

    // 5. Slow-Mo (`SET_TIME_SCALE`)
    let ts = time_scale();
    if ts < 0.999 {
        ext_call(ExtN::SetTimeScale, &[f(ts)]);
        t.ext.time_scale_was = true;
    } else if t.ext.time_scale_was {
        ext_call(ExtN::SetTimeScale, &[f(1.0)]);
        t.ext.time_scale_was = false;
    }

    // 6. Gravity Level (`SET_GRAVITY_LEVEL`: 0=Normal, 1=Moon, 2=Very Low, 3=Zero-G)
    let grav = gravity_level();
    if grav != t.ext.gravity_was || (grav != 0 && slow) {
        ext_call(ExtN::SetGravityLevel, &[u64::from(grav)]);
        t.ext.gravity_was = grav;
    }

    // 7. Traffic & Ped Density multipliers (applied per frame when away from 1.0 stock)
    let td = traffic_density();
    if (td - 1.0).abs() >= 0.01 {
        for n in [
            BaseN::SetVehicleDensityMultiplierThisFrame,
            BaseN::SetRandomVehicleDensityMultiplierThisFrame,
            BaseN::SetVehicleDensityMultiplierOnRoadsThisFrame,
        ] {
            base_call(n, &[f(td)]);
        }
        ext_call(ExtN::SetParkedVehicleDensity, &[f(td)]);
    }
    let pd = ped_density();
    if (pd - 1.0).abs() >= 0.01 {
        for n in [
            BaseN::SetPedDensityMultiplierThisFrame,
            BaseN::SetAmbientPedDensityMultiplierThisFrame,
            BaseN::SetScenarioPedDensityMultiplierThisFrame,
        ] {
            base_call(n, &[f(pd)]);
        }
    }

    // 8. Weapons: Weapons Anywhere (Safehouse/Chapter-1 unlock), No Reload, Self-Healing Give/Arsenal/Loadout Pipeline
    if slow && weapons_anywhere() {
        let _ = direct::unlock_weapons_anywhere(c.ped);
    }
    if no_reload() {
        if !t.ext.no_reload_was || slow {
            ext_ent(ExtN::SetPedInfiniteAmmoClip, c.ped, &[1]);
        }
        t.ext.no_reload_was = true;
    } else if t.ext.no_reload_was {
        ext_ent(ExtN::SetPedInfiniteAmmoClip, c.ped, &[0]);
        t.ext.no_reload_was = false;
    }

    if ASK_REMOVE_ALL_WEAPONS.swap(false, AcqRel) {
        clear_carried_weapon_slots(c.ped);
    }
    if ASK_CLEAR_CARRIED_SLOTS.swap(false, AcqRel) {
        clear_carried_weapon_slots(c.ped);
    }

    // Drain any background locker-duplicate purge requested by Remove All Weapons (8/tick).
    for _ in 0..8 {
        let next_purge = LOCKER_PURGE_QUEUE.lock().unwrap_or_else(PoisonError::into_inner).pop_front();
        match next_purge {
            Some(id) => {
                let _ = purge_locker_records_for_weapon(c.ped, id, false);
            }
            None => break,
        }
    }

    // Step the serialized async weapon-delivery pipeline (Keep -> SwapRemove -> Locker Purge -> Ammo -> Equip).
    step_weapon_jobs(c.ped);

    if explosive_melee()
        && ext_yes(ExtN::IsPedInMeleeCombat, c.ped, &[])
        && t.ext.last_melee_blast.is_none_or(|at| now.duration_since(at) >= Duration::from_millis(380))
    {
        t.ext.last_melee_blast = Some(now);
        if let Some(pos) = base_ent(BaseN::GetEntityCoords, c.ped, &[0]).map(|r| to_v3(&r))
            && let Some(fw) = ext_ent(ExtN::GetEntityForwardVector, c.ped, &[]).map(|r| to_v3(&r))
        {
            let hit = v3([pos[0] + fw[0] * 1.8, pos[1] + fw[1] * 1.8, pos[2] + 0.1]);
            base_ent(BaseN::SetEntityInvincible, c.ped, &[1]);
            base_call(BaseN::AddExplosion, &[hit[0], hit[1], 0, f(0.8), 1, 0, f(0.6)]);
            if (on_bits >> super::idx("invincible")) & 1 == 0 {
                base_ent(BaseN::SetEntityInvincible, c.ped, &[0]);
            }
        }
    }

    // 9. One-Shot Clear Area (`CLEAR_AREA(pos, radius, flags)`)
    let clear_bits = ASK_CLEAR_AREA.swap(0, AcqRel);
    if clear_bits != 0 {
        const CLEAR_AREA_FLAGS: u64 = 0x0B5C_0583;
        let radius = f32::from_bits(clear_bits);
        if let Some(pos) = base_ent(BaseN::GetEntityCoords, c.ped, &[0]).map(|r| to_v3(&r)) {
            let p = v3(pos);
            ext_call(ExtN::ClearArea, &[p[0], p[1], f(radius), CLEAR_AREA_FLAGS]);
        }
    }

    // 10. LS Customs, Vehicle Fun & Persistent Personal Garage
    if let Some(v) = c.veh {
        if ASK_VEH_MAX_UPGRADE.swap(false, AcqRel) {
            fit_mod_slot(v, SLOT_ENGINE, PART_ENGINE_STAGE4);
            ext_ent(ExtN::AddVehicleCustomItem3, v, &[u64::from(PART_TURBO_UPGRADE), 0]);
            fit_mod_slot(v, SLOT_BODY_ARMOUR, PART_ARMOUR_MAX);
            fit_mod_slot(v, SLOT_TYRE_ARMOUR, PART_BULLETPROOF_TYRES);
            fit_mod_slot(v, SLOT_WINDOWS, PART_BULLETPROOF_GLASS);
            fit_mod_slot(v, SLOT_BOOST, PART_NITROUS_BASIC);
            ext_ent(ExtN::OverrideNitrousCapacity, v, &[f(2.0)]);
            base_ent(BaseN::SetVehicleTyresCanBurst, v, &[0]);
            base_ent(BaseN::SetVehicleFixed, v, &[]);
        }
        let paint_item = ASK_VEH_PAINT_PRIMARY.swap(u32::MAX, AcqRel);
        if paint_item != u32::MAX && paint_item != 0 {
            fit_mod_slot(v, SLOT_PRIMARY_PAINT, paint_item);
            fit_mod_slot(v, SLOT_SECONDARY_PAINT, paint_item);
        }
        let tint_item = ASK_VEH_TINT.swap(u32::MAX, AcqRel);
        if tint_item != u32::MAX && tint_item != 0 {
            fit_mod_slot(v, SLOT_WINDOW_TINT, tint_item);
        }
        if rainbow_paint() && t.ext.last_rainbow.is_none_or(|at| now.duration_since(at) >= Duration::from_millis(650)) {
            t.ext.last_rainbow = Some(now);
            let count = PAINT_PRESETS.len().saturating_sub(1).max(1);
            t.ext.rainbow_idx = (t.ext.rainbow_idx + 1) % count;
            let (_, hash) = PAINT_PRESETS[1 + t.ext.rainbow_idx];
            fit_mod_slot(v, SLOT_PRIMARY_PAINT, hash);
        }
        if ASK_VEH_ROCKET_BOOST.swap(false, AcqRel) {
            if let Some(fw) = ext_ent(ExtN::GetEntityForwardVector, v, &[]).map(|r| to_v3(&r)) {
                let boost = v3([fw[0] * 38.0, fw[1] * 38.0, 2.2]);
                ext_ent(ExtN::ApplyForceToEntityCenterOfMass, v, &[1, boost[0], boost[1], 0, 0, 1, 0]);
                base_ent(BaseN::SetVehicleForwardSpeed, v, &[f(75.0), 0]);
            }
        }
        if ASK_VEH_JUMP.swap(false, AcqRel) && !ext_yes(ExtN::IsEntityInAir, v, &[]) && !ext_yes(ExtN::IsEntityInWater, v, &[]) {
            let want = (2.0 * 9.81 * 5.0f32).sqrt();
            let imp = v3([0.0, 0.0, want]);
            ext_ent(ExtN::ApplyForceToEntityCenterOfMass, v, &[1, imp[0], imp[1], 0, 0, 1, 0]);
            t.ext.vjump_veh = v;
            t.ext.vjump_want = want;
            t.ext.vjump_until = Some(now + Duration::from_millis(220));
        }
        if let Some(until) = t.ext.vjump_until {
            if now < until && t.ext.vjump_veh == v {
                let vel = ext_ent(ExtN::GetEntitySpeedVector, v, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
                if vel[2] > 0.5 && vel[2] < t.ext.vjump_want * 0.85 {
                    let add = ((t.ext.vjump_want - vel[2]) * 0.25).min(3.0);
                    let imp = v3([0.0, 0.0, add]);
                    ext_ent(ExtN::ApplyForceToEntityCenterOfMass, v, &[1, imp[0], imp[1], 0, 0, 1, 0]);
                }
            } else {
                t.ext.vjump_until = None;
            }
        }
        if drive_on_water() && let Some(pos) = base_ent(BaseN::GetEntityCoords, v, &[0]).map(|r| to_v3(&r)) {
            let at = v3([pos[0], pos[1], pos[2] + 3.0]);
            let mut wh = 0u64;
            if truthy(base_call(BaseN::GetWaterHeight, &[at[0], at[1], &raw mut wh as u64])) {
                let wz = f32::from_bits(wh as u32);
                if wz.is_finite() && pos[2] < wz + 0.35 && pos[2] > wz - 4.0 {
                    let vel = ext_ent(ExtN::GetEntitySpeedVector, v, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
                    let lift = ((wz + 0.45 - pos[2]) * 18.0 - vel[2] * 3.0).clamp(0.0, 22.0);
                    let imp = v3([0.0, 0.0, lift]);
                    ext_ent(ExtN::ApplyForceToEntityCenterOfMass, v, &[1, imp[0], imp[1], 0, 0, 1, 0]);
                }
            }
        }
        let door_cmd = ASK_VEH_DOOR_CMD.swap(0, AcqRel);
        match door_cmd {
            1 => {
                for d in 0u64..6 {
                    base_ent(BaseN::SetVehicleDoorOpen, v, &[d, 0, 0]);
                }
            }
            2 => {
                base_ent(BaseN::SetVehicleDoorsShut, v, &[0]);
                t.ext.door_hood_open = false;
                t.ext.door_trunk_open = false;
            }
            3 => {
                t.ext.door_hood_open = !t.ext.door_hood_open;
                if t.ext.door_hood_open {
                    base_ent(BaseN::SetVehicleDoorOpen, v, &[4, 0, 0]);
                } else {
                    ext_ent(ExtN::SetVehicleDoorShut, v, &[4, 0]);
                }
            }
            4 => {
                t.ext.door_trunk_open = !t.ext.door_trunk_open;
                if t.ext.door_trunk_open {
                    base_ent(BaseN::SetVehicleDoorOpen, v, &[5, 0, 0]);
                } else {
                    ext_ent(ExtN::SetVehicleDoorShut, v, &[5, 0]);
                }
            }
            _ => {}
        }
    } else {
        ASK_VEH_MAX_UPGRADE.store(false, Relaxed);
        ASK_VEH_PAINT_PRIMARY.store(u32::MAX, Relaxed);
        ASK_VEH_TINT.store(u32::MAX, Relaxed);
        ASK_VEH_ROCKET_BOOST.store(false, Relaxed);
        ASK_VEH_JUMP.store(false, Relaxed);
        ASK_VEH_DOOR_CMD.store(0, Relaxed);
        t.ext.vjump_until = None;
    }

    // Persistent Personal Garage: save current vehicle, keep persisted vehicle protected, summon, TP into
    if ASK_GARAGE_SAVE.swap(false, AcqRel) && let Some(v) = c.veh {
        let model_key = base_ent(BaseN::GetEntityModel, v, &[]).map_or(0, |r| r[0]);
        if model_key != 0 {
            let slot_of = |slot: u32| -> u32 {
                let got = ext_ent(ExtN::GetVehicleModSlotItem, v, &[u64::from(slot)]).map_or(0, |r| r[0] as u32);
                if got == slot { 0 } else { got }
            };
            let coords = base_ent(BaseN::GetEntityCoords, v, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
            let heading = ext_ent(ExtN::GetEntityHeading, v, &[]).map_or(0.0, |r| f32::from_bits(r[0] as u32));
            let car = garage::GarageCar {
                name: garage::vehicle_name_for_key(model_key),
                model_key,
                primary_paint: slot_of(SLOT_PRIMARY_PAINT),
                secondary_paint: slot_of(SLOT_SECONDARY_PAINT),
                tint: slot_of(SLOT_WINDOW_TINT),
                armor: slot_of(SLOT_BODY_ARMOUR),
                tyres: slot_of(SLOT_TYRE_ARMOUR),
                glass: slot_of(SLOT_WINDOWS),
                boost: slot_of(SLOT_BOOST),
                coords,
                heading_deg: heading,
            };
            base_ent(BaseN::SetVehicleHasBeenOwnedByPlayer, v, &[1]);
            base_ent(BaseN::SetVehicleIsStolen, v, &[0]);
            base_ent(BaseN::SetVehicleInfluencesWantedLevel, v, &[0]);
            let _ = garage::save_car(car, Some(v));
        }
    }
    if slow && let Some(v) = garage::active_handle() {
        if truthy(base_ent(BaseN::DoesEntityExist, v, &[])) {
            base_ent(BaseN::SetVehicleHasBeenOwnedByPlayer, v, &[1]);
            base_ent(BaseN::SetVehicleIsStolen, v, &[0]);
            base_ent(BaseN::SetVehicleInfluencesWantedLevel, v, &[0]);
        } else {
            garage::set_active_handle(None);
        }
    }
    let summon_idx = ASK_GARAGE_SUMMON.swap(u8::MAX, AcqRel);
    if summon_idx != u8::MAX && let Some(car) = garage::list().get(usize::from(summon_idx)).cloned() {
        garage::set_pending_mods(Some(car.clone()));
        super::spawn_vehicle(car.model_key);
    }
    if ASK_GARAGE_TP_INTO.swap(false, AcqRel)
        && let Some(v) = garage::active_handle()
        && truthy(base_ent(BaseN::DoesEntityExist, v, &[]))
    {
        base_call(BaseN::SetPedIntoVehicle, &[c.ped[0], c.ped[1], v[0], v[1], u64::MAX]);
    }

    // 11. Emotes / Scenarios
    let emote = ASK_EMOTE_HASH.swap(0, AcqRel);
    if emote != 0 && c.veh.is_none() {
        ext_ent(ExtN::ClearPedTasks, c.ped, &[1, 0]);
        ext_ent(ExtN::TaskStartScenarioInPlaceHash, c.ped, &[u64::from(emote), u64::MAX, 1, 0, f(-1.0), 0]);
    }
    if ASK_EMOTE_STOP.swap(false, AcqRel) {
        ext_ent(ExtN::ClearPedTasks, c.ped, &[1, 0]);
    }

    // 12. Criminal Profile / Honor ("No Honor") tick
    let active_char = ext_call(ExtN::GetPlayerCharacterHash, &[]).map(|r| r[0] as u32);
    profile::tick(now, &mut t.ext.last_profile, TELEMETRY_WANTED.load(Relaxed), active_char);

    // 13. Built-In Rewind Time (20 Hz ring capture + instant 3s / 5s / 10s rewind!)
    if let Some(secs) = rewind::take_pending_rewind()
        && let Some(sample) = rewind::pop_back_secs(secs)
    {
        let e = c.carried();
        let pos = v3(sample.coords);
        base_call(BaseN::RequestCollisionAtCoord, &[pos[0], pos[1]]);
        ext_ent(ExtN::SetEntityCoordsNoOffset, e, &[pos[0], pos[1], 0, 0, 1]);
        let rot = v3(sample.rot);
        base_ent(BaseN::SetEntityRotation, e, &[rot[0], rot[1], 2, 1]);
        ext_ent(ExtN::SetEntityHeading, e, &[f(sample.heading)]);
        let vel = v3(sample.vel);
        base_ent(BaseN::SetEntityVelocity, e, &[vel[0], vel[1]]);
        if sample.health > 0 {
            base_ent(BaseN::SetEntityHealth, c.ped, &[u64::from(sample.health), 0, 0, 1, 1]);
        }
    } else if rewind::should_sample(now, &mut t.ext.last_rewind) {
        let e = c.carried();
        if let Some(coords) = base_ent(BaseN::GetEntityCoords, e, &[0]).map(|r| to_v3(&r)) {
            let rot = base_ent(BaseN::GetEntityRotation, e, &[2]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
            let vel = ext_ent(ExtN::GetEntitySpeedVector, e, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
            let heading = ext_ent(ExtN::GetEntityHeading, e, &[]).map_or(rot[2], |r| f32::from_bits(r[0] as u32));
            let health = ext_ent(ExtN::GetEntityHealth, c.ped, &[]).map_or(0, |r| r[0] as u32);
            rewind::push(rewind::Sample { coords, rot, vel, heading, health, in_vehicle: c.veh.is_some() });
        }
    }

    // 14. Bodyguards / Squad watchdog (zero `scrThread` spawn/delete risk!)
    if squad::take_dismiss() {
        for g in squad::clear_members() {
            if truthy(base_ent(BaseN::DoesEntityExist, g, &[])) {
                ext_ent(ExtN::ClearPedTasks, g, &[1, 0]);
                base_ent(BaseN::SetEntityInvincible, g, &[0]);
                ext_ent(ExtN::SetEntityCanBeDamaged, g, &[1]);
                ext_ent(ExtN::SetBlockingOfNonTemporaryEvents, g, &[0]);
            }
        }
    }
    let recruit_n = squad::take_recruit();
    if recruit_n > 0 {
        let group = ext_ent(ExtN::GetPedGroupIndex, c.ped, &[]).map(|r| [r[0], r[1]]);
        let inv = squad::invincible();
        let mut recruited = 0usize;
        for cand in nearby_peds(c.ped, 24) {
            if recruited >= recruit_n || squad::count() >= squad::MAX_GUARDS {
                break;
            }
            if squad::is_member(cand)
                || ext_yes(ExtN::IsPedAPlayer, cand, &[])
                || !ext_yes(ExtN::IsPedHuman, cand, &[])
                || ext_yes(ExtN::IsEntityDead, cand, &[])
            {
                continue;
            }
            if squad::add_member(cand) {
                ext_ent(ExtN::SetPedLawBehaviour, cand, &[0]);
                if let Some(grp) = group && grp != [0, 0] {
                    ext_ent(ExtN::SetPedAsGroupMember, cand, &[grp[0], grp[1]]);
                }
                ext_ent(ExtN::SetBlockingOfNonTemporaryEvents, cand, &[1]);
                ext_ent(ExtN::SetPedKeepTask, cand, &[1]);
                base_ent(BaseN::SetEntityInvincible, cand, &[u64::from(inv)]);
                ext_ent(ExtN::SetEntityCanBeDamaged, cand, &[u64::from(!inv)]);
                recruited += 1;
            }
        }
    }
    if squad::count() > 0 && t.ext.last_squad.is_none_or(|at| now.duration_since(at) >= Duration::from_millis(600)) {
        t.ext.last_squad = Some(now);
        squad::retain_members(|&g| truthy(base_ent(BaseN::DoesEntityExist, g, &[])) && !ext_yes(ExtN::IsEntityDead, g, &[]));
        let inv = squad::invincible();
        let p_pos = base_ent(BaseN::GetEntityCoords, c.ped, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
        for (slot, g) in squad::snapshot_members().into_iter().enumerate() {
            base_ent(BaseN::SetEntityInvincible, g, &[u64::from(inv)]);
            ext_ent(ExtN::SetEntityCanBeDamaged, g, &[u64::from(!inv)]);
            let off = squad::FORMATION[slot % squad::MAX_GUARDS];
            if let Some(gp) = base_ent(BaseN::GetEntityCoords, g, &[0]).map(|r| to_v3(&r)) {
                let dist = (gp[0] - p_pos[0]).hypot(gp[1] - p_pos[1]);
                if dist > 35.0 {
                    let tp = v3([p_pos[0] + off[0], p_pos[1] + off[1], p_pos[2] + 0.5]);
                    ext_ent(ExtN::SetEntityCoordsNoOffset, g, &[tp[0], tp[1], 0, 0, 1]);
                }
            }
            let off_v = v3([off[0], off[1], 0.0]);
            ext_ent(
                ExtN::TaskFollowToOffsetOfEntity,
                g,
                &[c.ped[0], c.ped[1], off_v[0], off_v[1], f(3.0), u64::MAX, f(1.2), 1, 0, 0, 0, 0],
            );
        }
    }

    // 15. Stepped-Height Teleport + Exact Bookmark Teleport + 10-Deep Undo Stack
    if ASK_UNDO_TP.swap(false, AcqRel) {
        let target = UNDO_STACK.lock().unwrap_or_else(PoisonError::into_inner).pop();
        if let Some(to) = target {
            let e = c.carried();
            let req = v3(to);
            base_call(BaseN::RequestCollisionAtCoord, &[req[0], req[1]]);
            put(e, [to[0], to[1], to[2] + 0.35]);
            if c.veh.is_some() {
                base_ent(BaseN::SetVehicleOnGroundProperly, e, &[0, 0, 0]);
            }
        }
    }
    let pending_tp = PENDING_TP.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some((x, y, z_opt)) = pending_tp {
        let e = c.carried();
        if let Some(home) = base_ent(BaseN::GetEntityCoords, e, &[0]).map(|r| to_v3(&r)) {
            push_undo(home);
        }
        match z_opt {
            Some(z) => {
                let req = v3([x, y, z]);
                base_call(BaseN::RequestCollisionAtCoord, &[req[0], req[1]]);
                put(e, [x, y, z + 0.35]);
                if c.veh.is_some() {
                    base_ent(BaseN::SetVehicleOnGroundProperly, e, &[0, 0, 0]);
                }
            }
            None => {
                let _ = start_landing(t, c, x, y);
            }
        }
    }

    // 16. Super Run (PI ground-force controller along velocity vector)
    let run_mult = super_run();
    let noclip_on = (on_bits >> super::idx("noclip")) & 1 == 1;
    let s = &mut t.ext;
    if run_mult > 1.001 && !noclip_on && !s.jump.active {
        if s.run_ped != c.ped {
            s.run_ped = c.ped;
            s.run_integ = 0.0;
            s.run_ramp = 0.0;
            s.run_ground_speed = 0.0;
            s.run_since_push = 99.0;
        }
        s.run_since_push += dt;
        ext_ent(ExtN::SetPedMoveRateOverride, c.ped, &[f(run_mult.min(1.15))]);
        let vel = ext_ent(ExtN::GetEntitySpeedVector, c.ped, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
        let hs = vel[0].hypot(vel[1]);
        let air = ext_yes(ExtN::IsEntityInAir, c.ped, &[])
            || ext_yes(ExtN::IsPedFalling, c.ped, &[])
            || ext_yes(ExtN::IsPedJumping, c.ped, &[]);
        let on_foot = c.veh.is_none() && ext_yes(ExtN::IsPedOnFoot, c.ped, &[]);
        if air || !on_foot {
            s.run_integ = 0.0;
            s.run_ramp = 0.0;
            if air && s.run_since_push < 0.6 && hs > s.run_ground_speed + 0.5 && hs > 0.1 {
                let k = s.run_ground_speed / hs;
                let clamped = v3([vel[0] * k, vel[1] * k, vel[2]]);
                base_ent(BaseN::SetEntityVelocity, c.ped, &[clamped[0], clamped[1]]);
            }
        } else {
            s.run_ground_speed = hs;
            let base_speed = if ext_yes(ExtN::IsPedSprinting, c.ped, &[]) {
                7.0
            } else if ext_yes(ExtN::IsPedRunning, c.ped, &[]) {
                4.5
            } else if ext_yes(ExtN::IsPedWalking, c.ped, &[]) {
                1.6
            } else {
                0.0
            };
            if base_speed > 0.0 && hs >= 0.5 * base_speed {
                s.run_ground_speed = hs.min(base_speed * run_mult);
                let force = compute_run_force(base_speed, hs, run_mult, dt, &mut s.run_integ, &mut s.run_ramp);
                if force > 0.0 && let Some(fw) = ext_ent(ExtN::GetEntityForwardVector, c.ped, &[]).map(|r| to_v3(&r)) {
                    let lx = (vel[0] * fw[1] - vel[1] * fw[0]) / hs;
                    let ly = (vel[0] * fw[0] + vel[1] * fw[1]) / hs;
                    let fvec = v3([lx * force, ly * force, 0.0]);
                    let zero = v3([0.0; 3]);
                    ext_ent(ExtN::ApplyForceToEntity, c.ped, &[1, fvec[0], fvec[1], zero[0], zero[1], 0, 1, 1, 1, 0, 1]);
                    s.run_since_push = 0.0;
                }
            } else {
                s.run_integ = 0.0;
                s.run_ramp = 0.0;
            }
        }
    }

    // 17. Super Jump — Full Kerosene `1.0.2.1` Physics Controller!
    // (0.12 s takeoff velocity + world-space PI APPLY_FORCE_TO_ENTITY defeating GTA VI's 3x air
    // gravity + wall-block guard + high-fall task clear + optional 45° forward leap & Explosive Landing!)
    let jump_h = super_jump_height();
    let j = &mut t.ext.jump;
    if jump_h > 0.5 {
        if j.ped != c.ped {
            jump_end(j, on_bits);
            *j = JumpState { ped: c.ped, ..Default::default() };
        }
        let taken_over = noclip_on || c.veh.is_some() || !ext_yes(ExtN::IsPedOnFoot, c.ped, &[]) || ext_yes(ExtN::IsEntityDead, c.ped, &[]);
        if !j.active {
            if !taken_over
                && ext_yes(ExtN::IsPedJumping, c.ped, &[])
                && !ext_yes(ExtN::IsPedSwimming, c.ped, &[])
                && !ext_yes(ExtN::IsPedClimbing, c.ped, &[])
            {
                jump_start(j, c.ped, on_bits);
            }
        } else if taken_over {
            jump_end(j, on_bits);
        } else {
            let air = ext_yes(ExtN::IsEntityInAir, c.ped, &[]) || ext_yes(ExtN::IsPedFalling, c.ped, &[]);
            base_ent(BaseN::SetPedCanRagdoll, c.ped, &[0]);
            if !j.lifted {
                if !air {
                    if !ext_yes(ExtN::IsPedJumping, c.ped, &[]) {
                        jump_end(j, on_bits);
                    }
                } else {
                    j.in_air += dt;
                    let v = ext_ent(ExtN::GetEntitySpeedVector, c.ped, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
                    let up = (2.0 * 9.81 * jump_h.max(1.0)).sqrt();
                    if super_jump_forward() {
                        j.hx = j.dx * up;
                        j.hy = j.dy * up;
                        let nv = v3([j.hx, j.hy, v[2].max(up)]);
                        base_ent(BaseN::SetEntityVelocity, c.ped, &[nv[0], nv[1]]);
                    } else {
                        if v[2] < up {
                            let nv = v3([v[0], v[1], up]);
                            base_ent(BaseN::SetEntityVelocity, c.ped, &[nv[0], nv[1]]);
                        }
                        if v[0].hypot(v[1]) > j.hx.hypot(j.hy) {
                            j.hx = v[0];
                            j.hy = v[1];
                        }
                    }
                    if j.in_air >= 0.12 {
                        j.lifted = true;
                        j.carry = j.hx.hypot(j.hy) > 0.5;
                        j.up = up;
                        j.flight = 0.0;
                        j.integ = [0.0; 3];
                        j.have_prev = false;
                    }
                }
            } else {
                let at = base_ent(BaseN::GetEntityCoords, c.ped, &[0]).map(|r| to_v3(&r)).unwrap_or(j.last_pos);
                if air && !j.touched {
                    j.landed = 0.0;
                    j.top_z = j.top_z.max(at[2]);
                    let v = ext_ent(ExtN::GetEntitySpeedVector, c.ped, &[0]).map(|r| to_v3(&r)).unwrap_or([0.0; 3]);
                    j.flight += dt;
                    if j.carry {
                        let want = j.hx.hypot(j.hy) * dt;
                        let moved = (at[0] - j.last_pos[0]).hypot(at[1] - j.last_pos[1]);
                        j.blocked = if want > 0.02 && moved < want / 3.0 { j.blocked + 1 } else { 0 };
                        if j.blocked >= 6 {
                            j.carry = false;
                        }
                    }
                    let m = if j.have_prev {
                        [0.5 * (v[0] + j.prev_v[0]), 0.5 * (v[1] + j.prev_v[1]), 0.5 * (v[2] + j.prev_v[2])]
                    } else {
                        v
                    };
                    j.prev_v = v;
                    j.have_prev = true;
                    let force = compute_jump_flight_force(j.up, j.flight, m, j.carry, [j.hx, j.hy], dt, &mut j.integ);
                    let fvec = v3(force);
                    let zero = v3([0.0; 3]);
                    // World-space force (`isDirRel = 0`) defeats GTA VI's 3x in-air gravity!
                    ext_ent(ExtN::ApplyForceToEntity, c.ped, &[1, fvec[0], fvec[1], zero[0], zero[1], 0, 0, 1, 1, 0, 1]);
                    j.last_pos = at;
                } else {
                    j.last_pos = at;
                    if !air {
                        j.touched = true;
                        if !ext_yes(ExtN::IsPedJumping, c.ped, &[]) {
                            j.ready_again = true;
                        } else if j.ready_again {
                            jump_start(j, c.ped, on_bits);
                        }
                        if !j.blasted && j.landed == 0.0 && explosive_landing() && j.top_z - at[2] >= 1.5 {
                            j.blasted = true;
                            let scale = (0.5 + jump_h / 10.0).min(4.0);
                            let feet = v3([at[0], at[1], at[2] - 1.0]);
                            base_call(BaseN::AddExplosion, &[feet[0], feet[1], 0, f(scale), 1, 0, f(1.2)]);
                        }
                        if j.landed == 0.0 && j.top_z - at[2] >= 3.5 {
                            ext_ent(ExtN::ClearPedTasksImmediately, c.ped, &[0, 0]);
                            let zero = v3([0.0; 3]);
                            base_ent(BaseN::SetEntityVelocity, c.ped, &[zero[0], zero[1]]);
                            j.top_z = at[2];
                        }
                        j.landed += dt;
                        if j.landed >= 1.0 {
                            jump_end(j, on_bits);
                        }
                    }
                }
            }
        }
    } else if j.active {
        jump_end(j, on_bits);
    }

    // 18. Live Telemetry + Built-In Cop Proximity Radar (~10 Hz when F4 open or Cop Radar ON)
    let want_tel = TELEMETRY_WANTED.load(Relaxed) || COP_RADAR.load(Relaxed);
    if want_tel && t.ext.last_telemetry.is_none_or(|at| now.duration_since(at) >= Duration::from_millis(100)) {
        t.ext.last_telemetry = Some(now);
        let carrier = c.carried();
        let coords = base_ent(BaseN::GetEntityCoords, carrier, &[0]).map(|r| to_v3(&r));
        let heading_deg = ext_ent(ExtN::GetEntityHeading, carrier, &[])
            .map(|r| f32::from_bits(r[0] as u32).rem_euclid(360.0))
            .unwrap_or(0.0);
        let speed_kmh = ext_ent(ExtN::GetEntitySpeedVector, carrier, &[0])
            .map(|r| {
                let v = to_v3(&r);
                (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt() * 3.6
            })
            .unwrap_or(0.0);
        let wanted = base_ent(BaseN::GetPlayerWantedLevel, c.ped, &[]).map_or(0, |r| (r[0] as u32).min(5) as u8);
        let hour = ext_call(ExtN::GetClockHours, &[]).map_or(12, |r| (r[0] as u32 % 24) as u8);
        let minute = ext_call(ExtN::GetClockMinutes, &[]).map_or(0, |r| (r[0] as u32 % 60) as u8);
        let armor = ext_ent(ExtN::ViGetPedVital, c.ped, &[1]).map_or(0.0, |r| f32::from_bits(r[0] as u32).max(0.0));
        let max_armor = ext_ent(ExtN::ViGetPedVitalMax, c.ped, &[1]).map_or(0.0, |r| f32::from_bits(r[0] as u32).max(0.0));
        let mut cops = CopRadar::default();
        if COP_RADAR.load(Relaxed) && let Some(me) = coords {
            let mut best = f32::MAX;
            for p in nearby_peds(c.ped, 24) {
                if !ext_yes(ExtN::IsEntityDead, p, &[]) && ext_yes(ExtN::IsPedACop, p, &[]) {
                    cops.count += 1;
                    if let Some(cp) = base_ent(BaseN::GetEntityCoords, p, &[0]).map(|r| to_v3(&r)) {
                        let dx = cp[0] - me[0];
                        let dy = cp[1] - me[1];
                        let d = dx.hypot(dy);
                        if d < best {
                            best = d;
                            cops.nearest_m = d;
                            cops.bearing = compass_bearing(dx, dy);
                        }
                    }
                }
            }
        }
        if let Some(coords) = coords {
            *TELEMETRY.lock().unwrap_or_else(PoisonError::into_inner) = Telemetry {
                valid: true,
                coords,
                heading_deg,
                speed_kmh,
                in_vehicle: c.veh.is_some(),
                wanted,
                hour,
                minute,
                armor,
                max_armor,
                cops,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_table_entries_are_distinct_and_exclude_crashing_or_scrthread_natives() {
        assert_eq!(EXT_TABLE.len(), EXT_COUNT);
        assert_eq!(ExtN::InventoryGetInventoryItemChild as usize, EXT_COUNT - 1);
        assert!(EXT_COUNT <= 128, "EXT_VALID holds two u64 bitmasks");
        for (i, a) in EXT_TABLE.iter().enumerate() {
            for b in &EXT_TABLE[i + 1..] {
                assert_ne!(a.rva, b.rva);
                assert_ne!(a.hash, b.hash);
            }
        }
        // Strictly ban known crashing / unguarded scrThread::GetActiveThread() natives!
        const BANNED: &[u64] = &[
            0x29a3_4b68_232d_56cb, // SET_AMMO_IN_CLIP (crashes 1.0.2.1)
            0x6d40_c881_b2e5_a6f3, // PAUSE_CLOCK (NULL scrThread deref @ 0x29974e8)
            0xf7d1_a791_23e6_3d77, // SET_ENTITY_AS_MISSION_ENTITY (NULL scrThread deref @ 0x1852c69)
            0x42e6_5b68_b32c_7387, // DELETE_ENTITY (calls GetActiveThread)
            0xb855_5ab5_0d3c_3625, // REMOVE_BLIP (NULL deref @ 0x5e5331d)
            0x0969_2ffd_aab2_62ac, // BLIP_ADD_FOR_COORDS (calls GetActiveThread)
        ];
        for &bad in BANNED {
            assert!(EXT_TABLE.iter().all(|n| n.hash != bad), "banned native {bad:#x} in EXT_TABLE");
        }
    }

    #[test]
    fn clock_paused_rip_displacements_resolve_to_global_flag() {
        let read_disp = i32::from_le_bytes([0x9B, 0xC7, 0x2C, 0x06]) as isize;
        assert_eq!((0x301_3890usize + 6).wrapping_add_signed(read_disp), CLOCK_PAUSED_RVA);
        let write_disp = i32::from_le_bytes([0x4B, 0x8B, 0x94, 0x06]) as isize;
        assert_eq!((0x299_74E0usize + 6).wrapping_add_signed(write_disp), CLOCK_PAUSED_RVA);
        assert!(!set_clock_paused_flag(true));
    }

    #[test]
    fn pi_run_and_jump_flight_forces_behave_smoothly() {
        let (mut integ, mut ramp) = (0.0f32, 0.0f32);
        assert_eq!(compute_run_force(7.0, 2.0, 2.0, 0.016, &mut integ, &mut ramp), 0.0);
        let f1 = compute_run_force(7.0, 7.0, 2.0, 0.05, &mut integ, &mut ramp);
        let f2 = compute_run_force(7.0, 7.5, 2.0, 0.05, &mut integ, &mut ramp);
        assert!(f1 > 0.0 && f2 > f1 && f2 <= 70.0);

        // Super Jump flight force counteracts GTA VI's extra gravity when cur_vel.z falls behind.
        let mut j_integ = [0.0f32; 3];
        let up = (2.0 * 9.81 * 15.0f32).sqrt();
        let jf = compute_jump_flight_force(up, 0.25, [5.0, 0.0, 4.0], true, [12.0, 0.0], 0.016, &mut j_integ);
        assert!(jf[0] > 0.0 && jf[2] > 0.0 && jf[2] <= 20.0, "jf={jf:?}");
        assert_eq!(compass_bearing(0.0, 10.0), "N");
        assert_eq!(compass_bearing(10.0, 10.0), "NE");
        assert_eq!(compass_bearing(-10.0, 0.0), "W");
    }

    #[test]
    fn undo_stack_caps_at_ten_and_dedups_identical_spots() {
        UNDO_STACK.lock().unwrap_or_else(PoisonError::into_inner).clear();
        for i in 0..15 {
            push_undo([i as f32 * 50.0, 0.0, 10.0]);
        }
        assert_eq!(undo_depth(), UNDO_CAP);
        push_undo([14.0 * 50.0 + 0.2, 0.1, 10.0]);
        assert_eq!(undo_depth(), UNDO_CAP);
        UNDO_STACK.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    #[test]
    fn weapon_job_queues_use_usable_arsenal_and_never_dump_full_catalog_into_locker() {
        WEAPON_JOBS.lock().unwrap_or_else(PoisonError::into_inner).clear();
        LOCKER_PURGE_QUEUE.lock().unwrap_or_else(PoisonError::into_inner).clear();
        ASK_CLEAR_CARRIED_SLOTS.store(false, Release);

        // Single weapon queues one deduped equip job.
        let glr40 = 0x7115_d13au32;
        request_give_and_equip_weapon(glr40);
        request_give_and_equip_weapon(glr40);
        {
            let q = WEAPON_JOBS.lock().unwrap_or_else(PoisonError::into_inner);
            assert_eq!(q.len(), 1);
            assert_eq!(q[0].id, glr40);
            assert!(q[0].equip);
            assert_eq!(q[0].stage, WeaponJobStage::Give);
        }

        // Give All Weapons queues the 9-weapon FULL_ARSENAL + final primary equip without wiping carried slots up front.
        request_give_all_weapons();
        assert!(!ASK_CLEAR_CARRIED_SLOTS.load(Acquire));
        {
            let q = WEAPON_JOBS.lock().unwrap_or_else(PoisonError::into_inner);
            assert_eq!(q.len(), weapons::FULL_ARSENAL.len() + 1);
            assert_eq!(q[0].id, weapons::FULL_ARSENAL[0]);
            assert_eq!(q[0].delay_frames, 0);
            assert!(q.back().unwrap().equip);
        }

        // Remove All cancels pending weapon jobs and queues locker-duplicate cleanup.
        request_remove_all_weapons();
        assert!(WEAPON_JOBS.lock().unwrap_or_else(PoisonError::into_inner).is_empty());
        assert!(!LOCKER_PURGE_QUEUE.lock().unwrap_or_else(PoisonError::into_inner).is_empty());

        // Cleanup shared test statics.
        ASK_REMOVE_ALL_WEAPONS.store(false, Release);
        ASK_CLEAR_CARRIED_SLOTS.store(false, Release);
        LOCKER_PURGE_QUEUE.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    #[test]
    #[ignore = "needs the game's program (HUSTLER_TEST_PROGRAM)"]
    fn clock_paused_sites_match_retail_pe() {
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
        crate::scripthook::pretend(image.as_ptr() as usize);
        assert!(CLOCK_PAUSED_CODE.iter().all(|&(rva, code)| direct::code_at(rva, code)));
    }
}
