//! Custom item textures, baked: a replacement model for each (item rule, item model variant)
//! the rule changes.
//!
//! The rules come from [`crate::cit`]. Every texture they draw is stitched into the item atlas
//! with the vanilla ones, and every replacement model is baked once per bake, so drawing a
//! retextured item is a rule match plus a map lookup ([`super::item_model_for_stack`]).
//!
//! Equal replacements are baked once and shared: a pack model file whoever uses it, a whole-icon
//! texture per set of display transforms, a vanilla model with the same textures swapped. What
//! one bake may build is bounded ([`LIMITS`]); past that, the lower-ranked rules draw vanilla
//! items, with one warning.
//!
//! What a rule replaces, per vanilla item model variant (`bow`, `bow_pulling_0`, `dye_black`):
//!
//! * `model.<variant>` or `model`: the whole model, a JSON file in the pack. Its texture values
//!   may be relative to the file (`./name`) or name any texture in the pack.
//! * `texture.<name>`: the layer (or face) whose vanilla texture file is called `name`. The
//!   other layers take the rule's `texture` if it has one, else stay vanilla; every layer keeps
//!   its tint, so a potion's coloured overlay can be swapped on its own.
//! * `texture` alone: the whole flat icon becomes that one texture, drawn untinted (the
//!   potion shortcut folders rely on this: their images are already coloured).

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use super::blockmodel::ResolvedModel;
use super::item::{item_model_key, registrations_for, texture_location};
use super::{BakedModel, ItemCameraTransforms};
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
    /// The distinct replacement models.
    models: Vec<BakedModel>,
    /// How many quads `models` hold together.
    quads: usize,
    /// `(rule index << 32) | item model key` -> the index in `models` of the model drawn instead.
    slots: HashMap<u64, u32>,
    /// Armor rule index -> its worn-armor textures, as entity texture keys.
    armor: HashMap<u32, ArmorTextures>,
}

/// Upper bounds on what one bake's custom item textures build.
#[derive(Debug, Clone, Copy)]
struct Limits {
    /// Distinct replacement models.
    models: usize,
    /// Quads across all of them (a quad is 88 bytes).
    quads: usize,
    /// (rule, item model) pairs that draw a replacement.
    slots: usize,
}

/// What one bake may build: about 180 MiB of quads at most. A large real pack makes one model
/// of a few hundred quads per rule, and has at most 4,096 rules.
const LIMITS: Limits = Limits {
    models: 16_384,
    quads: 2 << 20,
    slots: 1 << 18,
};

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
        let index = *self.slots.get(&table_key(rule, key))?;
        self.models.get(index as usize)
    }

    /// How many distinct replacement models were baked.
    #[must_use]
    pub fn model_count(&self) -> usize {
        self.models.len()
    }

    /// How many quads the replacement models hold together.
    #[must_use]
    pub fn quad_count(&self) -> usize {
        self.quads
    }

    /// How many (rule, item model) pairs draw a replacement model.
    #[must_use]
    pub fn slot_count(&self) -> usize {
        self.slots.len()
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

/// What a replacement model is made from. Equal sources make equal models, so each is baked once.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ModelSource {
    /// A pack's model file, whichever rules and items use it.
    Custom(ResourceLocation),
    /// The whole flat icon as one texture, with a vanilla model's display transforms (as bits).
    Icon(ResourceLocation, Box<[u32; 54]>),
    /// The vanilla model of an item model variant with some of its textures swapped: each
    /// `(texture value, replacement)`, sorted.
    Retextured(String, Vec<(String, ResourceLocation)>),
}

/// The replacement models of one bake, each baked once, and the (rule, item model) pairs that
/// draw them; bounded by [`Limits`].
struct Models {
    limits: Limits,
    made: HashMap<ModelSource, Option<u32>>,
    models: Vec<BakedModel>,
    quads: usize,
    slots: HashMap<u64, u32>,
    /// Set when a limit is reached: nothing more is baked or assigned after that.
    full: bool,
}

impl Models {
    fn new(limits: Limits) -> Models {
        Models {
            limits,
            made: HashMap::new(),
            models: Vec::new(),
            quads: 0,
            slots: HashMap::new(),
            full: false,
        }
    }

