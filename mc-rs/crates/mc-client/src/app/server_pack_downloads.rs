//! What a server resource pack's download answers and installs, class by class (test only).
//!
//! java18 answers an S48 with ACCEPTED and then with the future
//! `ResourcePackRepository.downloadResourcePack` returns: SUCCESSFULLY_LOADED when it succeeds, and
//! the repository installs the pack's cache file as it is then (a file that is not a pack draws
//! nothing); FAILED_DOWNLOAD when it fails, and nothing is installed. For a download that future is
//! `HttpUtil.downloadResourcePack`'s, which fails only when its error handler throws: the handler
//! logs `getErrorStream()`, which is null unless the server answered 400 or more with a body. So it
//! fails with no response at all, on a 400-or-more response whose `Content-Length` is 0, on a
//! `Content-Length` over the 50 MiB limit and on a body that breaks off with an error; it succeeds
//! on a 400-or-more response with a body, on a URL Java cannot open as http(s), and whenever the
//! body was read to its end (a `Content-Length` body cut short by a normal close included). Every
//! expectation below is vanilla 1.8.9's: seen by running its own `HttpUtil` against the same
//! server, or, where a test cites the code instead, read from the 1.8.9 and JDK 8 sources.
//!
//! A child of `driver`, like the oracles, for `Client`'s private seams. Every server here listens
//! on 127.0.0.1.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use mc_protocol::play::c2s::ResourcePackStatusResult as Status;
use mc_protocol::play::C2SPlay;
use mc_ui::screens::multiplayer::ResourceMode;
use mc_version::GameVersion;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{Client, Ui};
use crate::app::assets;
use crate::app::config::{ClientConfig, LoginMode};
use crate::net::ToNet;
use crate::sync::ClientEvent;

/// An empty ZIP archive whose comment is `comment`: a valid pack of a chosen length and content.
fn pack(comment: &[u8]) -> Vec<u8> {
    let mut zip = b"PK\x05\x06".to_vec();
    zip.extend_from_slice(&[0; 16]);
    zip.extend_from_slice(&(comment.len() as u16).to_le_bytes());
    zip.extend_from_slice(comment);
    zip
}

/// The pack a previous server left in the `legacy` cache file.
fn old_pack() -> Vec<u8> {
    pack(b"a")
}

/// How the test's server answers every request it gets.
#[derive(Clone)]
enum Answer {
    /// Nothing listens: the connection is refused.
    Refused,
    /// These raw bytes, then a normal close.
    Close(Vec<u8>),
    /// These raw bytes, then a reset.
    Reset(Vec<u8>),
    /// Never answers.
    Hold,
}

/// An HTTP/1.1 response: the status line, `headers` (each ending in CRLF), then `body`.
fn response(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let mut bytes = format!("HTTP/1.1 {status}\r\n{headers}Connection: close\r\n\r\n").into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

/// A 200 response carrying `body` with its length.
fn ok(body: &[u8]) -> Answer {
    let headers = format!("Content-Length: {}\r\n", body.len());
    Answer::Close(response("200 OK", &headers, body))
}

/// Serve `answer` on 127.0.0.1 from the client's runtime: the URL to request, and a count of the
/// requests served.
fn serve(client: &Client, answer: Answer) -> (String, Arc<AtomicUsize>) {
    let runtime = client.runtime().handle().clone();
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
        .expect("listener");
    let port = listener.local_addr().expect("listener address").port();
    let requests = Arc::new(AtomicUsize::new(0));
    if matches!(answer, Answer::Refused) {
        drop(listener);
    } else {
        let served = Arc::clone(&requests);
        runtime.spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let answer = answer.clone();
                let served = Arc::clone(&served);
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut chunk = [0u8; 512];
                    while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                        match stream.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => head.extend_from_slice(&chunk[..read]),
                        }
                    }
                    served.fetch_add(1, Ordering::SeqCst);
                    match answer {
                        Answer::Close(bytes) => {
                            let _ = stream.write_all(&bytes).await;
                            let _ = stream.shutdown().await;
                        }
                        Answer::Reset(bytes) => {
                            let _ = stream.write_all(&bytes).await;
                            let _ = stream.flush().await;
                            tokio::time::sleep(Duration::from_millis(200)).await;
                            let _ = stream.set_zero_linger();
                        }
                        Answer::Hold => std::future::pending::<()>().await,
                        Answer::Refused => {}
                    }
                });
            }
        });
    }
    (format!("http://127.0.0.1:{port}/pack.zip"), requests)
}

