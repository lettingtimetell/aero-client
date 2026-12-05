// Translated into Rust from Gson 2.2.4's `Gson.fromJson` and the type adapters it uses for the
// textures payload (from `TypeAdapters`, `MapTypeAdapterFactory` and
// `ReflectiveTypeAdapterFactory`), and reduced to what the payload needs. Gson's notices, which
// its licence asks to keep:
//
// Copyright (C) 2008 Google Inc.
// Copyright (C) 2011 Google Inc.
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//      http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! How Gson 2.2.4 reads the textures payload into authlib's classes: `fromJson`, and the type
//! adapters for `MinecraftTexturesPayload`, its `textures` map and `MinecraftProfileTexture`.
//! They decide which JSON is a payload at all, what is read from it, and where reading throws.

use std::collections::HashMap;

use super::json::{self, Reader, Token};
use super::{
    is, read_profile_id, Fail, JavaString, Payload, RawTexture, RawTextures, TextureType,
    TexturesCrash,
};

/// Gson's `fromJson(json, MinecraftTexturesPayload.class)`; `Ok(None)` is its null.
pub(super) fn from_json(json: &[u16]) -> Result<Option<Payload>, Fail> {
    let mut reader = Reader::new(json);
    reader.set_lenient(true);
    // A document of nothing but whitespace and comments reads as null.
    match reader.peek() {
        Err(json::Error::Eof) => return Ok(None),
        result => {
            result?;
        }
    }
    let payload = read_payload(&mut reader)?;
    // `assertFullConsumption`, after the reader has left lenient mode: after an object only
    // whitespace may follow, not even a comment.
    reader.set_lenient(false);
    if payload.is_some() && reader.peek().map_err(|_| Fail::Syntax)? != Token::EndDocument {
        return Err(Fail::Syntax);
    }
    Ok(payload)
}

/// Gson's reflective adapter for `MinecraftTexturesPayload`. Unknown fields are skipped, and a
/// repeated field is read again and replaces the earlier value.
fn read_payload(reader: &mut Reader) -> Result<Option<Payload>, Fail> {
    if reader.peek()? == Token::Null {
        reader.next_null()?;
        return Ok(None);
    }
    let mut payload = Payload { textures: None };
    reader.begin_object()?;
    while reader.has_next()? {
        let name = reader.next_name()?;
        if is(&name, "timestamp") {
            read_long(reader)?;
        } else if is(&name, "profileId") {
            read_profile_id(reader)?;
        } else if is(&name, "profileName") {
            read_string(reader)?;
        } else if is(&name, "isPublic") {
            read_boolean(reader)?;
        } else if is(&name, "textures") {
            payload.textures = read_textures(reader)?;
        } else {
            reader.skip_value()?;
        }
    }
    reader.end_object()?;
    Ok(Some(payload))
}

/// Gson's `long` adapter; a null leaves the primitive field alone. Every way the value can fail
/// to be a `long` is a syntax error, a bad `\u` escape included.
fn read_long(reader: &mut Reader) -> Result<(), Fail> {
    if reader.peek()? == Token::Null {
        return Ok(reader.next_null()?);
    }
    reader.next_long().map_err(|_| Fail::Syntax)
}

/// Gson's `boolean` adapter; a null leaves the primitive field alone. It takes any string, for
/// compatibility with Gson 1.7, but no number.
fn read_boolean(reader: &mut Reader) -> Result<(), Fail> {
    match reader.peek()? {
        Token::Null => reader.next_null()?,
        Token::String => {
            reader.next_string()?;
        }
        _ => {
            reader.next_boolean()?;
        }
    }
    Ok(())
}

/// Gson's `String` adapter: a null stays null, and a boolean becomes its name.
fn read_string(reader: &mut Reader) -> Result<Option<JavaString>, Fail> {
    match reader.peek()? {
        Token::Null => {
            reader.next_null()?;
            Ok(None)
        }
        Token::Boolean => {
            let name = if reader.next_boolean()? {
                "true"
            } else {
                "false"
            };
            Ok(Some(name.encode_utf16().collect()))
        }
        _ => Ok(Some(reader.next_string()?)),
    }
}

