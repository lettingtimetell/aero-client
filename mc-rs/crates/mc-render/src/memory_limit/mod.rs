//! The memory limit: how much of the PC's memory the game may use before it frees memory, leaves
//! the world and, at the very worst, closes itself, so that a memory leak never takes the whole
//! PC down.
//!
//! This module has the parts that need no game: the option's values ([`MemoryLimit`], `memoryLimit`
//! in `options.txt`), what Auto stands for ([`auto_bytes`]), what the operating system says about
//! the memory of the game and of the PC ([`look`]), and the cap the system itself enforces
//! ([`cap`]). The client's watch thread decides with them what to do.
//!
//! **What counts as used** ([`look::Look::used`]) is what the process has committed (memory it
//! holds in RAM or in the page file) without the part that sits on the graphics card: Windows
//! counts the card's own memory into a process's commit as well, although it takes no RAM. On a
//! graphics chip without memory of its own everything counts, because it lives in the PC's memory.

pub mod cap;
pub mod look;

/// One binary megabyte.
pub const MIB: u64 = 1 << 20;
/// One binary gigabyte, the "GB" of the texts players see and of Windows's own displays.
pub const GIB: u64 = 1 << 30;

/// The least Auto allows, however small the PC. The heaviest honest world measured (render
/// distance 32 filled by a server, every picture option on, on a graphics chip that shares the
/// PC's memory) takes 4.9 GB.
pub const AUTO_LEAST: u64 = 7 * GIB;

/// The sizes the option offers, in gigabytes; those above the PC's memory are left out.
pub const SIZES: [u16; 8] = [3, 4, 6, 8, 12, 16, 24, 32];

/// The option Memory Limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MemoryLimit {
    /// A limit that fits the PC ([`auto_bytes`]).
    #[default]
    Auto,
    /// This many gigabytes. The option offers [`SIZES`]; `options.txt` may name any number.
    Gigabytes(u16),
    /// No limit: nothing is watched and nothing is capped.
    Off,
}

impl MemoryLimit {
    /// The largest number of gigabytes `options.txt` may name.
    const MOST: u16 = 1024;

    /// The value as `options.txt` has it: `auto`, `off` or a number of gigabytes. `None` for
    /// anything else, which keeps the default.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "auto" => Some(Self::Auto),
            "off" => Some(Self::Off),
            number => number
                .parse::<u16>()
                .ok()
                .filter(|gigabytes| (1..=Self::MOST).contains(gigabytes))
                .map(Self::Gigabytes),
        }
    }

    /// The spelling `options.txt` keeps ([`Self::parse`] reads it back).
    #[must_use]
    pub fn as_text(self) -> String {
        match self {
            Self::Auto => "auto".to_owned(),
            Self::Off => "off".to_owned(),
            Self::Gigabytes(gigabytes) => gigabytes.to_string(),
        }
    }

    /// The value as the player reads it.
    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Auto => "Auto".to_owned(),
            Self::Off => "Off".to_owned(),
            Self::Gigabytes(gigabytes) => format!("{gigabytes} GB"),
        }
    }

    /// The limit in bytes on a PC with `ram` bytes of memory; `None` when it is off.
    #[must_use]
    pub fn bytes(self, ram: u64) -> Option<u64> {
        match self {
            Self::Auto => Some(auto_bytes(ram)),
            Self::Gigabytes(gigabytes) => Some(u64::from(gigabytes) * GIB),
            Self::Off => None,
        }
    }

    /// The value `by` presses further on a PC with `ram` bytes of memory: Auto, the sizes that
    /// fit the PC, Off, and round again. A size that is not among them (from `options.txt`, or
    /// kept from a PC with more memory) goes to its nearest neighbour in the direction pressed.
    #[must_use]
    pub fn step(self, by: i32, ram: u64) -> Self {
        let sizes = offered_sizes(ram);
        let count = sizes.len() as i32 + 2;
        let at = |index: i32| match index.rem_euclid(count) {
            0 => Self::Auto,
            last if last == count - 1 => Self::Off,
            size => Self::Gigabytes(sizes[size as usize - 1]),
        };
        let place = match self {
            Self::Auto => 0,
            Self::Off => count - 1,
            Self::Gigabytes(gigabytes) => {
                let smaller = sizes.iter().filter(|size| **size < gigabytes).count() as i32;
                if sizes.contains(&gigabytes) {
                    smaller + 1
                } else if by > 0 {
                    // Between two offered sizes: the first press reaches the larger one.
                    smaller
                } else {
                    smaller + 1
                }
            }
        };
        at(place + by)
    }
}

/// The sizes offered on a PC with `ram` bytes of memory: every one up to its memory, and always
/// the two smallest. Windows reports a little less than what is built in, so the PC's memory
/// counts in rounded gigabytes.
#[must_use]
pub fn offered_sizes(ram: u64) -> &'static [u16] {
    let gigabytes = rounded_gigabytes(ram);
    let count = SIZES
        .iter()
        .filter(|size| u64::from(**size) <= gigabytes)
        .count();
    &SIZES[..count.max(2)]
}