/// A client in a world over a socketless 1.8.9 session, packs enabled for its server, and the
/// receiving end of what it sends (skips without the vanilla jar).
fn client() -> Option<(
    Client,
    tempfile::TempDir,
    tokio::sync::mpsc::UnboundedReceiver<ToNet>,
)> {
    client_playing(GameVersion::V1_8_9)
}

/// [`client`] in a session that plays `version`.
fn client_playing(
    version: GameVersion,
) -> Option<(
    Client,
    tempfile::TempDir,
    tokio::sync::mpsc::UnboundedReceiver<ToNet>,
)> {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = ClientConfig {
        game_dir: dir.path().to_path_buf(),
        login: LoginMode::Offline("Dev".to_owned()),
        ..ClientConfig::default()
    }
    .with_discovered_assets();
    if !config.version_jar.as_ref().is_some_and(|p| p.is_file()) {
        eprintln!("skip: no vanilla jar in this checkout (set MC_JARS_DIR)");
        return None;
    }
    let mut client = Client::new(config, &mut |_, _| {}).expect("the real assets must load");
    let (handle, _to_game, to_net) = crate::net::channel::NetHandle::new_pair();
    client.session = Some(crate::Session::with_version(
        handle,
        crate::session::JoinSettings::default(),
        version,
    ));
    client.ui = Ui::InGame;
    client.current_server_resource_mode = ResourceMode::Enabled;
    Some((client, dir, to_net))
}

/// The C19 answers sent so far, in order.
fn answers(to_net: &mut tokio::sync::mpsc::UnboundedReceiver<ToNet>) -> Vec<(String, Status)> {
    std::iter::from_fn(|| to_net.try_recv().ok())
        .filter_map(|message| match message {
            ToNet::Send(C2SPlay::ResourcePackStatus(status)) => Some((status.hash, status.result)),
            _ => None,
        })
        .collect()
}

/// Push a pack for `hash` from `url`.
fn push_pack(client: &mut Client, url: &str, hash: &str) {
    client.react(&ClientEvent::ResourcePack {
        url: url.to_owned(),
        hash: hash.to_owned(),
    });
}

/// Wait until the client has handled the end of the pack download it started.
fn wait_for_download(client: &mut Client) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while client.pending_server_resource_pack_hash.is_some() {
        assert!(Instant::now() < deadline, "the download never ended");
        std::thread::sleep(Duration::from_millis(10));
        client.drain_async();
    }
}

/// What one pack push for a hash that is not 40 characters (the cache file, `legacy` in 1.8.9,
/// holding [`old_pack`]) ends with.
struct Outcome {
    /// The C19 results, in order.
    answers: Vec<Status>,
    /// Whether the cache file is the server pack drawn now.
    installed: bool,
    /// What the cache file holds afterwards, if it exists.
    file: Option<Vec<u8>>,
    /// How many requests the server served.
    requests: usize,
}

/// Push a pack served as `answer` (or from `url` instead, when given) over the old `legacy` pack.
fn push(answer: Answer, url: Option<&str>) -> Option<Outcome> {
    let url = |served: &str| url.unwrap_or(served).to_owned();
    push_to(GameVersion::V1_8_9, answer, url)
}

/// Push a pack served as `answer` over the old pack in a session that plays `version`, from the
/// URL `url` makes of the served one. The old pack is in the file that session keeps the served
/// URL's pack in: `legacy` in 1.8.9 (the S48 hash is empty), `packzip` in 1.7.10 (the URL ends
/// in `/pack.zip`).
fn push_to(
    version: GameVersion,
    answer: Answer,
    url: impl FnOnce(&str) -> String,
) -> Option<Outcome> {
    let (mut client, _dir, mut to_net) = client_playing(version)?;
    let file = if version.is_1_7_10() {
        assets::server_resource_pack_dir(&client.config).join("packzip")
    } else {
        assets::server_resource_pack_cache_path(&client.config, "")
    };
    std::fs::create_dir_all(file.parent().expect("a folder")).expect("the pack folder");
    std::fs::write(&file, old_pack()).expect("the old pack");
    let (served, requests) = serve(&client, answer);
    push_pack(&mut client, &url(&served), "");
    wait_for_download(&mut client);
    let active: Option<PathBuf> = assets::active_server_resource_pack_path(&client.config);
    Some(Outcome {
        answers: answers(&mut to_net)
            .into_iter()
            .map(|(_, result)| result)
            .collect(),
        installed: active.as_deref() == Some(file.as_path()),
        file: std::fs::read(&file).ok(),
        requests: requests.load(Ordering::SeqCst),
    })
}

