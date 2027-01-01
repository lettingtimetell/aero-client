//! How much one bake may take from a pack's models.
//!
//! What a bake takes is told by a pack's models, not by the size of its files. Each limit here is
//! dozens of times what the 1.8.9 assets take (given beside it), and several times what a pack of
//! detailed 3D models takes. A pack over a total fails the bake like one whose textures do not fit
//! the atlas: the packs are dropped for the default ones.

use std::collections::HashMap;

use super::blockmodel::ResolvedModel;
use super::blockstate::BlockStateJson;
use super::BakedModel;
use crate::{AssetError, ResourceLocation, ResourceManager};

/// The largest model file that is read (vanilla: 9 KiB).
const MAX_MODEL_BYTES: u64 = 4 << 20;

/// The largest blockstate file that is read (vanilla: 23 KiB).
pub(super) const MAX_BLOCKSTATE_BYTES: u64 = 1 << 20;

/// The most boxes one model may have (vanilla: 14). Every block drawn with it adds its quads to
/// the chunk section's mesh.
pub(super) const MAX_MODEL_ELEMENTS: usize = 16_384;

/// The model JSON one pass over a pack may read, parents counted each time they are read.
const MODEL_JSON_BYTES: u64 = 256 << 20;

/// The boxes and texture variables of all resolved models together. They stay in memory until the
/// bake is done, at up to 1 KiB each.
const MODEL_PARTS: usize = 1 << 19;

/// The entries of all blockstate variant lists together (vanilla: 5,000).
const VARIANTS: usize = 1 << 18;

/// The quads of all baked models together, each copy counted, 88 bytes each (vanilla: 200,000).
const QUADS: usize = 8 << 20;

/// What a [`BakedModel`] without any quad takes, in quads.
const QUADS_PER_MODEL: usize = 8;

/// The model JSON that may still be read.
#[derive(Debug)]
pub(crate) struct JsonBudget {
    left: u64,
    spent: bool,
}

impl JsonBudget {
    pub(crate) fn new() -> JsonBudget {
        JsonBudget {
            left: MODEL_JSON_BYTES,
            spent: false,
        }
    }

    /// Reads a model file of at most [`MAX_MODEL_BYTES`], and of no more than is left.
    pub(super) fn load(
        &mut self,
        rm: &ResourceManager,
        location: &ResourceLocation,
    ) -> Result<Vec<u8>, AssetError> {
        let bytes = rm
            .load_within(location, MAX_MODEL_BYTES.min(self.left))
            .inspect_err(|error| {
                self.spent |=
                    self.left < MAX_MODEL_BYTES && matches!(error, AssetError::TooLarge { .. });
            })?;
        self.left -= bytes.len() as u64;
        Ok(bytes)
    }
}

/// What a bake may still take.
#[derive(Debug)]
pub(super) struct BakeBudget {
    json: JsonBudget,
    parts: usize,
    variants: usize,
    quads: usize,
}

impl BakeBudget {
    pub(super) fn new() -> BakeBudget {
        BakeBudget {
            json: JsonBudget::new(),
            parts: MODEL_PARTS,
            variants: VARIANTS,
            quads: QUADS,
        }
    }

    /// [`ResolvedModel::resolve`]: the inner error is this model's, the outer one ends the bake.
    pub(super) fn resolve(
        &mut self,
        rm: &ResourceManager,
        location: &ResourceLocation,
    ) -> Result<Result<ResolvedModel, super::ModelResolveError>, AssetError> {
        let resolved = ResolvedModel::resolve_within(rm, location, &mut self.json);
        if self.json.spent {
            return Err(over("model files"));
        }
        if let Ok(model) = &resolved {
            let textures: usize = model.texture_layers.iter().map(HashMap::len).sum();
            take(&mut self.parts, model.elements.len() + textures, "models")?;
        }
        Ok(resolved)
    }

    /// Counts a blockstate file's variants.
    pub(super) fn blockstate(&mut self, blockstate: &BlockStateJson) -> Result<(), AssetError> {
        let entries = blockstate.variants.values().map(|list| 1 + list.len());
        take(&mut self.variants, entries.sum(), "blockstate variants")
    }

    /// Counts one more copy of a baked model.
    pub(super) fn copy(&mut self, model: &BakedModel) -> Result<(), AssetError> {
        let quads =
            model.general_quads.len() + model.face_quads.iter().map(Vec::len).sum::<usize>();
        take(&mut self.quads, quads + QUADS_PER_MODEL, "baked models")
    }
}

