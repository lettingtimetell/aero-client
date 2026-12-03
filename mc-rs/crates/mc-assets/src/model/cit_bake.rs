//! Custom item textures, baked: one replacement model per (item rule, item model variant).
//!
//! The rules come from [`crate::cit`]. Every texture they draw is stitched into the item atlas
//! with the vanilla ones, and every replacement model is baked once per bake, so drawing a
//! retextured item is a rule match plus a map lookup ([`super::item_model_for_stack`]).
//!
//! What a rule replaces, per vanilla item model variant (`bow`, `bow_pulling_0`, `dye_black`):
//!
//! * `model.<variant>` or `model`: the whole model, a JSON file in the pack. Its texture values
//!   may be relative to the file (`./name`) or name any texture in the pack.
//! * `texture.<name>`: the layer (or face) whose vanilla texture file is called `name`. The
//!   other layers stay vanilla and keep their tint, so a potion's coloured overlay can be
//!   swapped on its own.
//! * `texture` alone: the whole flat icon becomes that one texture, drawn untinted (the
//!   potion shortcut folders rely on this: their images are already coloured).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use super::blockmodel::ResolvedModel;
use super::item::{item_model_key, registrations_for, texture_location};
use super::BakedModel;
use crate::cit::{CitKind, CitRule, CitRules};
use crate::sprite::{Sprite, UvRect};
use crate::{ResourceLocation, ResourceManager};

/// Whether the lookups use the installed bake's custom item textures. A bake only has them when
/// it was asked for them, so this only needs to be `false` to hide them again without a reload.
static CUSTOM_ITEMS_SHOWN: AtomicBool = AtomicBool::new(true);

/// Show or hide the installed bake's custom item textures, without baking again.
pub fn show_custom_items(shown: bool) {
    CUSTOM_ITEMS_SHOWN.store(shown, Ordering::Relaxed);
}

/// Whether [`show_custom_items`] last asked for them (the default) and the installed bake has
/// them: what [`item_model_for_stack`] and the armor lookup go by.
#[must_use]
pub fn custom_items_table() -> Option<&'static CitTable> {
    if CUSTOM_ITEMS_SHOWN.load(Ordering::Relaxed) {
        super::bake::cit_table()
    } else {
        None
    }
}

/// The installed bake's custom item textures: the rules and their baked models.
#[derive(Debug, Default)]
pub struct CitTable {
    rules: CitRules,
    /// `(rule index << 32) | item model key` -> the model drawn instead.
    models: HashMap<u64, BakedModel>,
    /// Armor rule index -> its worn-armor textures, as entity texture keys.
    armor: HashMap<u32, ArmorTextures>,
}

/// An armor rule's textures as the keys the entity renderer loads (`namespace:path.png`), made
/// once per bake so a worn piece costs a rule match and no allocation.
#[derive(Debug, Default)]
struct ArmorTextures {
    /// `texture.<name>`: the vanilla sheet `name` (`diamond_layer_1`, `leather_layer_2_overlay`).
    named: Vec<(Box<str>, Box<str>)>,
    /// `texture`: every sheet the rule's items wear that `named` does not list.
    any: Option<Box<str>>,
}

impl ArmorTextures {
    fn new(rule: &CitRule) -> ArmorTextures {
        let key = |location: &ResourceLocation| -> Box<str> {
            format!("{}:{}.png", location.namespace, location.path).into_boxed_str()
        };
        ArmorTextures {
            named: rule
                .textures
                .iter()
                .map(|(name, location)| (name.as_str().into(), key(location)))
                .collect(),
            any: rule.texture.as_ref().map(key),
        }
    }

    fn for_sheet(&self, sheet: &str) -> Option<&str> {
        self.named
            .iter()
            .find(|(name, _)| **name == *sheet)
            .map(|(_, key)| &**key)
            .or(self.any.as_deref())
    }
}

impl CitTable {
    /// The rules, for matching a stack.
    #[must_use]
    pub fn rules(&self) -> &CitRules {
        &self.rules
    }

    /// The model rule `rule` draws instead of the item model with `key`, if it replaces it.
    #[must_use]
    pub fn model(&self, rule: u32, key: u32) -> Option<&BakedModel> {
        self.models.get(&table_key(rule, key))
    }

