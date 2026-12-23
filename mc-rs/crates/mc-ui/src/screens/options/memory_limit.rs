//! The Memory Limit option on Video Settings: Auto, a fixed size or Off.
//!
//! The setting is `GameSettings::memory_limit` (`memoryLimit` in `options.txt`) and applies at
//! once. What the option shows besides it comes from the running session
//! ([`MemoryLimitStatus`]): the PC's memory, what Auto allows on it and what the game uses.

use mc_render::memory_limit::{in_words, MemoryLimit};

/// The running session's side of the Memory Limit option, from the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryLimitStatus {
    /// The PC's memory, in bytes.
    pub ram: u64,
    /// What Auto allows in this session, in bytes.
    pub auto: u64,
    /// What the game used when the screen opened, in bytes; `None` when the system does not say.
    pub used: Option<u64>,
}

impl MemoryLimitStatus {
    /// The limit `setting` stands for here, in bytes; `None` when it is off.
    fn limit(&self, setting: MemoryLimit) -> Option<u64> {
        match setting {
            MemoryLimit::Auto => Some(self.auto),
            other => other.bytes(self.ram),
        }
    }
}

/// The option's label: "Memory Limit: Auto (24 GB)", "Memory Limit: 8 GB", "Memory Limit: Off".
#[must_use]
pub fn label(setting: MemoryLimit, status: &MemoryLimitStatus) -> String {
    match setting {
        MemoryLimit::Auto => format!("Memory Limit: Auto ({})", in_words(status.auto)),
        other => format!("Memory Limit: {}", other.label()),
    }
}

/// The option's tooltip, one line each.
#[must_use]
pub fn tooltip(setting: MemoryLimit, status: &MemoryLimitStatus) -> Vec<String> {
    let mut lines = vec![
        "How much of your PC's memory the game may use.".to_owned(),
        "If something ever goes wrong and the memory fills up,".to_owned(),
        "you leave the world with a message before your PC".to_owned(),
        "runs out of it.".to_owned(),
    ];
    if let Some(used) = status.used {
        lines.push(format!(
            "In use now: {} (your PC has {})",
            in_words(used),
            in_words(status.ram.next_multiple_of(mc_render::memory_limit::GIB))
        ));
    }
    match (status.limit(setting), status.used) {
        (None, _) => lines.push("Off: a memory fault could slow down or crash your PC.".to_owned()),
        (Some(limit), Some(used)) if used >= limit => {
            lines.push("The game already uses more than this limit.".to_owned());
        }
        _ => {}
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_render::memory_limit::{GIB, MIB};

    const STATUS: MemoryLimitStatus = MemoryLimitStatus {
        ram: 34_124_537_856,
        auto: 24 * GIB,
        used: Some(1434 * MIB),
    };

    #[test]
    fn the_label_says_what_auto_allows() {
        assert_eq!(
            label(MemoryLimit::Auto, &STATUS),
            "Memory Limit: Auto (24 GB)"
        );
        assert_eq!(
            label(MemoryLimit::Gigabytes(8), &STATUS),
            "Memory Limit: 8 GB"
        );
        assert_eq!(label(MemoryLimit::Off, &STATUS), "Memory Limit: Off");
    }

    /// The use now is always there when the system says it; a limit below it and Off add a line.
    #[test]
    fn the_tooltip_names_the_use_and_what_off_means() {
        let auto = tooltip(MemoryLimit::Auto, &STATUS);
        assert_eq!(
            auto.last().map(String::as_str),
            Some("In use now: 1.4 GB (your PC has 32 GB)")
        );
        let small = tooltip(MemoryLimit::Gigabytes(1), &STATUS);
        assert_eq!(
            small.last().map(String::as_str),
            Some("The game already uses more than this limit.")
        );
        let off = tooltip(MemoryLimit::Off, &STATUS);
        assert_eq!(
            off.last().map(String::as_str),
            Some("Off: a memory fault could slow down or crash your PC.")
        );
        let unknown = MemoryLimitStatus {
            used: None,
            ..STATUS
        };
        assert_eq!(tooltip(MemoryLimit::Auto, &unknown).len(), auto.len() - 1);
        for lines in [auto, small, off] {
            for line in lines {
                assert!(line.len() <= 56, "{line:?} is too long for a tooltip");
            }
        }
    }
}
