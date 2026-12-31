//! Curated Vice City & Leonida landmark presets for the F4 Native Trainer (build 1.0.2.1).
//!
//! Coordinates sourced from verified community map data (`Kerosene/data/locations.txt`, CC BY 4.0)
//! and Darner's own benchmark stops (`scene/bench.rs`); every teleport uses stepped-height ground
//! collision probing (`trainer::start_landing`) so players never fall through countryside terrain.

/// One curated teleport destination.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub name: &'static str,
    pub region: &'static str,
    pub x: f32,
    pub y: f32,
}

/// Iconic Vice City, Keys, and Leonida locations in quick-pick order.
pub const PRESETS: &[Place] = &[
    // --- Vice City ---
    Place { name: "Downtown Vice City", region: "Vice City", x: -668.0, y: 125.0 },
    Place { name: "Vice City Central", region: "Vice City", x: -666.0, y: -93.0 },
    Place { name: "Vice City South Canal", region: "Vice City", x: -440.3, y: -431.1 },
    Place { name: "Vercetti Estate (Starfish Island)", region: "Vice City", x: 906.3, y: 661.1 },
    Place { name: "Vice City Oceanarium", region: "Vice City", x: 0.3, y: -1754.0 },
    Place { name: "Leaf Links Golf Club", region: "Vice City", x: 577.8, y: 2486.7 },
    Place { name: "Courtland Park Tennis", region: "Vice City", x: -309.2, y: -1865.8 },
    // --- Leonida Keys & Islands ---
    Place { name: "Shoeless Keys", region: "Leonida Keys", x: -2413.8, y: -4859.3 },
    Place { name: "Permit Keys", region: "Leonida Keys", x: -5773.6, y: -6359.9 },
    Place { name: "Abismo Key Boat Ramp", region: "Leonida Keys", x: -4904.5, y: -7184.4 },
    Place { name: "Peregrine Bay", region: "Leonida Keys", x: -1199.8, y: -4093.9 },
    Place { name: "Sharktooth Island", region: "Leonida Keys", x: 155.9, y: 5289.8 },
    // --- Wilderness & Towns ---
    Place { name: "Grassrivers Visitor Center", region: "Grassrivers", x: -2670.7, y: -4756.1 },
    Place { name: "Mount Kalaga Peak", region: "Mount Kalaga", x: -3430.5, y: 6370.6 },
    Place { name: "Mount Kalaga Visitor Center", region: "Mount Kalaga", x: -3233.6, y: 6844.6 },
    Place { name: "Ambrosia Stadium", region: "Ambrosia", x: -2735.3, y: 4693.6 },
    Place { name: "Port Gellhorn Raceway", region: "Port Gellhorn", x: -6733.3, y: 2325.4 },
    Place { name: "Leonida State Prison", region: "Kelly County", x: -5045.4, y: 1822.2 },
    Place { name: "Thrillbilly Mud Club", region: "Kelly County", x: -4006.6, y: 4756.3 },
    Place { name: "Lake Leonida", region: "Leonard County", x: -1975.2, y: 4731.9 },
];

/// Returns indices of [`PRESETS`] matching all whitespace-separated case-insensitive tokens
/// against `name` or `region` (empty query returns every preset).
pub fn search(query: &str) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(|w| w.to_ascii_lowercase()).collect();
    if words.is_empty() {
        return (0..PRESETS.len()).collect();
    }
    PRESETS
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            let name = p.name.to_ascii_lowercase();
            let region = p.region.to_ascii_lowercase();
            words.iter().all(|w| name.contains(w.as_str()) || region.contains(w.as_str()))
        })
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn curated_presets_have_unique_names_and_valid_coords() {
        assert!(PRESETS.len() >= 18);
        let mut seen = HashSet::new();
        for p in PRESETS {
            assert!(seen.insert(p.name), "duplicate preset {}", p.name);
            assert!(!p.name.is_empty() && !p.region.is_empty());
            assert!(p.x.is_finite() && p.y.is_finite());
            assert!(p.x.abs() < 20_000.0 && p.y.abs() < 20_000.0);
        }
    }

    #[test]
    fn preset_search_filters_by_name_and_region() {
        assert_eq!(search("").len(), PRESETS.len());
        let vc = search("vice city");
        assert!(vc.len() >= 5);
        let kalaga = search("kalaga");
        assert_eq!(kalaga.len(), 2);
        assert!(search("gellhorn raceway").len() == 1);
        assert!(search("nonexistent_xyz").is_empty());
    }
}
