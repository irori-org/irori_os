//! The key table of the EcoFlow login.
//!
//! The key of a connection is made from 16 bytes of a fixed table, at a place the station picks.
//! Every known station uses the same table. It comes out of EcoFlow's app, by way of
//! `ef-ble-reverse` (README.md).

use md5::{Digest as _, Md5};

/// Bytes in the table.
pub const SIZE: usize = 65_280;

#[derive(Clone, Copy)]
pub struct KeyTable(&'static [u8; SIZE]);

impl std::fmt::Debug for KeyTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeyTable(…)")
    }
}

impl KeyTable {
    /// The one stations use.
    pub const ECOFLOW: Self = Self(include_bytes!("login_key.bin"));

    /// One that no station uses.
    #[cfg(test)]
    pub const WRONG: Self = Self(&[0; SIZE]);

    /// The key of a connection, from the two bytes and the random number the station sent. `None`
    /// for a place past the end of the table.
    pub fn session_key(self, seed: [u8; 2], random: [u8; 16]) -> Option<[u8; 16]> {
        let at = usize::from(seed[0]) * 0x10 + usize::from(seed[1].wrapping_sub(1)) * 0x100;
        let part = self.0.get(at..at + 16)?;
        Some(
            Md5::new()
                .chain_update(part)
                .chain_update(random)
                .finalize()
                .into(),
        )
    }
}

#[cfg(test)]
mod tests {
    use sha2::{Digest as _, Sha256};

    use super::*;

    /// The file as `ef-ble-reverse` publishes it: a changed byte breaks only some logins.
    #[test]
    fn the_table_is_whole() {
        let digest = Sha256::digest(KeyTable::ECOFLOW.0);
        let digest: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(
            digest,
            "3d1ba59b40c46bc86ba35fa231a3db196b448bbdfb1635c88ddd42f24abd4b2a"
        );
    }

    #[test]
    fn the_place_in_the_table_is_the_one_the_station_picked() {
        let table = KeyTable::ECOFLOW;
        let random = [9; 16];
        let expected = |at: usize| -> [u8; 16] {
            let mut data = table.0[at..at + 16].to_vec();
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
}
