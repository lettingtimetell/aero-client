//! The local player's own skin and cape in a 1.7.10 session.
//!
//! A 1.7.10 server never sends the local player's profile: its tab list is names only, and
//! `S0CPacketSpawnPlayer` is for the other players. Vanilla 1.7.10 reads the profile itself.
//! `AbstractClientPlayer`'s constructor hands the session's profile to
//! `SkinManager.func_152790_a`; it has no textures and it is the session's own, so the manager
//! asks authlib 1.5.21's `YggdrasilMinecraftSessionService.fillProfileProperties(profile, false)`:
//! one `GET` of [`PROFILE_URL`]`<id>?unsigned=true`, whose answer authlib keeps for six hours. The
//! answer's `textures` property is used without its signature (`getTextures(profile, false)`) and
//! with authlib's domain check, which [`decode_textures_property`] makes for every player.
//!
//! [`OwnProfiles`] is that read, kept as authlib keeps it and guarded like the texture downloads
//! (`mc_render::entity::skin`): a task on the network runtime, https to that one address, no
//! redirect, a short timeout, a small body. Only the account's UUID is sent. The session's player
//! list holds the answer for the local player ([`crate::sync::PlayerList`]), where every place that
//! draws a player by UUID (the hand, F5, the inventory) looks its profile up; the other players of
//! a 1.7.10 session carry the profile their spawn packet had. A 1.8.9 session never has one.
//!
//! A replay of a 1.7.10 session stores the property in its metadata ([`REPLAY_TAG`]), because the
//! packets it records do not have it either.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use mc_auth::SocksProxy;
use mc_replay::ReplayMeta;
use serde_json::Value;
use uuid::Uuid;

use crate::app::appearance::{decode_textures_property, ProfileTextures};
use crate::app::config::{ClientConfig, LoginMode};
use crate::app::Client;
use crate::session::Session;

/// authlib 1.5.21's `YggdrasilMinecraftSessionService.fillGameProfile`: the address the account's
/// id (without dashes) is appended to.
const PROFILE_URL: &str = "https://sessionserver.mojang.com/session/minecraft/profile/";

/// How long an answer is kept: authlib's `insecureProfiles`, `expireAfterWrite(6, HOURS)`.
const KEEP: Duration = Duration::from_secs(6 * 60 * 60);

/// The soonest a later join of the same connection reads again after a read that failed: a server
/// may send any number of joins, and they must not make the client ask Mojang in a loop. A new
/// connection, which only the player opens, reads again at once.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// How long the read may take to connect, and in all. Until it ends, and when it fails, the player
/// has the default skin.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// The whole read's limit (see [`CONNECT_TIMEOUT`]).
const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// The largest answer read. A profile with a skin and a cape is about a kilobyte.
const MAX_ANSWER_BYTES: usize = 32 * 1024;

/// The User-Agent: the client's version, nothing about the player or the PC.
const USER_AGENT: &str = concat!("mc-rs/", env!("CARGO_PKG_VERSION"));

/// The `ReplayMeta` tag that holds the recording player's `textures` property. Readers that do not
/// know it ignore it.
const REPLAY_TAG: &str = "player.textures";

/// How the read of a profile ended.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Answer {
    /// The profile's `textures` property and what it says.
    Textures(String, Arc<ProfileTextures>),
    /// A profile without one, or no such profile.
    NoTextures,
    /// No answer, or one that cannot be used, and why.
    Failed(String),
}

impl Answer {
    /// The session service's answer, as authlib reads it: an empty document is a null response
    /// (no such profile), otherwise the first `textures` property counts
    /// (`Iterables.getFirst(properties.get("textures"), null)`).
    fn parse(body: &[u8]) -> Self {
        if body.trim_ascii().is_empty() {
            return Self::NoTextures;
        }
        let profile = match serde_json::from_slice::<Value>(body) {
            Ok(Value::Null) => return Self::NoTextures,
            Ok(profile) => profile,
            Err(_) => return Self::Failed("the answer is not JSON".to_owned()),
        };
        let Some(properties) = profile.get("properties").and_then(Value::as_array) else {
            return Self::Failed("the answer has no property list".to_owned());
        };
        let named_textures =
            |property: &&Value| property.get("name").and_then(Value::as_str) == Some("textures");
        let Some(property) = properties.iter().find(named_textures) else {
            return Self::NoTextures;
        };
        property
            .get("value")
            .and_then(Value::as_str)
            .and_then(Self::property)
            .unwrap_or_else(|| Self::Failed("its textures cannot be used".to_owned()))
    }

