//! Persistent Personal Garage (`trainer_garage.ini`, up to 16 named slots) for Solstice VI.
//!
//! Stores vehicle model hash, LS Customs paint/tint/armor/boost mod slots, and world coordinates
//! atomically beside `trainer_bookmarks.ini`. Live persisted vehicles are protected using strictly
//! `scrThread`-free ownership natives (`SetVehicleHasBeenOwnedByPlayer`, `SetVehicleIsStolen`,
//! `SetVehicleInfluencesWantedLevel`) — never `SET_ENTITY_AS_MISSION_ENTITY` (which dereferences
//! `scrThread::GetActiveThread()` at `0x1852c69` outside a live script thread!).
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// Maximum persistent garage slots saved to `trainer_garage.ini`.
pub const MAX_SLOTS: usize = 16;

/// One saved personal garage vehicle.
#[derive(Clone, Debug, PartialEq)]
pub struct GarageCar {
    pub name: String,
    pub model_key: u64,
    pub primary_paint: u32,
    pub secondary_paint: u32,
    pub tint: u32,
    pub armor: u32,
    pub tyres: u32,
    pub glass: u32,
    pub boost: u32,
    pub coords: [f32; 3],
    pub heading_deg: f32,
}

#[derive(Default)]
struct Store {
    path: Option<PathBuf>,
    cars: Vec<GarageCar>,
    /// Handle of the currently active persisted vehicle in the world (if spawned/saved this session).
    active_handle: Option<[u64; 2]>,
    /// Slot index whose mods should be re-applied as soon as `direct::spawn` finishes placing it.
    pending_mods: Option<GarageCar>,
}

static STORE: Mutex<Store> = Mutex::new(Store {
    path: None,
    cars: Vec::new(),
    active_handle: None,
    pending_mods: None,
});

fn lock() -> std::sync::MutexGuard<'static, Store> {
    STORE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn sanitize_name(raw: &str, fallback_index: usize) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if matches!(c, '|' | '\r' | '\n') { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        format!("Garage Slot {fallback_index}")
    } else {
        trimmed.chars().take(48).collect()
    }
}

/// Parses `trainer_garage.ini` text.
/// Format: `name|model_hex|paint1_hex|paint2_hex|tint_hex|armor_hex|tyres_hex|glass_hex|boost_hex|x|y|z|heading`
pub fn parse(text: &str) -> Vec<GarageCar> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim().trim_start_matches('\u{FEFF}');
        if trimmed.is_empty() || trimmed.starts_with("# Solstice") || trimmed.starts_with("; ") {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        if parts.len() < 13 {
            continue;
        }
        let Ok(model_key) = u64::from_str_radix(parts[1].trim_start_matches("0x").trim_start_matches("0X"), 16) else {
            continue;
        };
        if model_key == 0 {
            continue;
        }
        let hex32 = |s: &str| u32::from_str_radix(s.trim_start_matches("0x").trim_start_matches("0X"), 16).unwrap_or(0);
        let Ok(x) = parts[9].parse::<f32>() else { continue };
        let Ok(y) = parts[10].parse::<f32>() else { continue };
        let Ok(z) = parts[11].parse::<f32>() else { continue };
        let heading_deg = parts[12].parse::<f32>().ok().filter(|h| h.is_finite()).unwrap_or(0.0);
        if !(x.is_finite() && y.is_finite() && z.is_finite()) {
            continue;
        }
        let name = sanitize_name(parts[0], out.len() + 1);
        out.push(GarageCar {
            name,
            model_key,
            primary_paint: hex32(parts[2]),
            secondary_paint: hex32(parts[3]),
            tint: hex32(parts[4]),
            armor: hex32(parts[5]),
            tyres: hex32(parts[6]),
            glass: hex32(parts[7]),
            boost: hex32(parts[8]),
            coords: [x, y, z],
            heading_deg,
        });
        if out.len() >= MAX_SLOTS {
            break;
        }
    }
    out
}

/// Serializes garage cars to `trainer_garage.ini`.
pub fn format(cars: &[GarageCar]) -> String {
    let mut out = String::from(
        "# Solstice VI Personal Garage: name|model|paint1|paint2|tint|armor|tyres|glass|boost|x|y|z|heading\n",
    );
    for c in cars.iter().take(MAX_SLOTS) {
        out.push_str(&format!(
            "{}|{:016X}|{:08X}|{:08X}|{:08X}|{:08X}|{:08X}|{:08X}|{:08X}|{:.3}|{:.3}|{:.3}|{:.1}\n",
            c.name,
            c.model_key,
            c.primary_paint,
            c.secondary_paint,
            c.tint,
            c.armor,
            c.tyres,
            c.glass,
            c.boost,
            c.coords[0],
            c.coords[1],
            c.coords[2],
            c.heading_deg,
        ));
    }
    out
}