    /// How many replacement models were baked.
    #[must_use]
    pub fn model_count(&self) -> usize {
        self.models.len()
    }

    /// The texture a worn armor piece draws instead of the vanilla sheet `vanilla` (an entity
    /// texture path such as `textures/models/armor/diamond_layer_1.png`), if an armor rule
    /// retextures it: the rule's `texture.<sheet name>`, else its `texture`.
    #[must_use]
    pub fn armor_texture(&self, stack: &crate::cit::CitStack<'_>, vanilla: &str) -> Option<&str> {
        if !self.rules.has_rules_for(CitKind::Armor, stack.item) {
            return None;
        }
        let rule = self.rules.armor_rule(stack)?;
        let sheet = basename(vanilla);
        let sheet = sheet.strip_suffix(".png").unwrap_or(sheet);
        self.armor.get(&rule)?.for_sheet(sheet)
    }
}

/// [`CitTable::armor_texture`] against the installed bake, when custom item textures are shown.
#[must_use]
pub fn armor_texture_for_stack(
    stack: &crate::cit::CitStack<'_>,
    vanilla: &str,
) -> Option<&'static str> {
    custom_items_table()?.armor_texture(stack, vanilla)
}

fn table_key(rule: u32, key: u32) -> u64 {
    (u64::from(rule) << 32) | u64::from(key)
}

/// A file name without folder or extension: `items/potion_overlay` -> `potion_overlay`.
fn basename(value: &str) -> &str {
    let name = value.rsplit('/').next().unwrap_or(value);
    name.rsplit(':').next().unwrap_or(name)
}

/// Where a custom model's texture value `value` lives. `dir` is the model file's folder
/// (`mcpatcher/cit/sword/`).
fn custom_model_texture(rm: &ResourceManager, dir: &str, value: &str) -> Option<ResourceLocation> {
    if value == "missingno" || value.is_empty() {
        return None;
    }
    let (namespace, path) = value.split_once(':').unwrap_or(("minecraft", value));
    if namespace != "minecraft" {
        return texture_location(value);
    }
    let exists = |path: &str| rm.contains(&ResourceLocation::minecraft(format!("{path}.png")));
    let candidates: Vec<String> = match path.strip_prefix("./") {
        Some(rest) => vec![format!("{dir}{rest}")],
        None => vec![
            format!("textures/{path}"),
            path.to_owned(),
            format!("{dir}{path}"),
        ],
    };
    candidates
        .into_iter()
        .find(|candidate| !candidate.contains("..") && exists(candidate))
        .map(ResourceLocation::minecraft)
        .or_else(|| texture_location(value))
}

/// A custom model, resolved, with its folder for `./` textures.
struct CustomModel {
    resolved: ResolvedModel,
    dir: String,
}

fn load_custom_model(rm: &ResourceManager, location: &ResourceLocation) -> Option<CustomModel> {
    let file = ResourceLocation::new(
        location.namespace.clone(),
        format!("{}.json", location.path),
    );
    match ResolvedModel::resolve_file(rm, &file) {
        Ok(resolved) => Some(CustomModel {
            resolved,
            dir: location
                .path
                .rsplit_once('/')
                .map_or(String::new(), |(dir, _)| format!("{dir}/")),
        }),
        Err(error) => {
            tracing::warn!(model = %location, %error, "custom item model failed to load; ignored");
            None
        }
    }
}

/// Every texture value a resolved model draws.
fn model_texture_values(resolved: &ResolvedModel) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    match resolved.builtin.as_deref() {
        Some("generated" | "compass" | "clock") => {
            for layer in super::item::LAYERS {
                match resolved.textures.get(layer) {
                    Some(value) => out.push(value),
                    None => break,
                }
            }
        }
        _ => {
            out.push(resolved.resolve_texture("#particle"));
            for element in &resolved.elements {
                for face in element.faces.values() {
                    out.push(resolved.resolve_texture(&face.texture));
                }
            }
        }
    }
    out
}

