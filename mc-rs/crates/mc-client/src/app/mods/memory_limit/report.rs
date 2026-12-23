//! What the log says about the memory when a step of the memory limit is taken: enough to find the
//! cause of a leak from a player's log alone.

use mc_render::memory_limit::look::Look;
use mc_render::memory_limit::{in_words, MIB};
use mc_render::w21_mr::GraphicsUse;

/// The kinds of graphics resources named one by one, from this size on; the rest is one line.
const LABELS: usize = 12;
const NAMED: u64 = MIB;

/// The report's lines: the game's memory, the PC's, and what holds the graphics memory.
pub(super) fn lines(look: &Look, limit: u64, graphics: Option<&GraphicsUse>) -> Vec<String> {
    let mut lines = vec![format!(
        "in use {} of {}: {} committed, {} of it in RAM{}",
        in_words(look.used()),
        in_words(limit),
        in_words(look.committed),
        in_words(look.resident),
        look.graphics.map_or_else(String::new, |graphics| {
            let place = if graphics.card == 0 {
                "in the PC's memory"
            } else {
                "on the card"
            };
            format!(
                "; graphics memory {} {place} (Windows allows {}) and {} shared",
                in_words(graphics.used),
                in_words(graphics.budget),
                in_words(graphics.shared)
            )
        })
    )];
    if let Some(pc) = look.pc {
        let committed = if pc.commit_limit == 0 {
            String::new()
        } else {
            format!(
                "; all programs have committed {} of {}",
                in_words(pc.committed),
                in_words(pc.commit_limit)
            )
        };
        let more = if pc.can_commit == u64::MAX {
            String::new()
        } else {
            format!(" and can commit {} more", in_words(pc.can_commit))
        };
        lines.push(format!(
            "the PC: {} of RAM, {} free{committed}{more}",
            in_words(pc.ram),
            in_words(pc.ram_free)
        ));
    }
    let Some(graphics) = graphics else {
        return lines;
    };
    lines.push(format!(
        "graphics resources: {} in use, {} taken from the system",
        in_words(graphics.allocated),
        in_words(graphics.reserved)
    ));
    // The largest come first.
    let named = graphics
        .labels
        .iter()
        .take(LABELS)
        .take_while(|(_, bytes, _)| *bytes >= NAMED)
        .count();
    let (named, rest) = graphics.labels.split_at(named);
    for (label, bytes, count) in named {
        lines.push(format!("  {} in {count}: {label}", in_words(*bytes)));
    }
    let (bytes, count) = rest
        .iter()
        .fold((0_u64, 0_u64), |(bytes, count), (_, more, some)| {
            (bytes + more, count + u64::from(*some))
        });
    if count > 0 {
        lines.push(format!("  {} in {count}: others", in_words(bytes)));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use mc_render::memory_limit::look::{Graphics, Pc};
    use mc_render::memory_limit::GIB;

    #[test]
    fn a_report_names_what_holds_the_memory() {
        let look = Look {
            committed: 21 * GIB,
            resident: 2 * GIB,
            graphics: Some(Graphics {
                used: GIB,
                budget: 7 * GIB,
                shared: 20 * MIB,
                card: 8 * GIB,
            }),
            pc: Some(Pc {
                ram: 16 * GIB,
                ram_free: 3 * GIB,
                committed: 30 * GIB,
                commit_limit: 32 * GIB,
                can_commit: 40 * GIB,
            }),
        };
        let mut labels = vec![("Unlabeled buffer".to_owned(), 19 * GIB, 311_296)];
        labels.extend((0..13).map(|index| (format!("Texture {index}"), 10 * MIB, 2)));
        let graphics = GraphicsUse {
            allocated: 20 * GIB,
            reserved: 20 * GIB,
            labels,
        };
        let lines = lines(&look, 12 * GIB, Some(&graphics));
        assert_eq!(
            lines[0],
            "in use 20 GB of 12 GB: 21 GB committed, 2 GB of it in RAM; graphics memory 1 GB on \
             the card (Windows allows 7 GB) and 20 MB shared"
        );
        assert_eq!(
            lines[1],
            "the PC: 16 GB of RAM, 3 GB free; all programs have committed 30 GB of 32 GB and can \
             commit 40 GB more"
        );
        assert_eq!(lines[3], "  19 GB in 311296: Unlabeled buffer");
        assert_eq!(lines.len(), 3 + LABELS + 1);
        assert_eq!(lines.last().unwrap(), "  20 MB in 4: others");
    }

    /// Small things are one line together.
    #[test]
    fn a_report_does_not_list_what_is_next_to_nothing() {
        let look = Look {
            committed: 2 * GIB,
            resident: GIB,
            graphics: None,
            pc: None,
        };
        let graphics = GraphicsUse {
            allocated: 131 * MIB,
            reserved: 256 * MIB,
            labels: vec![
                ("Terrain".to_owned(), 128 * MIB, 1),
                ("Depth".to_owned(), MIB, 1),
                ("Vertices".to_owned(), MIB - 1, 3),
                ("Uniforms".to_owned(), 256, 40),
            ],
        };
        let lines = lines(&look, 2 * GIB, Some(&graphics));
        assert_eq!(
            lines[2..],
            [
                "  128 MB in 1: Terrain",
                "  1 MB in 1: Depth",
                "  1 MB in 43: others"
            ]
        );
    }

    /// What the system does not say is left out.
    #[test]
    fn a_report_leaves_out_what_is_unknown() {
        let look = Look {
            committed: GIB,
            resident: GIB,
            graphics: None,
            pc: Some(Pc {
                ram: 8 * GIB,
                ram_free: GIB,
                can_commit: u64::MAX,
                ..Pc::default()
            }),
        };
        let lines = lines(&look, 7 * GIB, None);
        assert_eq!(
            lines[0],
            "in use 1 GB of 7 GB: 1 GB committed, 1 GB of it in RAM"
        );
        assert_eq!(lines[1], "the PC: 8 GB of RAM, 1 GB free");
        assert_eq!(lines.len(), 2);
    }
}
