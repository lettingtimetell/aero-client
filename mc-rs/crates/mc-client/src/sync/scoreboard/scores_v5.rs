//! The scoreboard's order of tied scores in a 1.7.10 session.

use super::Scoreboard;

impl Scoreboard {
    /// Every score under `objective`, ascending by points alone: java17
    /// `Scoreboard.getSortedScores` (`scoreboard/Scoreboard.java:79-97`).
    ///
    /// java17's `Score.scoreComparator` (`scoreboard/Score.java:8-19`) compares the points and
    /// nothing else, and `getSortedScores` sorts a list filled from the player map's values with
    /// the stable `Collections.sort`, so tied scores keep that `HashMap`'s order, the player order
    /// [`Self::sorted_scores`] also falls back on. java18's comparator puts a name order first.
    #[must_use]
    pub fn sorted_scores_v5(&self, objective: &str) -> Vec<(&str, i32)> {
        // Collected in any order: the comparator below is total, as in `sorted_scores`.
        let mut out: Vec<(&str, i32)> = self
            .scores
            .iter()
            .filter_map(|(player, row)| row.get(objective).map(|points| (player.as_str(), *points)))
            .collect();
        out.sort_by(|(a_name, a), (b_name, b)| {
            a.cmp(b)
                .then_with(|| self.player_order.compare(a_name, b_name))
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use mc_protocol::play::s2c::{
        DisplayScoreboard, ScoreboardObjective, ScoreboardObjectiveMode, ScoreboardRenderType,
        UpdateScore, UpdateScoreAction,
    };

    use super::*;
    use crate::sync::event::ScoreboardEvent;

    /// A new board with the objective `kills` in the sidebar, then `scores` in order: a name
    /// with points sets that score (`getValueFromObjective(..).setScorePoints`), a name with
    /// `None` is the S3C that removes the player from every objective.
    fn board(scores: &[(&str, Option<i32>)]) -> Scoreboard {
        let mut board = Scoreboard::new();
        board.apply(&ScoreboardEvent::Objective(ScoreboardObjective {
            objective_name: "kills".to_owned(),
            mode: ScoreboardObjectiveMode::Create {
                display_name: "Kills".to_owned(),
                render_type: ScoreboardRenderType::Integer,
            },
        }));
        board.apply(&ScoreboardEvent::Display(DisplayScoreboard {
            position: 1,
            objective_name: "kills".to_owned(),
        }));
        for &(player, points) in scores {
            let (objective_name, action) = match points {
                Some(value) => ("kills", UpdateScoreAction::Change { value }),
                None => ("", UpdateScoreAction::Remove),
            };
            board.apply(&ScoreboardEvent::Score(UpdateScore {
                player_name: player.to_owned(),
                objective_name: objective_name.to_owned(),
                action,
            }));
        }
        board
    }

    fn rows(sorted: Vec<(&str, i32)>) -> String {
        let names: Vec<&str> = sorted.into_iter().map(|(name, _)| name).collect();
        names.join(" ")
    }

    /// java17 `Scoreboard.getSortedScores` of the real 1.7.10 classes, scores set in the same
    /// order on a new board (bottom row first). The first sets also carry java18's order, which
    /// `sorted_scores` keeps: its name tie-break is the difference.
    #[test]
    fn tied_scores_keep_the_player_maps_order() {
        type Scores = Vec<(&'static str, Option<i32>)>;
        let tied = |names: &[&'static str]| -> Scores {
            names.iter().map(|name| (*name, Some(0))).collect()
        };
        // (the scores in the order they are set, java17's rows, java18's rows)
        let cases: Vec<(Scores, &str, Option<&str>)> = vec![
            (
                tied(&["Alice", "Bob", "Carol", "Dave", "Eve"]),
                "Bob Eve Alice Carol Dave",
                Some("Eve Dave Carol Bob Alice"),
            ),
            (
                tied(&["Steve", "Alex", "Notch", "jeb_", "Dinnerbone"]),
                "Alex Steve Dinnerbone Notch jeb_",
                Some("Steve Notch jeb_ Dinnerbone Alex"),
            ),
            (
                tied(&["Red_1", "Blue_2", "Green_3", "Gold_4"]),
                "Red_1 Gold_4 Blue_2 Green_3",
                Some("Red_1 Green_3 Gold_4 Blue_2"),
            ),
            (
                vec![
                    ("Alice", Some(3)),
                    ("Bob", Some(1)),
                    ("Carol", Some(3)),
                    ("Dave", Some(1)),
                    ("Eve", Some(2)),
                    ("Frank", Some(3)),
                    ("Grace", Some(1)),
                ],
                "Bob Grace Dave Eve Alice Carol Frank",
                Some("Grace Dave Bob Eve Frank Carol Alice"),
            ),
            (
                vec![
                    ("zed", Some(5)),
                    ("Zed", Some(5)),
                    ("alpha", Some(5)),
                    ("ALPHA", Some(5)),
                    ("Beta", Some(2)),
                    ("beta", Some(2)),
                ],
                "beta Beta alpha zed Zed ALPHA",
                Some("beta Beta zed Zed alpha ALPHA"),
            ),
            // Fourteen: the player map doubles its table at the thirteenth.
            (
                tied(&[
                    "Alpha", "Bravo", "Charlie", "Delta", "Echo", "Foxtrot", "Golf", "Hotel",
                    "India", "Juliet", "Kilo", "Lima", "Mike", "November",
                ]),
                "Kilo Golf Echo India Mike Delta Lima Charlie Alpha Bravo Foxtrot Juliet Hotel \
                 November",
                Some(
                    "November Mike Lima Kilo Juliet India Hotel Golf Foxtrot Echo Delta Charlie \
                     Bravo Alpha",
                ),
            ),
            // Equal `String.hashCode`s (`Aa`, `BB`, `C#`; the four-letter ones) share a bucket
            // and keep their arrival order in it.
            (
                tied(&["Aa", "BB", "AaAa", "AaBB", "BBAa", "BBBB", "C#", "Bb"]),
                "Aa BB C# Bb AaAa AaBB BBAa BBBB",
                None,
            ),
            // A removal (S3C with no objective) and a re-add.
            (
                vec![
                    ("A", Some(0)),
                    ("B", Some(0)),
                    ("C", Some(0)),
                    ("D", Some(0)),
                    ("E", Some(0)),
                    ("C", None),
                    ("F", Some(0)),
                    ("C", Some(0)),
                ],
                "A B C D E F",
                None,
            ),
            // Names hashed as Java does, by UTF-16 unit (a surrogate pair for the emoji).
            (
                tied(&[
                    "\u{a7}aAlice",
                    "\u{a7}bBob",
                    "\u{a7}cCarol",
                    "\u{dc}n\u{ef}c\u{f6}d\u{e9}",
                    "\u{540d}\u{524d}",
                    "\u{1f600}x",
                    "\u{df}",
                    "\u{130}stanbul",
                ]),
                "\u{1f600}x \u{a7}bBob \u{130}stanbul \u{540d}\u{524d} \u{a7}aAlice \u{a7}cCarol \
                 \u{dc}n\u{ef}c\u{f6}d\u{e9} \u{df}",
                None,
            ),
        ];
        for (scores, java17, java18) in cases {
            let board = board(&scores);
            assert_eq!(rows(board.sorted_scores_v5("kills")), java17);
            if let Some(java18) = java18 {
                assert_eq!(rows(board.sorted_scores("kills")), java18, "1.8.9");
            }
        }
    }
}