    /// The model `source` makes, baked by `bake` the first time; `None` for an empty one or
    /// once a limit is reached.
    fn get_or_bake(
        &mut self,
        source: ModelSource,
        bake: impl FnOnce(&ModelSource) -> Option<BakedModel>,
    ) -> Option<u32> {
        if let Some(made) = self.made.get(&source) {
            return *made;
        }
        if self.full {
            return None;
        }
        let made = bake(&source)
            .filter(|model| !model.is_empty())
            .and_then(|model| {
                let quads = quad_count(&model);
                if self.models.len() >= self.limits.models || self.quads + quads > self.limits.quads
                {
                    self.full = true;
                    return None;
                }
                self.quads += quads;
                self.models.push(model);
                Some(self.models.len() as u32 - 1)
            });
        if !self.full {
            self.made.insert(source, made);
        }
        made
    }

    /// Draw model `model` for the (rule, item model) pair `key`, if the limit allows.
    fn assign(&mut self, key: u64, model: u32) {
        if self.slots.len() >= self.limits.slots {
            self.full = true;
            return;
        }
        self.slots.insert(key, model);
    }
}

fn quad_count(model: &BakedModel) -> usize {
    model.general_quads.len() + model.face_quads.iter().map(Vec::len).sum::<usize>()
}

/// Display transforms as bits, to tell equal ones apart in a hash key.
fn transform_bits(transforms: &ItemCameraTransforms) -> Box<[u32; 54]> {
    let mut out = [0; 54];
    let all = [
        &transforms.third_person,
        &transforms.first_person,
        &transforms.head,
        &transforms.gui,
        &transforms.ground,
        &transforms.fixed,
    ];
    let values = all.iter().flat_map(|transform| {
        transform
            .rotation
            .iter()
            .chain(&transform.translation)
            .chain(&transform.scale)
    });
    for (slot, value) in out.iter_mut().zip(values) {
        *slot = value.to_bits();
    }
    Box::new(out)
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
    build_within(rm, rules, sprites, missing_uv, LIMITS)
}

fn build_within(
    rm: &ResourceManager,
    rules: CitRules,
    sprites: &HashMap<ResourceLocation, Sprite>,
    missing_uv: UvRect,
    limits: Limits,
) -> CitTable {
    let armor = rules
        .rules()
        .iter()
        .enumerate()
        .filter(|(_, rule)| rule.kind == CitKind::Armor)
        .map(|(index, rule)| (index as u32, ArmorTextures::new(rule)))
        .collect();
    let mut models = Models::new(limits);
    let mut vanilla: HashMap<String, Option<ResolvedModel>> = HashMap::new();
    let has = |location: &ResourceLocation| sprites.contains_key(location);
    // Best rules first, so the limits leave out the ones that would rarely be drawn.
    let mut order: Vec<u32> = (0..rules.rules().len() as u32)
        .filter(|&index| rules.rule(index).kind == CitKind::Item)
        .collect();
    order.sort_by(|&a, &b| crate::cit::rank(rules.rule(a), rules.rule(b)));
    'rules: for index in order {
        let rule = rules.rule(index);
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
            if models.full {
                break 'rules;
            }
            let made = if let Some(location) = rule.model_for(&variant) {
                models.get_or_bake(ModelSource::Custom(location.clone()), |_| {
                    bake_custom(rm, location, sprites, missing_uv)
                })
            } else {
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
                let swaps = swaps(rule, resolved);
                let generated = matches!(
                    resolved.builtin.as_deref(),
                    Some("generated" | "compass" | "clock")
                );
                if !swaps.is_empty() {
                    models.get_or_bake(ModelSource::Retextured(variant, swaps), |source| {
                        let ModelSource::Retextured(_, swaps) = source else {
                            return None;
                        };
                        retexture(resolved, swaps, sprites, missing_uv)
                    })
                } else if let (true, Some(texture)) = (generated, rule.texture.as_ref()) {
                    let source =
                        ModelSource::Icon(texture.clone(), transform_bits(&resolved.transforms));
                    models.get_or_bake(source, |_| icon(texture, resolved, sprites, missing_uv))
                } else {
                    continue;
                }
            };
            if let Some(model) = made {
                models.assign(table_key(index, item_model_key(item, metadata)), model);
            }
        }
    }
    if models.full {
        tracing::warn!(
            models = models.models.len(),
            quads = models.quads,
            slots = models.slots.len(),
            "custom item textures: the packs' replacement models reached their limit; the \
             lower-ranked rules draw vanilla items"
        );
    }
    tracing::info!(
        rules = rules.rules().len(),
        models = models.models.len(),
        quads = models.quads,
        slots = models.slots.len(),
        "custom item textures baked"
    );
    CitTable {
        rules,
        models: models.models,
        quads: models.quads,
        slots: models.slots,
        armor,
    }
}