const SUCCEEDED: [Status; 2] = [Status::Accepted, Status::SuccessfullyLoaded];
const FAILED: [Status; 2] = [Status::Accepted, Status::FailedDownload];

#[test]
fn a_refused_connection_fails_and_installs_nothing() {
    let Some(outcome) = push(Answer::Refused, None) else {
        return;
    };
    assert_eq!(outcome.answers, FAILED);
    assert!(!outcome.installed);
    assert_eq!(outcome.file, Some(old_pack()), "never reached");
}

#[test]
fn a_404_with_a_body_succeeds_and_installs_the_file_it_had() {
    let answer = Answer::Close(response(
        "404 Not Found",
        "Content-Length: 9\r\n",
        b"not found",
    ));
    let Some(outcome) = push(answer, None) else {
        return;
    };
    assert_eq!(outcome.answers, SUCCEEDED);
    assert!(outcome.installed, "the old pack, as java18 installs it");
    assert_eq!(outcome.file, Some(old_pack()));
}

#[test]
fn a_404_with_content_length_0_fails_and_installs_nothing() {
    let answer = Answer::Close(response("404 Not Found", "Content-Length: 0\r\n", b""));
    let Some(outcome) = push(answer, None) else {
        return;
    };
    assert_eq!(outcome.answers, FAILED);
    assert!(!outcome.installed);
    assert_eq!(outcome.file, Some(old_pack()));
}

#[test]
fn a_500_with_a_body_succeeds_and_installs_the_file_it_had() {
    let answer = Answer::Close(response(
        "500 Internal Server Error",
        "Content-Length: 4\r\n",
        b"oops",
    ));
    let Some(outcome) = push(answer, None) else {
        return;
    };
    assert_eq!(outcome.answers, SUCCEEDED);
    assert!(outcome.installed);
    assert_eq!(outcome.file, Some(old_pack()));
}

#[test]
fn a_chunked_404_succeeds_whether_empty_or_not() {
    for body in [&b"0\r\n\r\n"[..], b"4\r\ngone\r\n0\r\n\r\n"] {
        let headers = "Transfer-Encoding: chunked\r\n";
        let answer = Answer::Close(response("404 Not Found", headers, body));
        let Some(outcome) = push(answer, None) else {
            return;
        };
        assert_eq!(outcome.answers, SUCCEEDED, "{body:?}");
        assert!(outcome.installed, "{body:?}");
        assert_eq!(outcome.file, Some(old_pack()), "{body:?}");
    }
}

#[test]
fn a_200_of_another_length_replaces_the_file_and_installs_it() {
    let new_pack = pack(b"a new pack");
    let Some(outcome) = push(ok(&new_pack), None) else {
        return;
    };
    assert_eq!(outcome.answers, SUCCEEDED);
    assert!(outcome.installed);
    assert_eq!(outcome.file, Some(new_pack));
}

#[test]
fn a_200_of_the_same_length_keeps_the_file_and_installs_it() {
    let same_length = pack(b"b");
    assert_eq!(same_length.len(), old_pack().len());
    let Some(outcome) = push(ok(&same_length), None) else {
        return;
    };
    assert_eq!(outcome.answers, SUCCEEDED);
    assert!(outcome.installed);
    assert_eq!(outcome.file, Some(old_pack()), "kept, the body unread");
}

#[test]
fn a_200_that_is_not_a_pack_replaces_the_file_and_installs_nothing() {
    let Some(outcome) = push(ok(b"<html>gone</html>"), None) else {
        return;
    };
    assert_eq!(outcome.answers, SUCCEEDED);
    assert!(!outcome.installed, "never the old pack: java18 replaced it");
    assert_eq!(outcome.file.as_deref(), Some(&b"<html>gone</html>"[..]));
}

#[test]
fn a_content_length_over_50_mib_fails_and_leaves_the_file_empty() {
    let headers = "Content-Length: 60000000\r\n";
    let answer = Answer::Close(response("200 OK", headers, &[0; 16]));
    let Some(outcome) = push(answer, None) else {
        return;
    };
    assert_eq!(outcome.answers, FAILED);
    assert!(!outcome.installed);
    assert_eq!(outcome.file.as_deref(), Some(&[][..]));
}

