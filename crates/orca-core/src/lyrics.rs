//! Fresh online lookups prefer synced, identity-checked recordings.
use serde::Deserialize;
use std::time::Duration;
use url::form_urlencoded;

#[derive(Debug, Deserialize)]
pub struct LrclibResponse {
    #[serde(rename = "syncedLyrics")]
    pub synced_lyrics: Option<String>,
    #[serde(rename = "plainLyrics")]
    pub plain_lyrics: Option<String>,
    #[serde(rename = "trackName", default)]
    pub track_name: String,
    #[serde(rename = "artistName", default)]
    pub artist_name: String,
    #[serde(rename = "albumName", default)]
    pub album_name: String,
    pub duration: Option<f64>,
}
#[derive(Debug, Deserialize)]
struct LrcRedResponse {
    hits: Vec<LrcRedHit>,
}
#[derive(Debug, Deserialize)]
struct LrcRedHit {
    isrc: String,
    title: String,
    artist: String,
    album: String,
    duration: Option<f64>,
}
struct RecordingIdentity<'a> {
    title: &'a str,
    artist: &'a str,
    album: &'a str,
    duration: Option<f64>,
}
struct RequestedIdentity<'a> {
    title: &'a str,
    artist: &'a str,
    album: &'a str,
    duration_ms: u64,
}
pub fn fetch_lyrics(title: &str, artist: &str, duration_ms: u64) -> Result<String, String> {
    fetch_lyrics_cancellable(title, artist, duration_ms, None)
}
pub fn fetch_lyrics_cancellable(
    title: &str,
    artist: &str,
    duration_ms: u64,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<String, String> {
    fetch_lyrics_with_album_cancellable(title, artist, "", duration_ms, stop)
}
pub fn fetch_lyrics_with_album_cancellable(
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
    stop: Option<&std::sync::atomic::AtomicBool>,
) -> Result<String, String> {
    fetch_lyrics_with_album_until(title, artist, album, duration_ms, stop, || false)
}

pub fn fetch_lyrics_with_album_until(
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
    stop: Option<&std::sync::atomic::AtomicBool>,
    obsolete: impl Fn() -> bool + Sync,
) -> Result<String, String> {
    let check_cancelled = || {
        if obsolete() {
            Err("Lyrics search cancelled".into())
        } else {
            check_stop(stop)
        }
    };
    check_cancelled()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    let finished = std::sync::atomic::AtomicBool::new(false);
    let agent = ureq::AgentBuilder::new().build();
    let request = |url: &str| -> Result<ureq::Response, String> {
        for attempt in 0..2 {
            check_cancelled()?;
            if finished.load(std::sync::atomic::Ordering::Relaxed) {
                return Err("Lyrics search cancelled".into());
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err("Lyrics search timed out".into());
            }
            let response = agent
                .get(url)
                .set(
                    "User-Agent",
                    concat!(
                        "Orca/",
                        env!("CARGO_PKG_VERSION"),
                        " (https://github.com/shubham-pathak1/orca)"
                    ),
                )
                .timeout(remaining.min(Duration::from_secs(2)))
                .call();
            match response {
                Ok(value) => return Ok(value),
                Err(ureq::Error::Status(404, _)) => return Err("Lyrics not found".into()),
                Err(error) => {
                    let transient = matches!(
                        &error,
                        ureq::Error::Transport(_) | ureq::Error::Status(500..=504, _)
                    );
                    if attempt == 1 || !transient {
                        return Err(error.to_string());
                    }
                }
            }
        }
        unreachable!()
    };
    // Only two provider workers exist per lookup. Scoped threads always join,
    // and share the same deadline and cancellation boundary.
    let (red, lib) = provider_pair(
        || {
            let result = lookup_lrc_red(
                title,
                artist,
                album,
                duration_ms,
                stop,
                |url| read_response(request(url)?),
                |url| read_text_response(request(url)?),
            );
            if matches!(&result, Ok(Some(_))) {
                finished.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            result
        },
        || {
            lookup(title, artist, album, duration_ms, stop, |url| {
                read_response(request(url)?)
            })
        },
    );
    check_cancelled()?;
    choose_result(red, lib)
}
fn provider_pair(
    red: impl FnOnce() -> Result<Option<String>, String> + Send,
    lib: impl FnOnce() -> Result<String, String> + Send,
) -> (Result<Option<String>, String>, Result<String, String>) {
    std::thread::scope(|scope| {
        let red = scope.spawn(red);
        let lib = scope.spawn(lib);
        (
            red.join()
                .unwrap_or_else(|_| Err("Lyrics provider failed".into())),
            lib.join()
                .unwrap_or_else(|_| Err("Lyrics provider failed".into())),
        )
    })
}
fn choose_result(
    red: Result<Option<String>, String>,
    lib: Result<String, String>,
) -> Result<String, String> {
    if let Ok(Some(lyrics)) = red {
        return Ok(lyrics);
    }
    lib.map_err(|error| {
        if error == "No lyrics found for a matching recording" {
            red.err().unwrap_or(error)
        } else {
            error
        }
    })
}
#[cfg(test)]
fn lookup_with_providers(
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
    stop: Option<&std::sync::atomic::AtomicBool>,
    mut request_json: impl FnMut(&str) -> Result<serde_json::Value, String>,
    mut request_text: impl FnMut(&str) -> Result<String, String>,
) -> Result<String, String> {
    check_stop(stop)?;
    let red = lookup_lrc_red(
        title,
        artist,
        album,
        duration_ms,
        stop,
        &mut request_json,
        &mut request_text,
    );
    check_stop(stop)?;
    if let Ok(Some(lyrics)) = &red {
        return Ok(lyrics.clone());
    }
    lookup(title, artist, album, duration_ms, stop, request_json).map_err(|error| {
        if error == "No lyrics found for a matching recording" {
            red.err().unwrap_or(error)
        } else {
            error
        }
    })
}
fn lookup_lrc_red(
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
    stop: Option<&std::sync::atomic::AtomicBool>,
    mut request_json: impl FnMut(&str) -> Result<serde_json::Value, String>,
    mut request_text: impl FnMut(&str) -> Result<String, String>,
) -> Result<Option<String>, String> {
    let album = if placeholder_album(album) {
        ""
    } else {
        album.trim()
    };
    let primary_artist = artist.split(';').next().unwrap_or(artist).trim();
    let short_title = title_without_feature(title).unwrap_or(title);
    let fallback =
        (short_title != title || primary_artist != artist).then_some((short_title, primary_artist));
    let mut downloads = 0;
    for (search_title, search_artist) in [Some((title, artist)), fallback].into_iter().flatten() {
        check_stop(stop)?;
        let mut params = form_urlencoded::Serializer::new(String::new());
        params
            .append_pair("track", search_title)
            .append_pair("artist", search_artist);
        if !album.is_empty() {
            params.append_pair("album", album);
        }
        if duration_ms > 0 {
            params.append_pair("duration", &(duration_ms / 1000).to_string());
        }
        let value = request_json(&format!("https://lrc.red/match.json?{}", params.finish()))?;
        check_stop(stop)?;
        let mut hits = serde_json::from_value::<LrcRedResponse>(value)
            .map_err(|error| error.to_string())?
            .hits;
        hits.retain(|hit| {
            valid_isrc(&hit.isrc)
                && matches_identity_fields(
                    RecordingIdentity {
                        title: &hit.title,
                        artist: &hit.artist,
                        album: &hit.album,
                        duration: hit.duration,
                    },
                    RequestedIdentity {
                        title,
                        artist,
                        album,
                        duration_ms,
                    },
                )
        });
        hits.sort_by(|a, b| {
            let distance = |hit: &LrcRedHit| {
                hit.duration
                    .map(|d| (d * 1000.0 - duration_ms as f64).abs())
                    .unwrap_or(f64::MAX)
            };
            distance(a).total_cmp(&distance(b))
        });
        for hit in hits {
            if downloads >= 2 {
                break;
            }
            check_stop(stop)?;
            downloads += 1;
            let lyrics = request_text(&format!("https://lrc.red/s/{}.lrc", hit.isrc));
            check_stop(stop)?;
            if let Ok(lyrics) = lyrics {
                if has_timed_lines(&lyrics) {
                    return Ok(Some(lyrics));
                }
            }
        }
        if downloads >= 2 {
            break;
        }
    }
    Ok(None)
}
fn valid_isrc(value: &str) -> bool {
    value.len() == 12 && value.bytes().all(|byte| byte.is_ascii_alphanumeric())
}
fn has_timed_lines(value: &str) -> bool {
    value.lines().any(|line| {
        let bytes = line.as_bytes();
        bytes.len() >= 7
            && bytes[0] == b'['
            && bytes[1..3].iter().all(u8::is_ascii_digit)
            && bytes[3] == b':'
            && bytes[4..6].iter().all(u8::is_ascii_digit)
            && matches!(bytes[6], b'.' | b']')
    })
}
fn lookup(
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
    stop: Option<&std::sync::atomic::AtomicBool>,
    mut request: impl FnMut(&str) -> Result<serde_json::Value, String>,
) -> Result<String, String> {
    check_stop(stop)?;
    let album = if placeholder_album(album) {
        ""
    } else {
        album.trim()
    };
    let mut params = form_urlencoded::Serializer::new(String::new());
    params
        .append_pair("track_name", title)
        .append_pair("artist_name", artist);
    if !album.trim().is_empty() {
        params.append_pair("album_name", album);
    }
    if duration_ms > 0 {
        params.append_pair("duration", &(duration_ms / 1000).to_string());
    }
    let get =
        request(&format!("https://lrclib.net/api/get?{}", params.finish())).and_then(|value| {
            serde_json::from_value::<LrclibResponse>(value).map_err(|e| e.to_string())
        });
    check_stop(stop)?;
    let mut plain = None;
    let mut failure = None;
    match get {
        Ok(result) if matches_identity(&result, title, artist, album, duration_ms) => {
            if let Some(synced) = nonempty(result.synced_lyrics) {
                return Ok(synced);
            }
            plain = nonempty(result.plain_lyrics);
        }
        Err(error) => failure = Some(error),
        _ => {}
    }
    // Plain-only /get does not prove that synced lyrics are absent. A featured
    // credit in a local title may also be absent from the provider's title.
    let primary_artist = artist.split(';').next().unwrap_or(artist).trim();
    let short_title = title_without_feature(title).unwrap_or(title);
    let fallback =
        (short_title != title || primary_artist != artist).then_some((short_title, primary_artist));
    for (search_title, search_artist) in [Some((title, artist)), fallback].into_iter().flatten() {
        check_stop(stop)?;
        let params = form_urlencoded::Serializer::new(String::new())
            .append_pair("track_name", search_title)
            .append_pair("artist_name", search_artist)
            .finish();
        let search =
            request(&format!("https://lrclib.net/api/search?{params}")).and_then(|value| {
                serde_json::from_value::<Vec<LrclibResponse>>(value).map_err(|e| e.to_string())
            });
        check_stop(stop)?;
        match search {
            Ok(mut results) => {
                results.retain(|r| matches_identity(r, title, artist, album, duration_ms));
                results.sort_by(|a, b| {
                    let distance = |r: &LrclibResponse| {
                        r.duration
                            .map(|d| (d * 1000.0 - duration_ms as f64).abs())
                            .unwrap_or(f64::MAX)
                    };
                    distance(a).total_cmp(&distance(b))
                });
                for result in results {
                    if let Some(synced) = nonempty(result.synced_lyrics) {
                        return Ok(synced);
                    }
                    if plain.is_none() {
                        plain = nonempty(result.plain_lyrics);
                    }
                }
            }
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    plain
        .ok_or_else(|| failure.unwrap_or_else(|| "No lyrics found for a matching recording".into()))
}
fn nonempty(value: Option<String>) -> Option<String> {
    value.filter(|s| !s.trim().is_empty())
}
fn placeholder_album(album: &str) -> bool {
    matches!(
        album.trim().to_ascii_lowercase().as_str(),
        "" | "unknown album" | "single" | "ep"
    )
}
fn provider_artist(artist: &str) -> &str {
    let Some((name, roles)) = artist.trim().rsplit_once(" (") else {
        return artist;
    };
    let Some(roles) = roles.strip_suffix(')') else {
        return artist;
    };
    if roles.split(',').all(|role| {
        matches!(
            role.trim().to_ascii_lowercase().as_str(),
            "composer" | "lyricist" | "performer" | "vocalist"
        )
    }) {
        name
    } else {
        artist
    }
}
fn title_without_feature(title: &str) -> Option<&str> {
    let lower = title.to_ascii_lowercase();
    if !lower.ends_with(')') {
        return None;
    }
    [" (feat.", " (feat ", " (ft.", " (ft ", " (featuring "]
        .iter()
        .filter_map(|marker| lower.rfind(marker))
        .map(|at| title[..at].trim_end())
        .find(|base| !base.is_empty())
}
fn matches_identity(
    result: &LrclibResponse,
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
) -> bool {
    matches_identity_fields(
        RecordingIdentity {
            title: &result.track_name,
            artist: &result.artist_name,
            album: &result.album_name,
            duration: result.duration,
        },
        RequestedIdentity {
            title,
            artist,
            album,
            duration_ms,
        },
    )
}
fn matches_identity_fields(result: RecordingIdentity<'_>, request: RequestedIdentity<'_>) -> bool {
    use crate::media_identity::{album_matches, names_match};
    let result_artist = provider_artist(result.artist);
    let same_album = !request.album.is_empty() && album_matches(request.album, result.album);
    let soundtrack_title = |value: &str| {
        let lower = value.to_ascii_lowercase();
        if !lower.ends_with(')') {
            return None;
        }
        [" (uta from ", " (from "]
            .iter()
            .find_map(|suffix| lower.rfind(suffix).map(|at| value[..at].trim().to_owned()))
    };
    (names_match(request.title, result.title)
        || same_album
            && (soundtrack_title(result.title)
                .is_some_and(|base| names_match(request.title, &base))
                || soundtrack_title(request.title)
                    .is_some_and(|base| names_match(&base, result.title)))
        || title_without_feature(request.title).is_some_and(|base| names_match(base, result.title))
        || title_without_feature(result.title).is_some_and(|base| names_match(request.title, base)))
        && (names_match(request.artist, result_artist)
            || request
                .artist
                .split(';')
                .any(|a| names_match(a, result_artist)))
        && (request.album.is_empty()
            || album_matches(request.album, result.album)
            || title_without_feature(request.album)
                .is_some_and(|base| album_matches(base, result.album)))
        && (request.duration_ms == 0
            || result.duration.is_some_and(|d| {
                d.is_finite()
                    && d > 0.0
                    && (d * 1000.0 - request.duration_ms as f64).abs() <= 3000.0
            }))
}
fn check_stop(stop: Option<&std::sync::atomic::AtomicBool>) -> Result<(), String> {
    if stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed)) {
        return Err("Lyrics search cancelled".into());
    }
    Ok(())
}
fn read_response<T: serde::de::DeserializeOwned>(response: ureq::Response) -> Result<T, String> {
    let bytes = read_bounded(response)?;
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}
fn read_text_response(response: ureq::Response) -> Result<String, String> {
    String::from_utf8(read_bounded(response)?).map_err(|e| e.to_string())
}
fn read_bounded(response: ureq::Response) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > 1024 * 1024 {
        return Err("Lyrics response exceeds 1 MB".into());
    }
    Ok(bytes)
}
#[cfg(test)]
mod tests;