/// The vanilla item model variants a rule can replace: `(item, metadata, variant name)`.
fn variants_for(rule: &CitRule) -> Vec<(mc_data::ItemId, u16, String)> {
    let mut out = Vec::new();
    let mut push = |props: &mc_data::ItemProps| {
        if !props.registered {
            return;
        }
        let short = props.name.strip_prefix("minecraft:").unwrap_or(props.name);
        for registration in registrations_for(short) {
            out.push((props.id, registration.metadata, registration.model));
        }
    };
    if rule.items.is_empty() {
        // A rule for every item can only swap named textures; a whole-icon `texture` or a
        // `model` for every item is not something a pack means.
        if rule.textures.is_empty() {
            return out;
        }
        mc_data::items().iter().for_each(&mut push);
    } else {
        for &item in &rule.items {
            if let Some(props) = mc_data::try_item_props(item) {
                push(props);
            }
        }
    }
    out
}

/// Every texture the item rules need in the atlas: their own textures and those their custom
/// models draw. Call before stitching.
pub(super) fn atlas_textures(rm: &ResourceManager, rules: &CitRules) -> Vec<ResourceLocation> {
    let mut out = rules.atlas_textures();
    let mut seen: std::collections::HashSet<ResourceLocation> = out.iter().cloned().collect();
    let mut models_seen = std::collections::HashSet::new();
    for rule in rules
        .rules()
        .iter()
        .filter(|rule| rule.kind == CitKind::Item)
    {
        for location in rule
            .model
            .iter()
            .chain(rule.models.iter().map(|(_, location)| location))
        {
            if !models_seen.insert(location.clone()) {
                continue;
            }
            let Some(model) = load_custom_model(rm, location) else {
                continue;
            };
            for value in model_texture_values(&model.resolved) {
                if let Some(texture) = custom_model_texture(rm, &model.dir, value) {
                    if seen.insert(texture.clone()) {
                        out.push(texture);
                    }
                }
            }
        }
    }
    out
}

/// Bake every replacement model the item rules make, against a stitched atlas's `sprites`.
/// A texture missing from `sprites` (it did not fit the atlas) leaves that rule's models out,
/// so the item stays vanilla rather than turning into the missing texture.
#[must_use]
pub(super) fn build(
    rm: &ResourceManager,
    rules: CitRules,
    sprites: &HashMap<ResourceLocation, Sprite>,
    missing_uv: UvRect,
) -> CitTable {
    let mut models = HashMap::new();
    let armor = rules
        .rules()
        .iter()
        .enumerate()
        .filter(|(_, rule)| rule.kind == CitKind::Armor)
        .map(|(index, rule)| (index as u32, ArmorTextures::new(rule)))
        .collect();
    let mut vanilla: HashMap<String, Option<ResolvedModel>> = HashMap::new();
    let mut custom: HashMap<ResourceLocation, Option<CustomModel>> = HashMap::new();
    let has = |location: &ResourceLocation| sprites.contains_key(location);
    for (index, rule) in rules.rules().iter().enumerate() {
        if rule.kind != CitKind::Item {
            continue;
        }
        let index = index as u32;
        if !rule
            .texture
            .iter()
            .chain(rule.textures.iter().map(|(_, location)| location))
            .all(has)
        {
            tracing::warn!(file = %rule.file, "custom item texture not in the atlas; rule ignored");
            continue;
        }
        for (item, metadata, variant) in variants_for(rule) {
            let key = table_key(index, item_model_key(item, metadata));
            if let Some(location) = rule.model_for(&variant) {
                let model = custom
                    .entry(location.clone())
                    .or_insert_with(|| load_custom_model(rm, location));
                if let Some(model) = model {
                    let dir = model.dir.clone();
                    let face = |value: &str| custom_model_texture(rm, &dir, value);
                    let baked = super::bake::bake_item_model_with(
                        &model.resolved,
                        sprites,
                        missing_uv,
                        &|layer, value| (face(value), layer as i32),
                        &face,
                    );
                    if !baked.is_empty() {
                        models.insert(key, baked);
                    }
                }
                continue;
            }
            let Some(resolved) = vanilla
                .entry(variant.clone())
                .or_insert_with(|| {
                    ResolvedModel::resolve(
                        rm,
                        &ResourceLocation::minecraft(format!("item/{variant}")),
                    )
                    .ok()
                })
                .as_ref()
            else {
                continue;
            };
            if let Some(baked) = retexture(rule, resolved, sprites, missing_uv) {
                models.insert(key, baked);
            }
        }
    }
    tracing::info!(
        rules = rules.rules().len(),
        models = models.len(),
        "custom item textures baked"
    );
    CitTable {
        rules,
        models,
        armor,
    }
}