/// java: `getContentLength()` is an `int`, -1 for a length above `Integer.MAX_VALUE`, so the size
/// check before the body passes and only the running cap applies; a close then ends the body as
/// it ends any Content-Length body, and the bytes that came are the pack.
#[test]
fn a_content_length_above_the_int_range_skips_the_size_check() {
    let new_pack = pack(b"a new pack");
    let headers = "Content-Length: 3000000000\r\n";
    let answer = Answer::Close(response("200 OK", headers, &new_pack));
    let Some(outcome) = push(answer, None) else {
        return;
    };
    assert_eq!(outcome.answers, SUCCEEDED);
    assert!(outcome.installed);
    assert_eq!(outcome.file, Some(new_pack));
}

#[test]
fn a_malformed_url_succeeds_and_installs_the_file_it_had() {
    let Some(outcome) = push(Answer::Refused, Some("notaurl")) else {
        return;
    };
    assert_eq!(outcome.answers, SUCCEEDED);
    assert!(outcome.installed);
    assert_eq!(outcome.file, Some(old_pack()));
}

/// What a test makes of the URL its server serves.
type UrlForm = fn(&str) -> String;

/// java: `new URL` drops the characters at or below a space from both ends of the URL (a
/// trailing space survives in `server.properties`), and the pack is downloaded.
#[test]
fn a_url_with_whitespace_around_it_downloads_the_pack() {
    let new_pack = pack(b"a new pack");
    let forms: [UrlForm; 2] = [|url| format!("{url} "), |url| format!(" \t{url}\r\n")];
    for form in forms {
        let Some(outcome) = push_to(GameVersion::V1_8_9, ok(&new_pack), form) else {
            return;
        };
        assert_eq!(outcome.requests, 1, "vanilla requests the pack");
        assert_eq!(outcome.answers, SUCCEEDED);
        assert!(outcome.installed);
        assert_eq!(outcome.file.as_deref(), Some(new_pack.as_slice()));
    }
}

/// The user info before an `@`.
fn with_user_info(url: &str) -> String {
    url.replacen("http://", "http://someone:secret@", 1)
}

/// java: `HttpURLConnection` never sends the user info before an `@`; it asks the host after it,
/// and the pack is downloaded.
#[test]
fn a_url_with_user_info_downloads_the_pack() {
    let new_pack = pack(b"a new pack");
    let Some(outcome) = push_to(GameVersion::V1_8_9, ok(&new_pack), with_user_info) else {
        return;
    };
    assert_eq!(outcome.requests, 1, "vanilla requests the pack");
    assert_eq!(outcome.answers, SUCCEEDED);
    assert!(outcome.installed);
    assert_eq!(outcome.file, Some(new_pack));
}

/// java17 opens the URL the same way (`new URL(packName)`, `HttpUtil.java:146-147`), so whitespace
/// before the URL and user info download the pack in 1.7.10 too: it is installed, and nothing is
/// answered. Whitespace after it is never fetched there: `obtainResourcePack` fetches only a URL
/// whose last segment, as sent, ends in `.zip` (`ResourcePackRepository.java:159-174`).
#[test]
fn a_1_7_10_url_with_whitespace_before_it_or_user_info_downloads_the_pack() {
    let new_pack = pack(b"a new pack");
    let forms: [(UrlForm, bool); 3] = [
        (|url| format!(" \t{url}"), true),
        (with_user_info, true),
        (|url| format!("{url} "), false),
    ];
    for (form, fetched) in forms {
        let Some(outcome) = push_to(GameVersion::V1_7_10, ok(&new_pack), form) else {
            return;
        };
        let case = form("http://host/pack.zip");
        assert_eq!(outcome.requests, usize::from(fetched), "{case:?}");
        assert!(outcome.answers.is_empty(), "{case:?}");
        assert_eq!(outcome.installed, fetched, "{case:?}");
        let file = if fetched {
            new_pack.clone()
        } else {
            old_pack()
        };
        assert_eq!(outcome.file, Some(file), "{case:?}");
    }
}