    /// A `textures` property's value, if it decodes and names Mojang's textures only.
    fn property(value: &str) -> Option<Self> {
        let decoded = decode_textures_property(value)?;
        Some(Self::Textures(value.to_owned(), Arc::new(decoded)))
    }
}

/// One account's own textures, empty until the read ends. Clones share it, so a session holds it
/// before the answer is in.
#[derive(Clone, Debug, Default)]
pub(crate) struct OwnTextures(Arc<OnceLock<Answer>>);

impl OwnTextures {
    /// The read ended. One log line, which never names the account (nor the address, which holds
    /// its UUID).
    fn end(&self, answer: Answer) {
        match &answer {
            Answer::Textures(..) => tracing::debug!("own profile read: it has textures"),
            Answer::NoTextures => tracing::debug!("own profile read: it has no textures"),
            Answer::Failed(why) => {
                tracing::warn!(%why, "own profile not read; the player keeps the default skin");
            }
        }
        let _ = self.0.set(answer);
    }

    /// The `textures` property and what it says, once the read ended with one.
    pub(crate) fn profile(&self) -> Option<(&str, Arc<ProfileTextures>)> {
        match self.0.get()? {
            Answer::Textures(value, decoded) => Some((value, Arc::clone(decoded))),
            Answer::NoTextures | Answer::Failed(_) => None,
        }
    }

    fn failed(&self) -> bool {
        matches!(self.0.get(), Some(Answer::Failed(_)))
    }

    /// The recording player's textures, from a 1.7.10 replay's metadata. The file is not trusted:
    /// the property is held to the rules an answer's is.
    pub(crate) fn recorded(meta: &ReplayMeta) -> Option<Self> {
        let answer = Answer::property(meta.tags.get(REPLAY_TAG)?)?;
        Some(Self(Arc::new(OnceLock::from(answer))))
    }

    /// Put a `textures` property into a replay's metadata, unless it is longer than the longest
    /// tag a reader keeps whole.
    pub(crate) fn record(meta: &mut ReplayMeta, property: &str) {
        if property.len() <= mc_replay::MAX_META_TEXT_CHARS {
            meta.tags.insert(REPLAY_TAG.to_owned(), property.to_owned());
        }
    }
}

/// Where profiles are read: Mojang's session service, or a test's server on loopback.
#[derive(Clone, Debug)]
struct Service {
    url: String,
    https_only: bool,
    timeout: Duration,
}

impl Service {
    fn mojang() -> Self {
        Self {
            url: PROFILE_URL.to_owned(),
            https_only: true,
            timeout: READ_TIMEOUT,
        }
    }

    /// The one request's address: the account's id without dashes (`UUIDTypeAdapter.fromUUID`),
    /// unsigned (`requireSecure` is false).
    fn address(&self, account: Uuid) -> String {
        format!("{}{}?unsigned=true", self.url, account.simple())
    }

    fn client(&self, proxy: Option<&SocksProxy>) -> Result<reqwest::Client, reqwest::Error> {
        let mut builder = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .https_only(self.https_only)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(self.timeout);
        if let Some(proxy) = proxy {
            builder = builder.proxy(reqwest::Proxy::all(proxy.to_reqwest_url())?);
        }
        builder.build()
    }

    /// `fillGameProfile`: the account's profile.
    async fn read(&self, proxy: Option<&SocksProxy>, account: Uuid) -> Answer {
        match self.body(proxy, account).await {
            Ok(body) => Answer::parse(&body),
            Err(why) => Answer::Failed(why),
        }
    }

