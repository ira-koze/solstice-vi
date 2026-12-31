//! Which pipelines are finished for this program (`docs/PC_RENDER.md`, "Pipelines before play").
//!
//! What [`super::compiled`] keeps is the first half of the compiler's work. The other half, the code the card runs, the driver gives to Windows, which keeps
//! it in a folder that belongs to the path of the program ([`Place`]) and says nowhere what it has. So the names of those that are finished are written
//! down here, one file for each such folder. It begins with the card, its driver and the time Windows' file was made: if somebody empties the folder,
//! as Windows offers when it tidies up, there is another file afterwards, and everything is finished once more.
//! AMD's driver keeps native ISA in its own `.parc` files ([`Beside`]). Those are listed in `driver-files-<place>.txt` because new ones can be
//! created at any time; if any listed `.parc` disappears or is recreated, nothing counts as finished. Ported from Macko/hustler-amd Beta 5 (`e30f88b`, GPL-3.0-or-later).
use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use super::compiled::{HEAD, Name};
use super::driver::{Beside, Place};

const TAG: &[u8; 8] = b"HPCDONE2";
/// Before, names were also written down where Windows had been told to keep nothing ([`super::driver::with_its_own`]).
const BEFORE: &[u8; 8] = b"HPCDONE1";
/// So those only count if Windows' file has at least so many bytes for each. (111,000 took 12,800 each.)
const LEAST: u64 = 4096;
const EACH: usize = size_of::<Name>();

/// See the module.
pub(super) struct Finished {
    /// The file, written at its end only, and what stands in it.
    known: Mutex<(File, HashSet<Name>)>,
}

impl Finished {
    /// `folder`: where the first halves are kept, `head`: what theirs begin with ([`super::compiled::card`]).
    #[cfg(test)]
    pub(super) fn open(folder: &Path, head: &[u8; HEAD], place: &Place) -> std::io::Result<Finished> {
        Self::open_with(folder, head, place, &Beside::default())
    }

    /// Like [`Self::open`], also validating and recording AMD `AMD\DxcCache\*.parc` files tracked in `beside`.
    pub(super) fn open_with(folder: &Path, head: &[u8; HEAD], place: &Place, beside: &Beside) -> std::io::Result<Finished> {
        let [begins, before] = [TAG, BEFORE].map(|tag| [&tag[..], head, &place.made.to_le_bytes()].concat());
        let lost = Self::lost(folder, place, beside);
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(folder.join(format!("finished-{}.bin", place.name)))?;
        let (mut have, mut known) = (Vec::new(), HashSet::new());
        file.read_to_end(&mut have)?;
        if !lost && let Some(names) = have.strip_prefix(&before[..]) {
            let n = (names.len() / EACH) as u64;
            if place.bytes >= n * LEAST {
                file.seek(SeekFrom::Start(0))?;
                file.write_all(TAG)?;
                have[..TAG.len()].copy_from_slice(TAG);
            } else {
                tracing::info!("PC renderer: Windows has {} KiB for {n} pipelines that were to be finished: they are finished once more", place.bytes >> 10);
            }
        }
        if let Some(names) = have.strip_prefix(&begins[..]).filter(|_| !lost) {
            known.extend(names.as_chunks::<EACH>().0.iter().map(|name| Name::from_le_bytes(*name)));
            // (The last one may have been cut short.)
            let whole = (begins.len() + names.len() / EACH * EACH) as u64;
            file.set_len(whole)?;
            file.seek(SeekFrom::Start(whole))?;
        } else {
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            file.write_all(&begins)?;
        }
        // (Behind that: broken off in between, all is done once more.)
        Self::note(folder, place, beside)?;
        Ok(Finished { known: Mutex::new((file, known)) })
    }

    fn list(folder: &Path, place: &Place) -> PathBuf {
        folder.join(format!("driver-files-{}.txt", place.name))
    }

    /// The driver's `.parc` files from the last time, if written down.
    fn noted(folder: &Path, place: &Place) -> Option<Beside> {
        Beside::of_lines(&std::fs::read_to_string(Self::list(folder, place)).ok()?)
    }

    /// Whether some of what was finished may have been lost with AMD `.parc` files.
    fn lost(folder: &Path, place: &Place, beside: &Beside) -> bool {
        // (Nobody has written them down yet: unsafe on AMD where `.parc` files exist; harmless on NVIDIA/Intel where `beside` is empty.)
        let Some(noted) = Self::noted(folder, place) else { return !beside.is_empty() };
        let gone = noted.gone();
        if !gone.is_empty() {
            tracing::info!("PC renderer: files the driver had finished code in are gone, so all of it is looked at again: {}", gone.join("; "));
        }
        !gone.is_empty()
    }

    /// Nothing counts as finished any more for the next one who opens this. (Whether that could be done.)
    pub(super) fn forget(folder: &Path, place: &Place) -> bool {
        std::fs::remove_file(folder.join(format!("finished-{}.bin", place.name))).is_ok()
    }