/// A pack's model file, baked; its texture values are resolved once each.
fn bake_custom(
    rm: &ResourceManager,
    location: &ResourceLocation,
    sprites: &HashMap<ResourceLocation, Sprite>,
    missing_uv: UvRect,
) -> Option<BakedModel> {
    let model = load_custom_model(rm, location)?;
    let resolved: RefCell<HashMap<String, Option<ResourceLocation>>> = RefCell::default();
    let face = |value: &str| {
        if let Some(found) = resolved.borrow().get(value) {
            return found.clone();
        }
        let found = custom_model_texture(rm, &model.dir, value);
        resolved
            .borrow_mut()
            .insert(value.to_owned(), found.clone());
        found
    };
    let baked = super::bake::bake_item_model_with(
        &model.resolved,
        sprites,
        missing_uv,
        &|layer, value| (face(value), layer as i32),
        &face,
    );
    (!baked.is_empty()).then_some(baked)
}

/// The textures of `resolved` that `rule` swaps: each texture value and its replacement, sorted.
/// Empty unless one of them has a `texture.<name>`; then the others take the rule's generic
/// `texture`, when it has one, and stay vanilla otherwise.
fn swaps(rule: &CitRule, resolved: &ResolvedModel) -> Vec<(String, ResourceLocation)> {
    let values = model_texture_values(resolved);
    let named = |value: &str| {
        let name = basename(value);
        rule.textures
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, location)| location)
    };
    if !values.iter().any(|value| named(value).is_some()) {
        return Vec::new();
    }
    let mut out: Vec<(String, ResourceLocation)> = values
        .into_iter()
        .filter_map(|value| {
            named(value)
                .or(rule.texture.as_ref())
                .map(|location| (value.to_owned(), location.clone()))
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// A vanilla item model with `swaps` made; its other textures and every layer's tint stay.
fn retexture(
    resolved: &ResolvedModel,
    swaps: &[(String, ResourceLocation)],
    sprites: &HashMap<ResourceLocation, Sprite>,
    missing_uv: UvRect,
) -> Option<BakedModel> {
    let swapped = |value: &str| {
        swaps
            .iter()
            .find(|(from, _)| from == value)
            .map(|(_, to)| to.clone())
            .or_else(|| texture_location(value))
    };
    let baked = super::bake::bake_item_model_with(
        resolved,
        sprites,
        missing_uv,
        &|layer, value| (swapped(value), layer as i32),
        &swapped,
    );
    (!baked.is_empty()).then_some(baked)
}

/// The whole flat icon `texture`, untinted, with `resolved`'s display transforms.
fn icon(
    texture: &ResourceLocation,
    resolved: &ResolvedModel,
    sprites: &HashMap<ResourceLocation, Sprite>,
    missing_uv: UvRect,
) -> Option<BakedModel> {
    let single = HashMap::from([("layer0".to_owned(), texture.to_string())]);
    let mut model =
        super::item::expand_builtin_generated_with(&single, sprites, missing_uv, &|_, _| {
            (Some(texture.clone()), -1)
        });
    model.transforms = resolved.transforms;
    (!model.is_empty()).then_some(model)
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

    fn one_rule(text: &str) -> CitRule {
        let rules = CitRules::from_texts(&[("optifine/cit/a.properties", text)]);
        assert_eq!(rules.rules().len(), 1, "{text}");
        rules.rules()[0].clone()
    }

    fn cit(path: &str) -> ResourceLocation {
        ResourceLocation::minecraft(format!("optifine/cit/{path}"))
    }

    #[test]
    fn layers_without_a_named_texture_take_the_generic_one() {
        let potion = ResolvedModel {
            builtin: Some("generated".to_owned()),
            textures: HashMap::from([
                ("layer0".to_owned(), "items/potion_overlay".to_owned()),
                (
                    "layer1".to_owned(),
                    "items/potion_bottle_drinkable".to_owned(),
                ),
            ]),
            ..ResolvedModel::default()
        };
        let swapped = |text: &str| swaps(&one_rule(text), &potion);
        assert_eq!(
            swapped("items=potion\ntexture.potion_overlay=over\ntexture=all\n"),
            vec![
                ("items/potion_bottle_drinkable".to_owned(), cit("all")),
                ("items/potion_overlay".to_owned(), cit("over")),
            ]
        );
        // No generic texture (here every file exists, so take away the one named like the
        // rule file): the other layers stay vanilla.
        let mut rule = one_rule("items=potion\ntexture.potion_overlay=over\n");
        assert_eq!(rule.texture, Some(cit("a")));
        rule.texture = None;
        assert_eq!(
            swaps(&rule, &potion),
            vec![("items/potion_overlay".to_owned(), cit("over"))]
        );
        // No layer named: the whole icon becomes the generic texture instead.
        assert_eq!(swapped("items=potion\ntexture=all\n"), Vec::new());
        assert_eq!(
            swapped("items=potion\ntexture.bow_pulling_0=pull\ntexture=all\n"),
            Vec::new()
        );
    }

    #[test]
    fn an_armor_rule_may_have_only_a_generic_texture() {
        let rule = one_rule("type=armor\nitems=diamond_chestplate\ntexture=all\n");
        let textures = ArmorTextures::new(&rule);
        for sheet in ["diamond_layer_1", "diamond_layer_2"] {
            assert_eq!(
                textures.for_sheet(sheet),
                Some("minecraft:optifine/cit/all.png")
            );
        }
        let rule = one_rule(
            "type=armor\nitems=diamond_chestplate\ntexture=all\ntexture.diamond_layer_2=inner\n",
        );
        let textures = ArmorTextures::new(&rule);
        assert_eq!(
            textures.for_sheet("diamond_layer_1"),
            Some("minecraft:optifine/cit/all.png")
        );
        assert_eq!(
            textures.for_sheet("diamond_layer_2"),
            Some("minecraft:optifine/cit/inner.png")
        );
    }

    #[test]
    fn table_keys_do_not_collide_across_rules() {
        assert_ne!(table_key(1, 5), table_key(0, 5));
        assert_ne!(table_key(0, u32::MAX), table_key(1, 0));
    }

    fn model_of(quads: usize) -> BakedModel {
        let quad = super::super::BakedQuad {
            verts: [super::super::Vertex::default(); 4],
            face: None,
            shade_face: None,
            tint_index: None,
            shade: false,
        };
        BakedModel {
            general_quads: vec![quad; quads],
            ..BakedModel::default()
        }
    }

    fn custom(name: &str) -> ModelSource {
        ModelSource::Custom(ResourceLocation::minecraft(name.to_owned()))
    }

    #[test]
    fn an_equal_source_is_baked_once() {
        let mut models = Models::new(LIMITS);
        let bakes = std::cell::Cell::new(0);
        let bake = |_: &ModelSource| {
            bakes.set(bakes.get() + 1);
            Some(model_of(2))
        };
        let first = models.get_or_bake(custom("a"), bake);
        let again = models.get_or_bake(custom("a"), bake);
        let other = models.get_or_bake(custom("b"), bake);
        assert_eq!((first, again, other), (Some(0), Some(0), Some(1)));
        assert_eq!(bakes.get(), 2);
        assert_eq!(models.quads, 4);
        // An empty model is remembered as none, and costs nothing.
        assert_eq!(models.get_or_bake(custom("c"), |_| Some(model_of(0))), None);
        assert_eq!(models.models.len(), 2);
        assert!(!models.full);
    }

    #[test]
    fn the_quad_limit_stops_the_bake() {
        let limits = Limits { quads: 5, ..LIMITS };
        let mut models = Models::new(limits);
        assert_eq!(
            models.get_or_bake(custom("a"), |_| Some(model_of(3))),
            Some(0)
        );
        assert_eq!(models.get_or_bake(custom("b"), |_| Some(model_of(3))), None);
        assert!(models.full);
        assert_eq!(
            models.get_or_bake(custom("c"), |_| Some(model_of(1))),
            None,
            "nothing more is baked once a limit is reached"
        );
        assert_eq!(models.get_or_bake(custom("a"), |_| None), Some(0));
        assert_eq!(models.quads, 3);
    }

    #[test]
    fn the_model_and_slot_limits_stop_the_bake() {
        let mut models = Models::new(Limits {
            models: 1,
            ..LIMITS
        });
        assert_eq!(
            models.get_or_bake(custom("a"), |_| Some(model_of(1))),
            Some(0)
        );
        assert_eq!(models.get_or_bake(custom("b"), |_| Some(model_of(1))), None);
        assert!(models.full);

        let mut models = Models::new(Limits { slots: 2, ..LIMITS });
        for key in 0..3 {
            models.assign(key, 0);
        }
        assert_eq!(models.slots.len(), 2);
        assert!(models.full);
    }

    #[test]
    fn display_transforms_tell_icons_apart() {
        let plain = ItemCameraTransforms::default();
        let mut held = plain;
        held.first_person.rotation[1] = -135.0;
        assert_eq!(transform_bits(&plain), transform_bits(&plain));
        assert_ne!(transform_bits(&plain), transform_bits(&held));
    }
}