/// What Auto allows on a PC with `ram` bytes of memory: three quarters of it in whole gigabytes,
/// and never less than [`AUTO_LEAST`].
#[must_use]
pub fn auto_bytes(ram: u64) -> u64 {
    (rounded_gigabytes(ram / 4 * 3) * GIB).max(AUTO_LEAST)
}

/// `bytes` in gigabytes, rounded to the nearest whole one.
fn rounded_gigabytes(bytes: u64) -> u64 {
    (bytes + GIB / 2) / GIB
}

/// `bytes` as a player reads it: "7 GB", "1.4 GB", "740 MB".
#[must_use]
pub fn in_words(bytes: u64) -> String {
    if bytes < GIB {
        return format!("{} MB", bytes / MIB);
    }
    let tenths = (bytes * 10 + GIB / 2) / GIB;
    if tenths.is_multiple_of(10) || tenths >= 1000 {
        format!("{} GB", tenths / 10)
    } else {
        format!("{}.{} GB", tenths / 10, tenths % 10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What Windows reports on PCs with these many gigabytes built in.
    const PC_4: u64 = 4_160_749_568;
    const PC_8: u64 = 8_457_486_336;
    const PC_16: u64 = 17_031_991_296;
    const PC_32: u64 = 34_124_537_856;

    #[test]
    fn the_file_spelling_reads_back() {
        for limit in [
            MemoryLimit::Auto,
            MemoryLimit::Off,
            MemoryLimit::Gigabytes(2),
            MemoryLimit::Gigabytes(24),
        ] {
            assert_eq!(MemoryLimit::parse(&limit.as_text()), Some(limit));
        }
        for bad in ["", "0", "-4", "4.5", "4GB", "1025", "on", "true"] {
            assert_eq!(MemoryLimit::parse(bad), None, "{bad:?}");
        }
    }

    /// Auto is three quarters of the memory and at least 7 GB, whatever Windows keeps back.
    #[test]
    fn auto_fits_the_pc() {
        let gigabytes = |ram| auto_bytes(ram) / GIB;
        assert_eq!(gigabytes(PC_4), 7);
        assert_eq!(gigabytes(PC_8), 7);
        assert_eq!(gigabytes(PC_16), 12);
        assert_eq!(gigabytes(PC_32), 24);
        assert_eq!(gigabytes(64 * GIB), 48);
        assert_eq!(MemoryLimit::Auto.bytes(PC_16), Some(12 * GIB));
        assert_eq!(MemoryLimit::Gigabytes(6).bytes(PC_16), Some(6 * GIB));
        assert_eq!(MemoryLimit::Off.bytes(PC_16), None);
    }

    /// One press after another goes through Auto, the sizes the PC has room for, and Off.
    #[test]
    fn the_button_goes_round() {
        let round = |ram: u64, by: i32| {
            let mut seen = vec![MemoryLimit::Auto.label()];
            let mut limit = MemoryLimit::Auto.step(by, ram);
            while limit != MemoryLimit::Auto {
                seen.push(limit.label());
                limit = limit.step(by, ram);
            }
            seen.join(", ")
        };
        assert_eq!(round(PC_4, 1), "Auto, 3 GB, 4 GB, Off");
        assert_eq!(round(PC_8, 1), "Auto, 3 GB, 4 GB, 6 GB, 8 GB, Off");
        assert_eq!(round(PC_8, -1), "Auto, Off, 8 GB, 6 GB, 4 GB, 3 GB");
        assert_eq!(
            round(PC_32, 1),
            "Auto, 3 GB, 4 GB, 6 GB, 8 GB, 12 GB, 16 GB, 24 GB, 32 GB, Off"
        );
    }

    /// A size from the file that the button does not offer steps to its neighbours.
    #[test]
    fn a_size_that_is_not_offered_steps_to_its_neighbours() {
        let two = MemoryLimit::Gigabytes(2);
        assert_eq!(two.step(1, PC_16), MemoryLimit::Gigabytes(3));
        assert_eq!(two.step(-1, PC_16), MemoryLimit::Auto);
        let ten = MemoryLimit::Gigabytes(10);
        assert_eq!(ten.step(1, PC_16), MemoryLimit::Gigabytes(12));
        assert_eq!(ten.step(-1, PC_16), MemoryLimit::Gigabytes(8));
        let large = MemoryLimit::Gigabytes(64);
        assert_eq!(large.step(1, PC_8), MemoryLimit::Off);
        assert_eq!(large.step(-1, PC_8), MemoryLimit::Gigabytes(8));
    }

    #[test]
    fn sizes_read_like_a_person_says_them() {
        assert_eq!(in_words(740 * MIB), "740 MB");
        assert_eq!(in_words(7 * GIB), "7 GB");
        assert_eq!(in_words(1434 * MIB), "1.4 GB");
        assert_eq!(in_words(7 * GIB + 3 * MIB), "7 GB");
        assert_eq!(in_words(24 * GIB - 10 * MIB), "24 GB");
    }
}
