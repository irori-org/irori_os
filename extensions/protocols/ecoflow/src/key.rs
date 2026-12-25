//! The key table of the EcoFlow login.
//!
//! The key of a connection is made from 16 bytes of a fixed table, at a place the station picks.
//! The table comes out of EcoFlow's app. Irori doesn't include it: the owner puts it in the
//! config directory (README.md). A wrong table makes a wrong key, which the station answers with
//! silence, so the table is checked when it's read.

use std::path::{Path, PathBuf};

use md5::{Digest as _, Md5};
use sha2::{Digest as _, Sha256};

/// Bytes in the table.
pub const SIZE: usize = 65_280;
/// The SHA-256 of the table every known station uses.
const KNOWN: &str = "3d1ba59b40c46bc86ba35fa231a3db196b448bbdfb1635c88ddd42f24abd4b2a";

/// Where it goes, under the config directory: the path the manifest asks for.
pub const FOLDER: &str = "ecoflow";
pub const FILE: &str = "login_key.bin";

pub struct KeyTable {
    bytes: Vec<u8>,
    /// Whether it's the table every known station uses.
    pub known: bool,
}

impl std::fmt::Debug for KeyTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyTable")
            .field("known", &self.known)
            .finish_non_exhaustive()
    }
}

/// The file, in config directory `config`.
pub fn path(config: &Path) -> PathBuf {
    config.join(FOLDER).join(FILE)
}

impl KeyTable {
    /// Reads the table. An `Err` says what to do, in words for a person.
    pub fn read(file: &Path) -> Result<Self, String> {
        // Its size first: a wrong file may be of any length.
        let size = std::fs::metadata(file).map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => format!(
                "Key table not found. Create {FILE} as described in the extension's README and copy it to {}",
                file.display()
            ),
            _ => format!("Cannot read the key table {}: {error}", file.display()),
        })?;
        if size.len() != SIZE as u64 {
            return Err(format!(
                "{} is not the key table: it has {} bytes instead of {SIZE}",
                file.display(),
                size.len()
            ));
        }
        let bytes = std::fs::read(file)
            .map_err(|error| format!("Cannot read the key table {}: {error}", file.display()))?;
        if bytes.len() != SIZE {
            return Err(format!("{} is not the key table", file.display()));
        }
        let digest: String = Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Ok(Self {
            bytes,
            known: digest == KNOWN,
        })
    }

    #[cfg(test)]
    pub fn of(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            known: false,
        }
    }

    /// The key of a connection, from the two bytes and the random number the station sent. `None`
    /// for a place past the end of the table.
    pub fn session_key(&self, seed: [u8; 2], random: [u8; 16]) -> Option<[u8; 16]> {
        let at = usize::from(seed[0]) * 0x10 + usize::from(seed[1].wrapping_sub(1)) * 0x100;
        let part = self.bytes.get(at..at + 16)?;
        Some(
            Md5::new()
                .chain_update(part)
                .chain_update(random)
                .finalize()
                .into(),
        )
    }
}

/// A made-up table, for tests and the stand-in.
#[cfg(test)]
pub fn made_up() -> Vec<u8> {
    (0..SIZE)
        .map(|at| (at * 7 + (at >> 8) * 13 + 5) as u8)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_place_in_the_table_is_the_one_the_station_picked() {
        let bytes = made_up();
        let table = KeyTable::of(bytes.clone());
        let random = [9; 16];
        let expected = |at: usize| -> [u8; 16] {
            let mut data = bytes[at..at + 16].to_vec();
            data.extend(random);
            Md5::digest(data).into()
        };
        assert_eq!(table.session_key([0, 1], random), Some(expected(0)));
        assert_eq!(
            table.session_key([0x21, 5], random),
            Some(expected(0x210 + 0x400))
        );
        // A zero wraps to the last page.
        assert_eq!(table.session_key([0, 0], random), None);
        assert_eq!(table.session_key([0xFF, 0xFF], random), None);
        assert_eq!(
            table.session_key([0xEF, 0xF0], random),
            Some(expected(0xEF0 + 0xEF00))
        );
    }

    #[test]
    fn a_file_that_is_not_the_table_is_said_to_be() {
        let dir = tempfile::tempdir().expect("a folder");
        let file = path(dir.path());
        let missing = KeyTable::read(&file).expect_err("missing");
        assert!(missing.starts_with("Key table not found"), "{missing}");
        std::fs::create_dir_all(file.parent().expect("a folder")).expect("made");
        std::fs::write(&file, [0; 12]).expect("written");
        let short = KeyTable::read(&file).expect_err("short");
        assert!(short.contains("12 bytes instead of 65280"), "{short}");
        std::fs::write(&file, made_up()).expect("written");
        assert!(!KeyTable::read(&file).expect("right size").known);
    }
}