/// A vanilla item model with the rule's textures swapped in, or `None` when the rule changes
/// nothing about it.
fn retexture(
    rule: &CitRule,
    resolved: &ResolvedModel,
    sprites: &HashMap<ResourceLocation, Sprite>,
    missing_uv: UvRect,
) -> Option<BakedModel> {
    let named = |value: &str| {
        let name = basename(value);
        rule.textures
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, location)| location.clone())
    };
    let generated = matches!(
        resolved.builtin.as_deref(),
        Some("generated" | "compass" | "clock")
    );
    let any_named = model_texture_values(resolved)
        .into_iter()
        .any(|value| named(value).is_some());
    let mut baked = if any_named {
        super::bake::bake_item_model_with(
            resolved,
            sprites,
            missing_uv,
            &|layer, value| {
                (
                    named(value).or_else(|| texture_location(value)),
                    layer as i32,
                )
            },
            &|value| named(value).or_else(|| texture_location(value)),
        )
    } else if let (true, Some(texture)) = (generated, rule.texture.as_ref()) {
        // The whole icon is the one texture, untinted.
        let single = HashMap::from([("layer0".to_owned(), texture.to_string())]);
        let mut model =
            super::item::expand_builtin_generated_with(&single, sprites, missing_uv, &|_, _| {
                (Some(texture.clone()), -1)
            });
        model.transforms = resolved.transforms;
        model
    } else {
        return None;
    };
    baked.transforms = resolved.transforms;
    (!baked.is_empty()).then_some(baked)
}

/// The model to draw for `stack`: its custom item texture's replacement when a rule applies,
/// else [`super::item_model_for_damage`]. `variant` is an explicit use-state variant (a
/// pulled bow's `1..=3`), as for [`super::item_model_for_variant`].
///
/// Costs one thread-local compare when custom item textures are off, and one slice lookup more
/// for an item no rule names.
#[must_use]
pub fn item_model_for_stack(
    stack: &crate::cit::CitStack<'_>,
    variant: Option<u16>,
) -> &'static BakedModel {
    if let Some(model) = custom_model(stack, variant) {
        return model;
    }
    match variant {
        Some(variant) => super::item_model_for_variant(stack.item, variant),
        None => super::item_model_for_damage(stack.item, stack.damage),
    }
}

/// [`item_model_for_stack`] with the item's live property, as [`super::item_model_override_for`].
#[must_use]
pub fn item_model_override_for_stack(
    stack: &crate::cit::CitStack<'_>,
    variant: Option<u16>,
) -> super::ItemModelOverride {
    super::ItemModelOverride {
        model: item_model_for_stack(stack, variant),
        property: super::ItemModelProperty::for_item(stack.item),
    }
}

/// The replacement model for `stack`, if a custom item texture applies to it.
fn custom_model(
    stack: &crate::cit::CitStack<'_>,
    variant: Option<u16>,
) -> Option<&'static BakedModel> {
    if !CUSTOM_ITEMS_SHOWN.load(Ordering::Relaxed) {
        return None;
    }
    let table = super::bake::cit_table()?;
    if !table.rules.has_rules_for(CitKind::Item, stack.item) {
        return None;
    }
    let rule = table.rules.item_rule(stack)?;
    let metadata = variant
        .unwrap_or_else(|| super::item::canonical_metadata(stack.item, stack.damage.max(0) as u16));
    table.model(rule, item_model_key(stack.item, metadata))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basename_drops_folders_and_namespace() {
        assert_eq!(basename("items/potion_overlay"), "potion_overlay");
        assert_eq!(basename("minecraft:items/bow_pulling_0"), "bow_pulling_0");
        assert_eq!(basename("egg"), "egg");
    }

    #[test]
    fn table_keys_do_not_collide_across_rules() {
        assert_ne!(table_key(1, 5), table_key(0, 5));
        assert_ne!(table_key(0, u32::MAX), table_key(1, 0));
    }
}
