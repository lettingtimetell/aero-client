//! A profile's `textures` property as the client uses it: players' skins and capes, and the skins
//! of player heads in the world and in inventories.
//!
//! The value is decoded exactly as vanilla decodes it, by [`mc_auth::decode_textures_payload`].
//! This module adds the client's own rule for which textures it downloads, and the one path from
//! a head's owner profile to its skin that the world's heads and the inventory's share.

use std::cell::RefCell;

use mc_render::entity::skin::{PlayerHeadTextures, TexturesPropertyMemo};
use mc_render::entity::tilepass::BuiltinSkullOwner;
use mc_render::entity::SkinModel;

/// The decoded `textures` profile property.
///
/// java: `NetworkPlayerInfo.loadPlayerTextures` hands the property to
/// `SkinManager.loadProfileTextures`, which base64-decodes it into a
/// `MinecraftProfileTexture` map keyed `SKIN`/`CAPE`; the `SKIN` entry's
/// `metadata.model` property is `"slim"` for an Alex-shaped account and absent otherwise.
///
/// The payload looks like:
/// ```json
/// {"timestamp":0,"profileId":"…","profileName":"…","textures":{
///   "SKIN":{"url":"http://textures.minecraft.net/texture/…","metadata":{"model":"slim"}},
///   "CAPE":{"url":"…"}}}
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileTextures {
    /// Where the skin PNG lives. `None` for an account that has never set one.
    pub skin_url: Option<String>,
    /// Where the cape PNG lives, for `LayerCape`.
    pub cape_url: Option<String>,
    /// Arm width, from `SKIN.metadata.model`.
    pub model: SkinModel,
}

/// Decodes a `textures` property value.
///
/// Returns `None` where vanilla has no textures for the value: authlib's `getTextures` returns an
/// empty map (Gson does not read the value as a payload, it has no `textures` map, or a texture
/// names a host outside `.minecraft.net` and `.mojang.com`), or it throws. A throw would stop
/// vanilla's render thread; here the player or head keeps its default skin, so nothing a server
/// or proxy sends can fail a frame.
///
/// Also `None` when the SKIN or the CAPE is not a URL the downloaders fetch
/// ([`mc_render::entity::skin::is_mojang_texture_url`], stricter than authlib), so such a texture
/// leaves the default skin rather than a failed fetch. Like authlib's own check, one refused
/// texture refuses the whole map. The signature gate is enforced earlier, where the tab list
/// keeps the property; RSA validation of a nonempty signature is deliberately kept at that seam
/// rather than making this parser guess.
#[must_use]
pub fn decode_textures_property(value: &str) -> Option<ProfileTextures> {
    let textures = mc_auth::decode_textures_payload(value)?;
    let decoded = ProfileTextures {
        skin_url: textures.skin.as_ref().map(|skin| skin.url.clone()),
        cape_url: textures.cape.as_ref().map(|cape| cape.url.clone()),
        // java: `MinecraftProfileTexture.getMetadata("model")`, compared against `"slim"` in
        // `AbstractClientPlayer.getSkinType`.
        model: textures
            .skin
            .as_ref()
            .and_then(|skin| skin.model.as_deref())
            .map_or(SkinModel::Classic, SkinModel::parse),
    };
    decoded
        .skin_url
        .iter()
        .chain(decoded.cape_url.iter())
        .all(|url| mc_render::entity::skin::is_mojang_texture_url(url))
        .then_some(decoded)
}