    /// Records the AMD `.parc` files currently mapped by the driver.
    pub(super) fn note(folder: &Path, place: &Place, beside: &Beside) -> std::io::Result<()> {
        if beside.is_empty() {
            return Ok(());
        }
        let before = Self::noted(folder, place).unwrap_or_default();
        std::fs::write(Self::list(folder, place), beside.clone().with(&before).lines())
    }

    pub(super) fn has(&self, name: Name) -> bool {
        self.known.lock().unwrap_or_else(PoisonError::into_inner).1.contains(&name)
    }

    /// The driver has finished it. (If that cannot be written down, it is done once more at another start.)
    pub(super) fn add(&self, name: Name) {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if known.1.insert(name) {
            let _ = known.0.write_all(&name.to_le_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::compiled::tests::folder;

    #[test]
    fn names_from_before_count_only_if_windows_has_something_of_them() {
        let at = folder("finished-before");
        std::fs::create_dir_all(&at).unwrap();
        let file = at.join("finished-5b2c.bin");
        let open = |bytes| Finished::open(&at, &[1; HEAD], &Place { name: "5b2c".into(), made: 100, bytes }).unwrap();
        let before = || {
            let names: Vec<u8> = [7 as Name, 8].iter().flat_map(|name| name.to_le_bytes()).collect();
            std::fs::write(&file, [&BEFORE[..], &[1; HEAD], &100u64.to_le_bytes(), &names].concat()).unwrap();
        };
        before();
        assert!(open(2 * LEAST).has(7));
        // (Asked once: from now on they count, however long the file is.)
        let again = open(0);
        assert!(again.has(7) && again.has(8));
        again.add(9);
        drop(again);
        assert!(open(0).has(9));
        before();
        assert!(!open(2 * LEAST - 1).has(7));
        open(0).add(8);
        assert!(open(0).has(8) && !open(0).has(7));
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn what_is_finished_is_known_the_next_time_for_the_same_driver_and_place() {
        let at = folder("finished");
        std::fs::create_dir_all(&at).unwrap();
        let place = |name: &str, made| Place { name: name.into(), made, bytes: 0 };
        let open = |head: u8, place: &Place| Finished::open(&at, &[head; HEAD], place).unwrap();
        let here = place("5b2c", 100);
        let first = open(1, &here);
        assert!(!first.has(7));
        [7, 8, 7, u128::MAX].into_iter().for_each(|name| first.add(name));
        assert!(first.has(7) && first.has(u128::MAX) && !first.has(9));
        drop(first);
        let file = at.join("finished-5b2c.bin");
        let len = || std::fs::metadata(&file).unwrap().len();
        assert_eq!(len() as usize, 8 + HEAD + 8 + 3 * EACH, "each once");
        // Another program's are its own.
        assert!(!open(1, &place("77", 100)).has(7));
        // Killed while it wrote the last one.
        OpenOptions::new().write(true).open(&file).unwrap().set_len(len() - 1).unwrap();
        let again = open(1, &here);
        assert!(again.has(7) && again.has(8) && !again.has(u128::MAX));
        again.add(9);
        drop(again);
        let again = open(1, &here);
        assert!(again.has(8) && again.has(9));
        drop(again);
        // Another driver, or the folder was emptied: nothing is.
        assert!(!open(2, &here).has(7));
        open(2, &here).add(7);
        assert!(open(2, &here).has(7) && !open(2, &place("5b2c", 101)).has(7));
        let _ = std::fs::remove_dir_all(&at);
    }

    #[test]
    fn nothing_is_finished_when_a_file_of_the_drivers_is_gone() {
        let at = folder("finished-beside");
        std::fs::create_dir_all(&at).unwrap();
        // (Files nobody has: what is written down of them is gone at once.)
        let gone = Beside::of_lines("5 AMD\\DxcCache\\nobody.0.parc\n").unwrap();
        let place = Place { name: "5b2c".into(), made: 100, bytes: 0 };
        let open = |beside: &Beside| Finished::open_with(&at, &[1; HEAD], &place, beside).unwrap();
        // Another maker's driver (NVIDIA/Intel), and an AMD run whose `.parc` files were not tracked before.
        open(&Beside::default()).add(7);
        assert!(open(&Beside::default()).has(7) && !at.join("driver-files-5b2c.txt").exists());
        assert!(!open(&gone).has(7), "nobody knows which files it was in");
        open(&gone).add(7);
        assert!(!open(&gone).has(7), "the file is gone");
        open(&gone).add(7);
        assert!(!open(&Beside::default()).has(7), "it is gone, and the driver has not opened another one yet");
        // Written down, and none is gone.
        open(&gone).add(7);
        std::fs::write(at.join("driver-files-5b2c.txt"), "").unwrap();
        assert!(open(&gone).has(7));
        assert!(Finished::forget(&at, &place));
        assert!(!open(&Beside::default()).has(7));
        let _ = std::fs::remove_dir_all(&at);
    }
}
