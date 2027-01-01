//! Steady per-frame CPU savings (December 2026).
//!
//! Every saving here leaves what is drawn byte for byte the same; the test named with each switch
//! proves it. The switches are environment variables read once; `=0` restores the earlier path
//! exactly. They exist to compare the two paths and to back a saving out without a rebuild.

use std::sync::OnceLock;

/// `MC_W14_CPU_FP_GLINT=0`: the held item's enchantment foil replays the baked model twice more
/// (once per foil pass), as before. On (default): both foil passes are copied from the item's own
/// base pass with only their UV and colour changed. That is bit-identical: the replay computed the
/// same positions and normals from the same quads under the same matrix (test
/// `pipeline::tests::first_person_glint_copy_matches_the_replay_bit_for_bit`).
pub const FP_GLINT_ENV: &str = "MC_W14_CPU_FP_GLINT";

/// Whether [`FP_GLINT_ENV`] is on (default). Read once.
#[must_use]
pub fn fp_glint_copy_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_on(FP_GLINT_ENV))
}

/// `MC_W14_CPU_WALK_FLAGS=0`: after a terrain walk, the draw list asks the resident-section map
/// whether each walked section is resident and has geometry, as before (a hashed probe and a read
/// of the record per section: thousands per walk on a void map). On (default): the walk grid
/// keeps both answers beside its cells, maintained wherever its cells are (tests
/// `terrain::walk_grid::tests::the_grid_stays_exact_under_random_maintenance`; debug builds
/// check every answer against the map).
pub const WALK_FLAGS_ENV: &str = "MC_W14_CPU_WALK_FLAGS";

/// Whether [`WALK_FLAGS_ENV`] is on (default). Read once.
#[must_use]
pub fn walk_flags_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_on(WALK_FLAGS_ENV))
}

/// `MC_W14_CPU_EXACT_SIGNATURE=0`: the terrain draw plans are keyed on a SipHash of the drawn
/// section list, as before. On (default): on a version that moves exactly when the list changes,
/// found by comparing the list with the previous one (cheaper than hashing it, and equal keys
/// then mean equal lists). Each layer keeps one plan, the last one, so a plan is reused exactly
/// when the list equals the one it was built for, as with the hash (tests
/// `terrain::phase::tests::air_records_are_walked_not_drawn_and_air_over_air_invalidates_nothing`
/// and `tests/s23_batching.rs` count the reuses and compare the pixels).
pub const EXACT_SIGNATURE_ENV: &str = "MC_W14_CPU_EXACT_SIGNATURE";

/// Whether [`EXACT_SIGNATURE_ENV`] is on (default). Read once.
#[must_use]
pub fn exact_signature_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_on(EXACT_SIGNATURE_ENV))
}

/// `MC_W14_CPU_FRUSTUM_MAX=0`: the terrain walk's section frustum test checks the eight corners
/// of a section against each plane, as before. On (default): one corner per plane, the one with
/// the largest value, which decides the same thing exactly (test
/// `terrain::frustum::tests::the_section_table_answers_contains_section_bit_for_bit`).
pub const FRUSTUM_MAX_ENV: &str = "MC_W14_CPU_FRUSTUM_MAX";

/// Whether [`FRUSTUM_MAX_ENV`] is on (default). Read once.
#[must_use]
pub fn frustum_max_corner_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_on(FRUSTUM_MAX_ENV))
}

/// `MC_W14_CPU_ITEM_NORMALS=0`: a baked item or block model drawn as an entity (a dropped item,
/// the held item, an item frame's item) transforms and normalises the normal of every quad, as
/// before. On (default): once per facing, since every quad with a baked facing has that facing's
/// normal; a generated item model is mostly edge quads of six facings (test
/// `entity::item::tests::face_normal_reuse_matches_the_per_quad_normal_bit_for_bit`).
pub const ITEM_NORMALS_ENV: &str = "MC_W14_CPU_ITEM_NORMALS";

/// Whether [`ITEM_NORMALS_ENV`] is on (default). Read once.
#[must_use]
pub fn item_normals_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_on(ITEM_NORMALS_ENV))
}

/// `MC_W14_CPU_QUAD_APPEND=0`: an entity push stored as indexed quads is tested and appended
/// group by group (six vertices in, four out), rolled back if a later group fails, as before. On
/// (default): every group is tested first, then all are appended in one pass, and a push without
/// per-vertex lights compares only vertices (test
/// `entity::render::nw_f1_fused_compact_tests::quad_append_tested_first_matches_per_group`).
pub const QUAD_APPEND_ENV: &str = "MC_W14_CPU_QUAD_APPEND";

/// Whether [`QUAD_APPEND_ENV`] is on (default). Read once.
#[must_use]
pub fn quad_append_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_on(QUAD_APPEND_ENV))
}

/// `MC_HAND_CORNERS=0`: the held item's faces are worked out and sent with six corners each, as
/// before. On (default): with four, drawn as the same two triangles through an index list (test
/// `pipeline::tests::first_person_glint_copy_matches_the_replay_bit_for_bit`).
pub const HAND_CORNERS_ENV: &str = "MC_HAND_CORNERS";

/// Whether [`HAND_CORNERS_ENV`] is on (default). Read once.
#[must_use]
pub fn hand_corners_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| switch_on(HAND_CORNERS_ENV))
}

/// A switch is on unless its variable is exactly `0` (surrounding whitespace ignored).
#[must_use]
pub fn switch_on(name: &str) -> bool {
    !matches!(std::env::var(name).as_deref().map(str::trim), Ok("0"))
}