fn take(left: &mut usize, amount: usize, what: &str) -> Result<(), AssetError> {
    *left = left.checked_sub(amount).ok_or_else(|| over(what))?;
    Ok(())
}

fn over(what: &str) -> AssetError {
    AssetError::ModelResolve {
        location: ResourceLocation::minecraft("models"),
        reason: format!("the resource packs' {what} are too large together"),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};

    use super::*;
    use crate::model::bake::{bake_all_inner, BakeExtras};

    /// A pack held in memory: `path -> text` in the `minecraft` namespace.
    struct Files(HashMap<String, String>);

    impl crate::ResourcePack for Files {
        fn open(&self, l: &ResourceLocation) -> Option<Box<dyn Read>> {
            let text = self.0.get(&l.path)?.clone();
            Some(Box::new(Cursor::new(text.into_bytes())))
        }

        fn contains(&self, l: &ResourceLocation) -> bool {
            self.0.contains_key(&l.path)
        }
    }

    const BOX: &str = r##"{"from":[0,0,0],"to":[16,16,16],"faces":{"up":{"texture":"#t"},"down":{"texture":"#t"}}}"##;

    /// A pack whose stone is one model of `boxes` two-faced boxes, listed `times` times.
    fn pack(boxes: usize, times: usize) -> ResourceManager {
        let list = vec![r#"{"model":"heavy"}"#; times].join(",");
        let mut manager = ResourceManager::new();
        manager.push_pack(Box::new(Files(HashMap::from([
            (
                "blockstates/stone.json".to_owned(),
                format!(r#"{{"variants":{{"normal":[{list}]}}}}"#),
            ),
            (
                "models/block/heavy.json".to_owned(),
                format!(
                    r#"{{"textures":{{"t":"blocks/stone"}},"elements":[{}]}}"#,
                    vec![BOX; boxes].join(",")
                ),
            ),
        ]))));
        manager
    }

    fn bake(resources: &ResourceManager, budget: BakeBudget) -> Result<(), String> {
        bake_all_inner(resources, 1024, 0, BakeExtras::default(), false, budget)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    #[test]
    fn a_bake_ends_at_each_total() {
        let resources = pack(100, 50);
        assert_eq!(bake(&resources, BakeBudget::new()), Ok(()));
        let small = |change: fn(&mut BakeBudget)| {
            let mut budget = BakeBudget::new();
            change(&mut budget);
            bake(&resources, budget).expect_err("over the total")
        };
        for (error, what) in [
            (small(|budget| budget.json.left = 5000), "model files"),
            (small(|budget| budget.parts = 100), "models"),
            (small(|budget| budget.variants = 50), "blockstate variants"),
            // One copy of the model is 200 quads, and each of its 50 entries keeps two.
            (small(|budget| budget.quads = 15_000), "baked models"),
        ] {
            assert!(
                error.contains(&format!("the resource packs' {what} are too large")),
                "{error}"
            );
        }
    }

    #[test]
    fn the_shipped_models_take_a_small_part_of_each_total() {
        let jars = std::env::var_os("MC_JARS_DIR").map_or_else(
            || std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../MCP-919-main/jars"),
            Into::into,
        );
        let mut resources = ResourceManager::new();
        resources.push_pack(Box::new(
            crate::ZipResourcePack::open(jars.join("versions/1.8.9/1.8.9.jar"))
                .expect("the 1.8.9 jar"),
        ));
        let mut budget = BakeBudget::new();
        budget.json.left /= 20;
        budget.parts /= 20;
        budget.variants /= 20;
        budget.quads /= 20;
        bake_all_inner(&resources, 2048, 4, BakeExtras::default(), false, budget)
            .expect("a twentieth of each total is enough");
    }

    #[test]
    fn a_file_over_its_own_limit_fails_alone() {
        let mut budget = BakeBudget::new();
        let too_many = pack(MAX_MODEL_ELEMENTS + 1, 1);
        let heavy = ResourceLocation::minecraft("block/heavy");
        let error = budget
            .resolve(&too_many, &heavy)
            .expect("the bake goes on")
            .expect_err("this model does not load");
        assert!(error.to_string().contains("more than 16384 elements"));
        // A blockstate file over its limit counts as missing.
        assert_eq!(bake(&pack(1, 70_000), BakeBudget::new()), Ok(()));
    }
}