/// The owner a player head is drawn with, placed in the world or as an item in an inventory.
///
/// java: `TileEntitySkullRenderer.renderSkull` asks `SkinManager.loadSkinFromCache` for the
/// profile's textures and binds the SKIN once it is loaded; until then, or without one, the
/// default skin of the profile's UUID. `NBTUtil.readGameProfileFromNBT` keeps `Properties`
/// whether or not there is an `Id`, so a head with a name and a texture but no id (as head
/// plugins make them) still shows its texture; only its default skin comes from the name.
///
/// `textures` is the value of the profile's first `textures` property. The skin request goes
/// to [`mc_render::entity::skin::request_shared_skin`]; nothing here does I/O.
#[must_use]
pub fn player_head_owner(
    id: Option<uuid::Uuid>,
    name: &str,
    textures: Option<&str>,
) -> BuiltinSkullOwner {
    let Some(id) = id else {
        // Java's client-side legacy promotion starts with GameProfile(null, name). The renderer
        // then calls EntityPlayer.getUUID, which derives UUID.nameUUIDFromBytes from
        // `OfflinePlayer:<name>` before selecting the default Steve/Alex sheet.
        let offline_id = mc_auth::offline::offline_uuid(name);
        let fallback = SkinModel::default_for_uuid(offline_id.as_u128());
        let textures = head_textures(textures, fallback);
        if let Some((cache_key, url)) = &textures.skin {
            mc_render::entity::skin::request_shared_skin(cache_key, url, textures.model);
            return BuiltinSkullOwner::new(cache_key.as_str(), textures.model, fallback);
        }
        return BuiltinSkullOwner::legacy(name, fallback);
    };
    let fallback = SkinModel::default_for_uuid(id.as_u128());
    // java: `SkinManager.skinCacheLoader` keeps a profile's textures for 15 s after their last
    // use, keyed by id and name; the skins themselves are named by their texture hash.
    mc_render::entity::skin::player_head_textures(
        id.as_u128(),
        name,
        || head_textures(textures, fallback),
        |textures| match &textures.skin {
            Some((cache_key, url)) => {
                mc_render::entity::skin::request_shared_skin(cache_key, url, textures.model);
                BuiltinSkullOwner::new(cache_key.as_str(), textures.model, fallback)
            }
            // java: no SKIN in the textures map: `DefaultPlayerSkin.getDefaultSkin(uuid)`.
            None => BuiltinSkullOwner::new(
                format!("mc-render/entity/skin/{id}"),
                textures.model,
                fallback,
            ),
        },
    )
}

thread_local! {
    /// Every visible player head resolves its owner's textures every frame, in the world and in
    /// inventories alike. The decode is pure, so it runs once per distinct property value.
    static HEAD_TEXTURES: RefCell<TexturesPropertyMemo<Option<ProfileTextures>>> =
        RefCell::new(TexturesPropertyMemo::new());
}

/// java: `MinecraftSessionService.getTextures(profile, false)` for a head, as `skinCacheLoader`
/// caches it: the SKIN's hash-named key and URL, and the arm model. `textures` is the value of
/// the profile's first `textures` property.
fn head_textures(textures: Option<&str>, fallback: SkinModel) -> PlayerHeadTextures {
    let Some(value) = textures else {
        return PlayerHeadTextures {
            skin: None,
            model: fallback,
        };
    };
    HEAD_TEXTURES.with(|memo| {
        memo.borrow_mut()
            .with(value, decode_head_textures, |textures| {
                let model = textures
                    .as_ref()
                    .map_or(fallback, |textures| textures.model);
                let skin = textures
                    .as_ref()
                    .and_then(|textures| textures.skin_url.as_deref())
                    .and_then(|url| {
                        mc_render::entity::skin::skin_key_for_texture_url(url)
                            .map(|key| (key, url.to_owned()))
                    });
                PlayerHeadTextures { skin, model }
            })
    })
}

/// [`decode_textures_property`] for a head, logging what a head that falls back to the default
/// skin actually carries. Once per distinct value (the memo), and only the start of what the
/// server chose ([`log_preview`]).
fn decode_head_textures(value: &str) -> Option<ProfileTextures> {
    let decoded = decode_textures_property(value);
    match &decoded {
        None => mc_core::tracing::debug!(
            value = ?log_preview(value),
            bytes = value.len(),
            "player head textures value did not decode"
        ),
        Some(textures) => mc_core::tracing::debug!(
            skin = ?textures.skin_url.as_deref().map(log_preview),
            "player head textures value decoded"
        ),
    }
    decoded
}

/// Characters of a server-chosen text that a log line shows: a whole texture URL, and enough of
/// a property value to tell it apart.
const LOGGED_CHARS: usize = 128;