    /// The answer's body. Any status but success (a redirect is one) and a body over
    /// [`MAX_ANSWER_BYTES`], whatever length it declares, are errors.
    async fn body(&self, proxy: Option<&SocksProxy>, account: Uuid) -> Result<Vec<u8>, String> {
        let too_big = || format!("an answer over {MAX_ANSWER_BYTES} bytes");
        let client = self.client(proxy).map_err(network)?;
        let request = client.get(self.address(account));
        let mut response = request.send().await.map_err(network)?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("HTTP status {}", status.as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|length| length > MAX_ANSWER_BYTES as u64)
        {
            return Err(too_big());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            if body.len() + chunk.len() > MAX_ANSWER_BYTES {
                return Err(too_big());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

/// A failed request, without its address: that holds the account's UUID.
fn network(error: reqwest::Error) -> String {
    error.without_url().to_string()
}

/// The last read of one account's profile.
#[derive(Debug)]
struct Read {
    started: Instant,
    textures: OwnTextures,
}

/// The accounts' own profiles read so far: authlib's `insecureProfiles`.
#[derive(Debug)]
pub(crate) struct OwnProfiles {
    /// `None` in this crate's own tests, until one names a server on loopback.
    service: Option<Service>,
    reads: HashMap<Uuid, Read>,
}

impl Default for OwnProfiles {
    fn default() -> Self {
        Self {
            service: (!cfg!(test)).then(Service::mojang),
            reads: HashMap::new(),
        }
    }
}

impl OwnProfiles {
    /// `account`'s textures at a join at `now`, the connection's `first` or a later one: those
    /// read in the last six hours ([`KEEP`]), or being read, otherwise of a read started now on
    /// `runtime`. A read that failed is tried again at a later join ([`RETRY_AFTER`]).
    fn join(
        &mut self,
        account: Uuid,
        first: bool,
        proxy: Option<&SocksProxy>,
        runtime: &tokio::runtime::Handle,
        now: Instant,
    ) -> Option<OwnTextures> {
        let service = self.service.clone()?;
        if let Some(read) = self.reads.get(&account) {
            let keep = match (read.textures.failed(), first) {
                (false, _) => KEEP,
                (true, false) => RETRY_AFTER,
                (true, true) => Duration::ZERO,
            };
            if now.saturating_duration_since(read.started) < keep {
                return Some(read.textures.clone());
            }
        }
        let textures = OwnTextures::default();
        let read = Read {
            started: now,
            textures: textures.clone(),
        };
        self.reads.insert(account, read);
        let (proxy, reading) = (proxy.cloned(), textures.clone());
        runtime.spawn(async move { reading.end(service.read(proxy.as_ref(), account).await) });
        Some(textures)
    }
}

/// The account whose own profile the local player of a session wears: the one signed in, as
/// vanilla asks for the session's profile and never for a UUID the server names. `None` for a
/// 1.8.9 session (its tab list carries the profile), a capture or a replay, the developer's
/// offline login, an offline account (its UUID is a hash of its name, version 3) and with skin
/// downloads off.
fn account_to_read(
    session: &Session,
    config: &ClientConfig,
    auth: Option<&mc_auth::Session>,
    skin_downloads: bool,
) -> Option<Uuid> {
    let live_1_7_10 = session.version().is_1_7_10()
        && !session.is_driven()
        && session.replay_source().is_none()
        && config.replay.is_none();
    let signed_in = !matches!(config.login, LoginMode::Offline(_));
    auth.filter(|_| live_1_7_10 && signed_in && skin_downloads)
        .map(|auth| auth.uuid)
        .filter(|uuid| !uuid.is_nil() && uuid.get_version_num() != 3)
}

impl Client {
    /// `handleJoinGame` in a 1.7.10 session: the new player's constructor asks for its skin. Never
    /// waits for it.
    pub(crate) fn own_profile_join_v5(&mut self) {
        if !self.plays_1_7_10() {
            return;
        }
        let downloads = self.appearance.downloads_enabled();
        let runtime = self.runtime().handle().clone();
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let auth = self.auth.as_ref();
        let Some(account) = account_to_read(session, &self.config, auth, downloads) else {
            return;
        };
        let proxy = self.config.proxy.as_ref();
        let state = session.state_mut();
        // The player list is the connection's: at its first join it holds none yet.
        let first = !state.players.has_own_textures();
        let own = &mut self.appearance.own_profiles;
        if let Some(textures) = own.join(account, first, proxy, &runtime, Instant::now()) {
            state.players.set_own_textures(state.local.uuid, textures);
        }
    }
}

#[cfg(test)]
#[path = "own_profile_v5_tests.rs"]
mod tests;
