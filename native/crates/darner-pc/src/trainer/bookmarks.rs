//! Persistent custom teleport bookmarks (`trainer_bookmarks.ini` beside `settings.ini` / `trainer.ini`).
//!
//! Format: `name|x|y|z|heading_deg` (one bookmark per line). Header comments are skipped, while user
//! names starting with `#` (e.g. `#Pier`) load cleanly whenever valid numeric coordinates follow.
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// One saved teleport spot.
#[derive(Clone, Debug, PartialEq)]
pub struct Bookmark {
    pub name: String,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub heading_deg: f32,
}

#[derive(Default)]
struct Store {
    path: Option<PathBuf>,
    items: Vec<Bookmark>,
}

static STORE: Mutex<Store> = Mutex::new(Store { path: None, items: Vec::new() });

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
        format!("Spot {fallback_index}")
    } else {
        trimmed.chars().take(48).collect()
    }
}

/// Parses `trainer_bookmarks.ini` text into bookmarks.
pub fn parse(text: &str) -> Vec<Bookmark> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim().trim_start_matches('\u{FEFF}');
        if trimmed.is_empty() {
            continue;
        }
        let parts: Vec<&str> = trimmed.split('|').map(str::trim).collect();
        if parts.len() < 4 {
            continue;
        }
        let Ok(x) = parts[1].parse::<f32>() else { continue };
        let Ok(y) = parts[2].parse::<f32>() else { continue };
        let Ok(z) = parts[3].parse::<f32>() else { continue };
        if !(x.is_finite() && y.is_finite() && z.is_finite()) {
            continue;
        }
        let heading_deg = parts.get(4).and_then(|s| s.parse::<f32>().ok()).filter(|h| h.is_finite()).unwrap_or(0.0);
        let name = sanitize_name(parts[0], out.len() + 1);
        out.push(Bookmark { name, x, y, z, heading_deg });
    }
    out
}

/// Serializes bookmarks to `trainer_bookmarks.ini` text.
pub fn format(items: &[Bookmark]) -> String {
    let mut out = String::from("# Solstice VI Native Trainer bookmarks: name|x|y|z|heading_deg\n");
    for b in items {
        out.push_str(&format!("{}|{:.3}|{:.3}|{:.3}|{:.1}\n", b.name, b.x, b.y, b.z, b.heading_deg));
    }
    out
}

fn persist(path: &Path, items: &[Bookmark]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let text = format(items);
    let tmp = path.with_extension("ini.tmp");
    std::fs::write(&tmp, &text)?;
    if std::fs::rename(&tmp, path).is_err() {
        std::fs::write(path, &text)?;
        let _ = std::fs::remove_file(&tmp);
    }
    Ok(())
}

/// Loads `trainer_bookmarks.ini` from the directory containing `settings_path`.
pub fn load(settings_path: &Path) {
    let path = settings_path.with_file_name("trainer_bookmarks.ini");
    let items = std::fs::read_to_string(&path).map(|t| parse(&t)).unwrap_or_default();
    let count = items.len();
    let mut s = lock();
    s.path = Some(path);
    s.items = items;
    if count > 0 {
        tracing::info!(count, "trainer: loaded custom bookmarks");
    }
}

/// Returns a snapshot of all saved bookmarks.
pub fn list() -> Vec<Bookmark> {
    lock().items.clone()
}

/// Number of saved bookmarks.
pub fn count() -> usize {
    lock().items.len()
}

/// Appends a bookmark at `pos` / `heading_deg` and writes `trainer_bookmarks.ini` if configured.
pub fn add(name: Option<&str>, pos: [f32; 3], heading_deg: f32) -> Bookmark {
    let mut s = lock();
    let next_idx = s.items.len() + 1;
    let label = sanitize_name(name.unwrap_or(""), next_idx);
    let bm = Bookmark {
        name: label,
        x: pos[0],
        y: pos[1],
        z: pos[2],
        heading_deg: if heading_deg.is_finite() { heading_deg } else { 0.0 },
    };
    s.items.push(bm.clone());
    if let Some(path) = s.path.as_deref()
        && let Err(e) = persist(path, &s.items)
    {
        tracing::warn!(error = %e, "trainer: failed to save bookmarks");
    }
    bm
}

/// Deletes bookmark at `index`, persists, and returns the removed entry.
pub fn remove(index: usize) -> Option<Bookmark> {
    let mut s = lock();
    if index >= s.items.len() {
        return None;
    }
    let removed = s.items.remove(index);
    if let Some(path) = s.path.as_deref()
        && let Err(e) = persist(path, &s.items)
    {
        tracing::warn!(error = %e, "trainer: failed to save bookmarks after delete");
    }
    Some(removed)
}

/// Returns bookmark indices matching all whitespace-separated query tokens.
pub fn search(query: &str) -> Vec<usize> {
    let words: Vec<String> = query.split_whitespace().map(|w| w.to_ascii_lowercase()).collect();
    let s = lock();
    if words.is_empty() {
        return (0..s.items.len()).collect();
    }
    s.items
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            let low = b.name.to_ascii_lowercase();
            words.iter().all(|w| low.contains(w.as_str()))
        })
        .map(|(i, _)| i)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bookmarks_parse_format_round_trip_and_preserve_hash_names() {
        let input = "\u{FEFF}# Darner Native Trainer bookmarks: name|x|y|z|heading_deg\n\
                     #Pier Spot | 10.500 | -20.250 | 4.125 | 90.0\n\
                     Vice Beach Overlook|906.300|661.100|14.500|180.5\n\
                     malformed|notanumber|0|0\n";
        let parsed = parse(input);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "#Pier Spot");
        assert!((parsed[0].x - 10.5).abs() < 1e-4 && (parsed[0].heading_deg - 90.0).abs() < 1e-4);
        assert_eq!(parsed[1].name, "Vice Beach Overlook");

        let serialized = format(&parsed);
        assert_eq!(parse(&serialized), parsed);
    }

    #[test]
    fn sanitize_strips_delimiters_and_assigns_fallback() {
        assert_eq!(sanitize_name("  My|Spot\nHere  ", 3), "My Spot Here");
        assert_eq!(sanitize_name("  |  ", 4), "Spot 4");
    }
}