/// The first [`LOGGED_CHARS`] characters of `text`.
fn log_preview(text: &str) -> &str {
    let end = text
        .char_indices()
        .nth(LOGGED_CHARS)
        .map_or(text.len(), |(at, _)| at);
    &text[..end]
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;

    use super::*;

    const HEAD_URL: &str = "http://textures.minecraft.net/texture/\
                            4e5b308a1eb5caa97e5fb257b2d9e1861fdef15161d50a1f46f22315f4929";

    fn encode(payload: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(payload)
    }

    fn skin_url(value: &str) -> Option<String> {
        decode_textures_property(value).and_then(|textures| textures.skin_url)
    }

    /// java: `SkinManager.loadProfileTextures`' base64 payload.
    #[test]
    fn a_textures_property_yields_a_url_and_an_arm_width() {
        // A real profile id: authlib reads `profileId` as a UUID and throws on anything else.
        let payload = r#"{"timestamp":1,"profileId":"069a79f444e94726a5befca90e38aaf5",
            "profileName":"b","textures":{
            "SKIN":{"url":"http://textures.minecraft.net/texture/abc",
                    "metadata":{"model":"slim"}},
            "CAPE":{"url":"http://textures.minecraft.net/texture/def"}}}"#;
        let decoded = decode_textures_property(&encode(payload)).expect("valid payload");
        assert_eq!(
            decoded.skin_url.as_deref(),
            Some("http://textures.minecraft.net/texture/abc")
        );
        assert_eq!(
            decoded.cape_url.as_deref(),
            Some("http://textures.minecraft.net/texture/def")
        );
        assert_eq!(decoded.model, SkinModel::Slim);

        // No metadata at all is the classic-arm majority case, not an error.
        let plain =
            r#"{"textures":{"SKIN":{"url":"https://textures.minecraft.net/texture/plain"}}}"#;
        let decoded = decode_textures_property(&encode(plain)).unwrap();
        assert_eq!(decoded.model, SkinModel::Classic);
        assert_eq!(decoded.cape_url, None);
    }

    /// A head with unquoted keys, as head plugins write them: vanilla's lenient reader takes it.
    #[test]
    fn a_textures_property_with_unquoted_keys_still_decodes() {
        // A real server's golden head.
        let head = "e3RleHR1cmVzOntTS0lOOnt1cmw6Imh0dHA6Ly90ZXh0dXJlcy5taW5lY3JhZnQubmV0L3RleHR1\
                    cmUvNGU1YjMwOGExZWI1Y2FhOTdlNWZiMjU3YjJkOWUxODYxZmRlZjE1MTYxZDUwYTFmNDZmMjIz\
                    MTVmNDkyOSJ9fX0=";
        assert_eq!(skin_url(head).as_deref(), Some(HEAD_URL));
    }

    /// The same head with its value wrapped every 76 characters and unpadded, as plugins write it.
    #[test]
    fn a_wrapped_unpadded_textures_value_still_decodes() {
        let head = "e3RleHR1cmVzOntTS0lOOnt1cmw6Imh0dHA6Ly90ZXh0dXJlcy5taW5lY3JhZnQubmV0L3RleHR1
                    cmUvNGU1YjMwOGExZWI1Y2FhOTdlNWZiMjU3YjJkOWUxODYxZmRlZjE1MTYxZDUwYTFmNDZmMjIz
                    MTVmNDkyOSJ9fX0";
        assert_eq!(skin_url(head).as_deref(), Some(HEAD_URL));
    }

    /// Gson's lenient syntax: unquoted and single-quoted names and strings, `=` and `=>` after a
    /// name, `;` between members, and comments.
    #[test]
    fn lenient_json_decodes_as_gson_reads_it() {
        let lenient = "{a:1, b:true, c:null, d:word, e:'its', f=>2; g=x # note\n, \
                       textures={'SKIN':{url:\"http://textures.minecraft.net/texture/abc\" /* c */}}}";
        assert_eq!(
            skin_url(&encode(lenient)).as_deref(),
            Some("http://textures.minecraft.net/texture/abc")
        );
        // Not even lenient JSON.
        assert_eq!(decode_textures_property(&encode(r#"{"open"#)), None);
        assert_eq!(decode_textures_property(&encode("{a:/* open")), None);
    }

    /// commons-codec reads the URL-safe alphabet (`-` and `_`) like the standard one.
    #[test]
    fn a_url_safe_base64_value_decodes() {
        let payload =
            format!(r#"{{"profileName":"??a~~","textures":{{"SKIN":{{"url":"{HEAD_URL}"}}}}}}"#);
        let standard = encode(&payload);
        assert!(
            standard.contains('+') && standard.contains('/'),
            "{standard}"
        );
        let url_safe = standard.replace('+', "-").replace('/', "_");
        assert_eq!(skin_url(&url_safe).as_deref(), Some(HEAD_URL));
        // Both alphabets at once, too.
        let mixed = standard.replacen('+', "-", 1);
        assert_eq!(skin_url(&mixed).as_deref(), Some(HEAD_URL));
    }

    /// commons-codec stops at the first `=`, wherever it is.
    #[test]
    fn an_equals_sign_ends_the_value() {
        let value = encode(&format!(
            r#"{{"textures":{{"SKIN":{{"url":"{HEAD_URL}"}}}}}}"#
        ));
        // After the whole payload: whatever follows is ignored.
        let trailing = format!("{}={}", value.trim_end_matches('='), encode("garbage"));
        assert_eq!(skin_url(&trailing).as_deref(), Some(HEAD_URL));
        // Inside it: the JSON is cut short.
        let cut = format!("{}={}", &value[..40], &value[40..]);
        assert_eq!(decode_textures_property(&cut), None);
    }

    /// Lenient input is held to the same host rules as strict JSON.
    #[test]
    fn an_off_domain_url_in_lenient_json_is_refused() {
        for lenient in [
            "{textures:{SKIN:{url:'http://evil.example/texture/abc'}}}".to_owned(),
            format!(
                "{{textures:{{SKIN:{{url:\"{HEAD_URL}\"}},CAPE:{{url:'http://evil.example/c.png'}}}}}}"
            ),
        ] {
            assert_eq!(decode_textures_property(&encode(&lenient)), None, "{lenient}");
        }
        // Control: the same lenient spelling with Mojang's host.
        let fine = format!("{{textures:{{SKIN:{{url:'{HEAD_URL}'}}}}}}");
        assert_eq!(skin_url(&encode(&fine)).as_deref(), Some(HEAD_URL));
    }

    /// A proxy that rewrites the tab list can send anything at all here; none of it may panic.
    #[test]
    fn a_malformed_textures_property_is_none_not_a_panic() {
        assert_eq!(decode_textures_property(""), None);
        assert_eq!(decode_textures_property("not base64 !!!"), None);
        // Valid base64, not JSON.
        assert_eq!(decode_textures_property("aGVsbG8="), None);
        // Valid JSON, wrong shape.
        assert_eq!(decode_textures_property(&encode(r#"{"nope":1}"#)), None);
        // Payloads that make vanilla throw: a profile id that is no UUID, a `\u` escape that is
        // not hex, a texture without a URL.
        for payload in [
            format!(r#"{{"profileId":"a","textures":{{"SKIN":{{"url":"{HEAD_URL}"}}}}}}"#),
            r#"{"textures":{"SKIN":{"url":"\u00zz"}}}"#.to_owned(),
            r#"{"textures":{"SKIN":{}}}"#.to_owned(),
        ] {
            assert_eq!(
                mc_auth::decode_textures_payload(&encode(&payload)),
                None,
                "vanilla throws on {payload}"
            );
            assert_eq!(
                decode_textures_property(&encode(&payload)),
                None,
                "{payload}"
            );
        }
    }

    /// `getTextures` iterates every map entry before returning it. One unsafe CAPE therefore
    /// prevents use of an otherwise trusted SKIN too; accepting only the field the caller wants
    /// would let a future cape consumer re-open the SSRF/authlib parity hole.
    #[test]
    fn one_off_domain_texture_rejects_the_entire_profile_map() {
        let payload = r#"{"textures":{
            "SKIN":{"url":"https://textures.minecraft.net/texture/skin"},
            "CAPE":{"url":"https://textures.minecraft.net.evil.example/texture/cape"}}}"#;
        assert_eq!(decode_textures_property(&encode(payload)), None);
    }

    /// An unsigned skull texture (a placed head, an item, a replay) is the one textures map a
    /// server writes freely. authlib accepts any host ending in `.minecraft.net` or `.mojang.com`,
    /// with any port or user info; the downloaders take only Mojang's texture host, so such a
    /// texture leaves the default skin.
    #[test]
    fn a_textures_map_naming_another_host_gets_the_default_skin() {
        let encode_url =
            |url: &str| encode(&format!(r#"{{"textures":{{"SKIN":{{"url":"{url}"}}}}}}"#));
        for url in [
            "https://api.mojang.com/texture/abc",
            "http://textures.minecraft.net:8080/texture/abc",
            "http://user@textures.minecraft.net/texture/abc",
        ] {
            // Negative control: authlib's own check lets it through.
            let authlib = mc_auth::decode_textures_payload(&encode_url(url)).expect("a map");
            assert_eq!(authlib.skin.map(|skin| skin.url).as_deref(), Some(url));
            assert_eq!(decode_textures_property(&encode_url(url)), None, "{url}");
        }
        // The request's parser ends an http authority at a backslash, so this URL would connect
        // to `evil.example`. `java.net.URI` refuses the backslash: vanilla throws here.
        let smuggled = encode_url(r"http://evil.example\\@textures.minecraft.net/texture/abc");
        assert_eq!(mc_auth::decode_textures_payload(&smuggled), None);
        assert_eq!(decode_textures_property(&smuggled), None);
        assert_eq!(
            skin_url(&encode_url("http://textures.minecraft.net/texture/abc")).as_deref(),
            Some("http://textures.minecraft.net/texture/abc")
        );
    }

    /// A head's log line shows a texture URL whole, but only the start of a long value, cut
    /// between two characters.
    #[test]
    fn a_log_line_shows_only_the_start_of_a_long_value() {
        assert_eq!(log_preview(HEAD_URL), HEAD_URL);
        let long = "\u{e9}".repeat(LOGGED_CHARS + 1);
        let shown = log_preview(&long);
        assert_eq!(shown.chars().count(), LOGGED_CHARS);
        assert!(long.starts_with(shown));
    }
}