fn persist(path: &Path, cars: &[GarageCar]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let text = format(cars);
    let tmp = path.with_extension("ini.tmp");
    std::fs::write(&tmp, &text)?;
    if std::fs::rename(&tmp, path).is_err() {
        std::fs::write(path, &text)?;
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(())
}

/// Loads `trainer_garage.ini` from the directory containing `settings_path`.
pub fn load(settings_path: &Path) {
    let path = settings_path.with_file_name("trainer_garage.ini");
    let cars = std::fs::read_to_string(&path).map(|t| parse(&t)).unwrap_or_default();
    let count = cars.len();
    let mut s = lock();
    s.path = Some(path);
    s.cars = cars;
    if count > 0 {
        tracing::info!(count, "trainer::garage: loaded persistent personal vehicles");
    }
}

/// Snapshot of all saved garage slots.
pub fn list() -> Vec<GarageCar> {
    lock().cars.clone()
}

/// Number of saved garage vehicles.
pub fn count() -> usize {
    lock().cars.len()
}

/// Looks up a friendly vehicle name from `super::vehicles::CLASSES` for a 64-bit model key.
pub fn vehicle_name_for_key(model_key: u64) -> String {
    for cls in super::VEHICLE_CLASSES {
        for &(name, _, key) in cls.vehicles {
            if key == model_key {
                return name.to_owned();
            }
        }
    }
    format!("Vehicle {model_key:016X}")
}

/// Saves or updates a garage car (caps at [`MAX_SLOTS`]) and records its live handle.
pub fn save_car(mut car: GarageCar, live_handle: Option<[u64; 2]>) -> Result<GarageCar, &'static str> {
    let mut s = lock();
    if s.cars.len() >= MAX_SLOTS {
        return Err("Garage is full (16/16 slots) — delete a slot first");
    }
    car.name = sanitize_name(&car.name, s.cars.len() + 1);
    s.cars.push(car.clone());
    if live_handle.is_some() {
        s.active_handle = live_handle;
    }
    if let Some(path) = s.path.as_deref()
        && let Err(e) = persist(path, &s.cars)
    {
        tracing::warn!(error = %e, "trainer::garage: failed to persist trainer_garage.ini");
    }
    Ok(car)
}

/// Deletes a garage slot by index and persists.
pub fn delete(index: usize) -> Option<GarageCar> {
    let mut s = lock();
    if index >= s.cars.len() {
        return None;
    }
    let removed = s.cars.remove(index);
    if let Some(path) = s.path.as_deref()
        && let Err(e) = persist(path, &s.cars)
    {
        tracing::warn!(error = %e, "trainer::garage: failed to save after delete");
    }
    Some(removed)
}

pub(super) fn set_active_handle(handle: Option<[u64; 2]>) {
    lock().active_handle = handle;
}

pub(super) fn active_handle() -> Option<[u64; 2]> {
    lock().active_handle
}

pub(super) fn set_pending_mods(car: Option<GarageCar>) {
    lock().pending_mods = car;
}

pub(super) fn take_pending_mods() -> Option<GarageCar> {
    lock().pending_mods.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn garage_round_trip_and_cap_enforced() {
        let sample = vec![GarageCar {
            name: "Comet Retro".into(),
            model_key: 0xd13c_8787_9edb_ae35,
            primary_paint: 0x6959_3638,
            secondary_paint: 0x353c_6cce,
            tint: 0xca30_c7b9,
            armor: 0x06f8_b9a9,
            tyres: 0x814a_5969,
            glass: 0xb8f2_3806,
            boost: 0x587b_20f4,
            coords: [-668.5, 125.25, 14.0],
            heading_deg: 180.5,
        }];
        let txt = format(&sample);
        let parsed = parse(&txt);
        assert_eq!(parsed, sample);
        assert_eq!(vehicle_name_for_key(0xd13c_8787_9edb_ae35), "Pfister '88 Comet");
    }

    #[test]
    fn garage_ignores_malformed_lines_and_respects_16_slot_cap() {
        let mut raw = String::from("# Solstice VI Personal Garage\nbad|line\n");
        for i in 0..20 {
            raw.push_str(&format!("Car {i}|D13C87879EDBAE35|0|0|0|0|0|0|0|10.0|20.0|5.0|90.0\n"));
        }
        let parsed = parse(&raw);
        assert_eq!(parsed.len(), MAX_SLOTS);
        assert_eq!(parsed[0].name, "Car 0");
        assert_eq!(parsed[15].name, "Car 15");
    }
}