/// java17 keeps a server pack in a file named after its URL (`ResourcePackRepository.
/// obtainResourcePack`, `:159-174`), keeps that file unread when its length is the response's
/// Content-Length (`HttpUtil.java:172-186`) and never prunes the folder. A 1.7.10 session: the
/// pack at `.../pack.zip` lands in `packzip`, a second push served with another pack of the same
/// length installs the file it kept, and the twelve files that were there stay. Nothing is
/// written to `legacy`, where 1.8.9 keeps a pack without a hash.
#[test]
fn a_1_7_10_pack_is_kept_in_a_file_named_after_its_url() {
    let first = pack(b"first");
    let same_length = pack(b"other");
    let Some((mut client, _dir, _to_net)) = client_playing(GameVersion::V1_7_10) else {
        return;
    };
    let folder = assets::server_resource_pack_dir(&client.config);
    std::fs::create_dir_all(&folder).expect("the pack folder");
    let others: Vec<PathBuf> = (0..12).map(|i| folder.join(format!("other{i}"))).collect();
    for other in &others {
        std::fs::write(other, b"x").expect("another file");
    }
    let file = folder.join("packzip");
    for served in [&first, &same_length] {
        let (url, requests) = serve(&client, ok(served));
        push_pack(&mut client, &url, "");
        wait_for_download(&mut client);
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        assert_eq!(std::fs::read(&file).ok(), Some(first.clone()));
        let active = assets::active_server_resource_pack_path(&client.config);
        assert_eq!(active.as_ref(), Some(&file));
    }
    assert!(others.iter().all(|other| other.is_file()), "nothing pruned");
    let legacy = assets::server_resource_pack_cache_path(&client.config, "");
    assert!(!legacy.exists());
}

#[test]
fn a_reset_in_the_body_fails_and_installs_nothing() {
    let answer = Answer::Reset(response(
        "200 OK",
        "Content-Length: 1000\r\n",
        b"0123456789",
    ));
    let Some(outcome) = push(answer, None) else {
        return;
    };
    assert_eq!(outcome.answers, FAILED);
    assert!(!outcome.installed);
    let file = outcome.file.expect("the cut download");
    assert!(file.len() <= 10 && file != old_pack(), "{file:?}");
}

#[test]
fn a_content_length_body_cut_short_by_a_close_succeeds_with_the_cut_file() {
    let answer = Answer::Close(response(
        "200 OK",
        "Content-Length: 1000\r\n",
        b"0123456789",
    ));
    let Some(outcome) = push(answer, None) else {
        return;
    };
    assert_eq!(outcome.answers, SUCCEEDED);
    assert!(!outcome.installed, "a cut archive is no pack");
    assert_eq!(outcome.file.as_deref(), Some(&b"0123456789"[..]));
}

/// java: a chunked body cut short throws ("Premature EOF", `ChunkedInputStream`), unlike a
/// Content-Length one; the future fails.
#[test]
fn a_chunked_body_cut_short_by_a_close_fails() {
    let headers = "Transfer-Encoding: chunked\r\n";
    let answer = Answer::Close(response("200 OK", headers, b"10\r\n0123456789"));
    let Some(outcome) = push(answer, None) else {
        return;
    };
    assert_eq!(outcome.answers, FAILED);
    assert!(!outcome.installed);
    let file = outcome.file.expect("the cut download");
    assert!(file.len() <= 10 && file != old_pack(), "{file:?}");
}

#[test]
fn a_204_succeeds_with_an_empty_file() {
    let answer = Answer::Close(response("204 No Content", "", b""));
    let Some(outcome) = push(answer, None) else {
        return;
    };
    assert_eq!(outcome.answers, SUCCEEDED);
    assert!(!outcome.installed);
    assert_eq!(outcome.file.as_deref(), Some(&[][..]));
}

/// java: `HttpURLConnection.followRedirect` follows no change of protocol: the 301 itself is the
/// response, and its body is the downloaded file.
#[test]
fn a_redirect_to_https_is_not_followed() {
    let headers = "Location: https://127.0.0.1:9/pack.zip\r\nContent-Length: 5\r\n";
    let answer = Answer::Close(response("301 Moved Permanently", headers, b"moved"));
    let Some(outcome) = push(answer, None) else {
        return;
    };
    assert_eq!(outcome.answers, SUCCEEDED);
    assert!(!outcome.installed);
    assert_eq!(outcome.file.as_deref(), Some(&b"moved"[..]));
    assert_eq!(outcome.requests, 1);
}