/// Gson's map adapter for `textures`, a `LinkedHashMap` keyed by texture type. An entry keeps
/// the position of its key's first appearance, and a key may only come back if its earlier
/// value was null.
fn read_textures(reader: &mut Reader) -> Result<Option<RawTextures>, Fail> {
    if reader.peek()? == Token::Null {
        reader.next_null()?;
        return Ok(None);
    }
    let mut textures: RawTextures = Vec::new();
    read_map(reader, |reader| {
        let kind = read_texture_type(reader)?;
        let texture = read_texture(reader)?;
        match textures.iter_mut().find(|(key, _)| *key == kind) {
            Some((_, slot)) => {
                if std::mem::replace(slot, texture).is_some() {
                    // "duplicate key"
                    return Err(Fail::Syntax);
                }
            }
            None => textures.push((kind, texture)),
        }
        Ok(())
    })?;
    Ok(Some(textures))
}

/// Gson's enum adapter for `MinecraftProfileTexture.Type`.
fn read_texture_type(reader: &mut Reader) -> Result<Option<TextureType>, Fail> {
    if reader.peek()? == Token::Null {
        reader.next_null()?;
        return Ok(None);
    }
    let name = reader.next_string()?;
    Ok(if is(&name, "SKIN") {
        Some(TextureType::Skin)
    } else if is(&name, "CAPE") {
        Some(TextureType::Cape)
    } else {
        None
    })
}

/// Gson's reflective adapter for `MinecraftProfileTexture`: `url` and `metadata`.
fn read_texture(reader: &mut Reader) -> Result<Option<RawTexture>, Fail> {
    if reader.peek()? == Token::Null {
        reader.next_null()?;
        return Ok(None);
    }
    let mut texture = RawTexture {
        url: None,
        model: None,
    };
    reader.begin_object()?;
    while reader.has_next()? {
        let name = reader.next_name()?;
        if is(&name, "url") {
            texture.url = read_string(reader)?;
        } else if is(&name, "metadata") {
            texture.model = read_metadata(reader)?;
        } else {
            reader.skip_value()?;
        }
    }
    reader.end_object()?;
    Ok(Some(texture))
}

/// Gson's map adapter for `metadata`, a `LinkedTreeMap<String, String>`, which throws on a null
/// key. A key may only come back if its earlier value was null. Returns the `model` entry.
fn read_metadata(reader: &mut Reader) -> Result<Option<JavaString>, Fail> {
    if reader.peek()? == Token::Null {
        reader.next_null()?;
        return Ok(None);
    }
    let mut entries: HashMap<JavaString, Option<JavaString>> = HashMap::new();
    read_map(reader, |reader| {
        let key = read_string(reader)?;
        let value = read_string(reader)?;
        let key = key.ok_or(Fail::Crash(TexturesCrash::NullPointer))?;
        if entries.insert(key, value).flatten().is_some() {
            // "duplicate key"
            return Err(Fail::Syntax);
        }
        Ok(())
    })?;
    Ok(entries
        .remove(&"model".encode_utf16().collect::<Vec<_>>())
        .flatten())
}

/// The two forms Gson's map adapter reads: an object, whose names are read like string
/// values, or an array of `[key, value]` arrays. `entry` reads one key and its value.
fn read_map(
    reader: &mut Reader,
    mut entry: impl FnMut(&mut Reader) -> Result<(), Fail>,
) -> Result<(), Fail> {
    if reader.peek()? == Token::BeginArray {
        reader.begin_array()?;
        while reader.has_next()? {
            reader.begin_array()?;
            entry(reader)?;
            reader.end_array()?;
        }
        reader.end_array()?;
    } else {
        reader.begin_object()?;
        while reader.has_next()? {
            reader.promote_name_to_value()?;
            entry(reader)?;
        }
        reader.end_object()?;
    }
    Ok(())
}