/// java: `HttpURLConnection.followRedirect` follows 300 to 307 except 304 and 306, never 308.
#[test]
fn a_308_is_not_followed() {
    let headers = "Location: /other.zip\r\nContent-Length: 6\r\n";
    let answer = Answer::Close(response("308 Permanent Redirect", headers, b"moved!"));
    let Some(outcome) = push(answer, None) else {
        return;
    };
    assert_eq!(outcome.answers, SUCCEEDED);
    assert!(!outcome.installed);
    assert_eq!(outcome.file.as_deref(), Some(&b"moved!"[..]));
    assert_eq!(outcome.requests, 1);
}

/// java: `HttpURLConnection` makes at most `http.maxRedirects` (20) requests; a redirect in the
/// twentieth response throws before any body, and the future fails.
#[test]
fn a_redirect_loop_fails_after_twenty_requests() {
    let headers = "Location: /pack.zip\r\nContent-Length: 0\r\n";
    let answer = Answer::Close(response("302 Found", headers, b""));
    let Some(outcome) = push(answer, None) else {
        return;
    };
    assert_eq!(outcome.answers, FAILED);
    assert!(!outcome.installed);
    assert_eq!(outcome.file, Some(old_pack()));
    assert_eq!(outcome.requests, 20);
}

/// java: a second S48 starts with `clearResourcePack`, which cancels the first download's future;
/// its callback answers FAILED_DOWNLOAD for the first hash right after ACCEPTED for the second.
#[test]
fn a_second_pack_during_a_download_fails_the_first_one() {
    let Some((mut client, _dir, mut to_net)) = client() else {
        return;
    };
    let first = "1111111111111111111111111111111111111111";
    let second = "2222222222222222222222222222222222222222";
    let (held, _) = serve(&client, Answer::Hold);
    push_pack(&mut client, &held, first);
    let (refused, _) = serve(&client, Answer::Refused);
    push_pack(&mut client, &refused, second);
    wait_for_download(&mut client);
    let expected = [
        (first, Status::Accepted),
        (second, Status::Accepted),
        (first, Status::FailedDownload),
        (second, Status::FailedDownload),
    ];
    let expected: Vec<(String, Status)> = expected
        .into_iter()
        .map(|(hash, result)| (hash.to_owned(), result))
        .collect();
    assert_eq!(answers(&mut to_net), expected);
}

/// java: a cached file whose SHA-1 is the hash is installed as it is, with no request, even when
/// it is not a pack (it then draws nothing): `downloadResourcePack` hands it straight to
/// `setResourcePackInstance` (`ResourcePackRepository.java:195-205`).
#[test]
fn a_cache_hit_that_is_not_a_pack_is_used_without_a_request() {
    let Some((mut client, _dir, mut to_net)) = client() else {
        return;
    };
    let bytes = b"not an archive";
    let hash = assets::sha1_hex(bytes);
    let path = assets::server_resource_pack_cache_path(&client.config, &hash);
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("the pack folder");
    std::fs::write(&path, bytes).expect("the cached file");
    let (url, requests) = serve(&client, ok(&pack(b"other")));
    push_pack(&mut client, &url, &hash);
    wait_for_download(&mut client);
    let results: Vec<Status> = answers(&mut to_net)
        .into_iter()
        .map(|(_, result)| result)
        .collect();
    assert_eq!(results, SUCCEEDED);
    assert_eq!(requests.load(Ordering::SeqCst), 0, "no request");
    assert!(assets::active_server_resource_pack_path(&client.config).is_none());
    assert_eq!(std::fs::read(&path).expect("kept"), bytes);
}

/// java: every pack not taken from the cache first prunes the cache to its ten newest files
/// (`deleteOldServerResourcesPacks`, `ResourcePackRepository.java:217`), before the request, so a
/// download that then fails has pruned it too.
#[test]
fn a_failed_download_still_prunes_the_cache_to_ten_files() {
    let Some((mut client, _dir, mut to_net)) = client() else {
        return;
    };
    let folder = assets::server_resource_pack_dir(&client.config);
    std::fs::create_dir_all(&folder).expect("the pack folder");
    for index in 0..12u8 {
        std::fs::write(folder.join(format!("{index:040x}")), [index]).expect("an old pack");
    }
    let (url, _) = serve(&client, Answer::Refused);
    push_pack(&mut client, &url, "");
    wait_for_download(&mut client);
    let results: Vec<Status> = answers(&mut to_net)
        .into_iter()
        .map(|(_, result)| result)
        .collect();
    assert_eq!(results, FAILED);
    let files = std::fs::read_dir(&folder).expect("the pack folder").count();
    assert_eq!(files, 10);
}
