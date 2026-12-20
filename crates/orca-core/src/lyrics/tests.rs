use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
fn result(title: &str, duration: f64, synced: Option<&str>) -> serde_json::Value {
    json!({"trackName":title,"artistName":"Artist","albumName":"Album","duration":duration,"syncedLyrics":synced,"plainLyrics":"Plain text"})
}
#[test]
#[ignore = "contacts public providers; no user files or audio devices"]
fn live_lrc_lookup_budget_and_short_soundtrack_title() {
    for (title, artist, album, duration) in [
        ("Backlight", "Ado", "UTA'S SONGS ONE PIECE FILM RED", 237667),
        ("Lovely Day", "Bill Withers", "", 257000),
    ] {
        let start = std::time::Instant::now();
        let lyrics =
            fetch_lyrics_with_album_cancellable(title, artist, album, duration, None).unwrap();
        eprintln!("{title}: {:?}", start.elapsed());
        assert!(has_timed_lines(&lyrics));
        assert!(!lyrics.contains("<tt "));
        assert!(start.elapsed() < Duration::from_secs(9));
    }
}
#[test]
fn providers_start_together_and_validated_red_result_keeps_priority() {
    let (red_ready, red_rx) = std::sync::mpsc::channel();
    let (lib_ready, lib_rx) = std::sync::mpsc::channel();
    let (red, lib) = provider_pair(
        move || {
            red_ready.send(()).unwrap();
            lib_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            Ok(Some("Red lyrics".into()))
        },
        move || {
            lib_ready.send(()).unwrap();
            red_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            Ok("LRCLIB lyrics".into())
        },
    );
    assert_eq!(choose_result(red, lib).unwrap(), "Red lyrics");
    assert_eq!(
        choose_result(Err("offline".into()), Ok("Fallback".into())).unwrap(),
        "Fallback"
    );
    let stop = AtomicBool::new(true);
    assert!(
        fetch_lyrics_cancellable("Song", "Artist", 1000, Some(&stop))
            .unwrap_err()
            .contains("cancelled")
    );
}
#[test]
fn soundtrack_descriptors_match_only_with_same_album_artist_and_duration() {
    let mut value = LrclibResponse {
        track_name: "Backlight (UTA from ONE PIECE FILM RED)".into(),
        artist_name: "Ado".into(),
        album_name: "UTA'S SONGS ONE PIECE FILM RED".into(),
        duration: Some(237.667),
        synced_lyrics: None,
        plain_lyrics: None,
    };
    assert!(matches_identity(
        &value,
        "Backlight",
        "Ado",
        "UTA'S SONGS ONE PIECE FILM RED",
        237667
    ));
    assert!(!matches_identity(
        &value,
        "Backlight",
        "Ado",
        "Other album",
        237667
    ));
    assert!(!matches_identity(
        &value,
        "Backlight",
        "Ado",
        "UTA'S SONGS ONE PIECE FILM RED",
        250000
    ));
    value.track_name = "Backlight (Live)".into();
    assert!(!matches_identity(
        &value,
        "Backlight",
        "Ado",
        "UTA'S SONGS ONE PIECE FILM RED",
        237667
    ));
    assert!(has_timed_lines("[00:01]Lyrics"));
}
#[test]
fn placeholder_album_and_provider_roles_keep_recording_checks_strict() {
    assert!(placeholder_album("Single"));
    assert!(placeholder_album("Unknown Album"));
    assert!(!placeholder_album("The Singles"));
    let value = LrclibResponse {
        track_name: "Song".into(),
        artist_name: "Artist (Composer, Lyricist)".into(),
        album_name: "Album".into(),
        duration: Some(120.0),
        synced_lyrics: None,
        plain_lyrics: None,
    };
    assert!(matches_identity(&value, "Song", "Artist", "Album", 120000));
    assert!(!matches_identity(
        &value,
        "Song (Live)",
        "Artist",
        "Album",
        120000
    ));
    assert!(!matches_identity(
        &value,
        "Song",
        "Other artist",
        "Album",
        120000
    ));
    assert!(!matches_identity(
        &value,
        "Song",
        "Artist",
        "Other album",
        120000
    ));
    assert_eq!(
        provider_artist("Artist (feat. Guest)"),
        "Artist (feat. Guest)"
    );
}
#[test]
fn plain_get_searches_all_recordings_and_prefers_matching_synced_lyrics() {
    let mut replies = vec![
        Ok(result("Song", 120.0, None)),
        Ok(json!([
            result("Different song", 120.0, Some("wrong title")),
            result("Song", 180.0, Some("wrong duration")),
            result("Song", 120.0, None),
            result("Song", 121.0, Some("[00:01.00]Synced text"))
        ])),
    ]
    .into_iter();
    let mut calls = Vec::new();
    assert_eq!(
        lookup("Song", "Artist", "Album", 120000, None, |url| {
            calls.push(url.to_owned());
            replies.next().unwrap()
        })
        .unwrap(),
        "[00:01.00]Synced text"
    );
    assert_eq!(calls.len(), 2);
    assert!(calls[0].contains("duration=120") && calls[0].contains("album_name=Album"));
}
#[test]
fn synced_get_avoids_search_and_plain_get_survives_search_failure() {
    let mut calls = 0;
    assert_eq!(
        lookup("Song", "Artist", "Album", 120000, None, |_| {
            calls += 1;
            Ok(result("Song", 120.0, Some("[00:01.00]Synced")))
        })
        .unwrap(),
        "[00:01.00]Synced"
    );
    assert_eq!(calls, 1);
    let mut replies = vec![Ok(result("Song", 120.0, None)), Err("offline".into())].into_iter();
    assert_eq!(
        lookup("Song", "Artist", "Album", 120000, None, |_| replies
            .next()
            .unwrap())
        .unwrap(),
        "Plain text"
    );
}
#[test]
fn unknown_album_placeholder_does_not_reject_a_real_release() {
    let lyrics = lookup("Song", "Artist", "Unknown Album", 120000, None, |url| {
        assert!(!url.contains("album_name="));
        Ok(result("Song", 120.0, Some("[00:01.00]Synced")))
    })
    .unwrap();
    assert_eq!(lyrics, "[00:01.00]Synced");
}
#[test]
fn featured_title_and_multiple_artists_retry_without_losing_identity_checks() {
    let mut calls = Vec::new();
    let result = json!({"trackName":"visa","artistName":"again&again","albumName":"visa - Single","duration":166.0,"syncedLyrics":"[00:01.00]Matched"});
    let replies = vec![
        Err("Lyrics not found".into()),
        Ok(json!([])),
        Ok(json!([result])),
    ];
    let mut replies = replies.into_iter();
    let lyrics = lookup(
        "visa (feat. Abhi The Nomad)",
        "again&again; Abhi The Nomad",
        "visa (feat. Abhi The Nomad)",
        166_000,
        None,
        |url| {
            calls.push(url.to_owned());
            replies.next().unwrap()
        },
    )
    .unwrap();
    assert_eq!(lyrics, "[00:01.00]Matched");
    assert!(calls[2].contains("track_name=visa&artist_name=again%26again"));
    let wrong = LrclibResponse {
        synced_lyrics: Some("wrong".into()),
        plain_lyrics: None,
        track_name: "visa".into(),
        artist_name: "someone else".into(),
        album_name: "visa - Single".into(),
        duration: Some(166.0),
    };
    assert!(!matches_identity(
        &wrong,
        "visa (feat. Abhi The Nomad)",
        "again&again; Abhi The Nomad",
        "visa (feat. Abhi The Nomad)",
        166_000,
    ));
}
#[test]
fn cancellation_never_contacts_lrclib_or_returns_a_partial_result() {
    let stop = AtomicBool::new(true);
    assert!(lookup("Song", "Artist", "", 0, Some(&stop), |_| panic!(
        "no network"
    ))
    .unwrap_err()
    .contains("cancelled"));
    stop.store(false, Ordering::Relaxed);
    assert!(lookup("Song", "Artist", "Album", 120000, Some(&stop), |_| {
        stop.store(true, Ordering::Relaxed);
        Ok(result("Song", 120.0, None))
    })
    .unwrap_err()
    .contains("cancelled"));
}
#[test]
fn lrc_red_word_timing_wins_when_recording_matches() {
    let mut urls = Vec::new();
    let lyrics = lookup_with_providers(
        "Backslide",
        "twenty one pilots",
        "Clancy",
        180_000,
        None,
        |url| {
            urls.push(url.to_owned());
            Ok(json!({"hits":[
                {"isrc":"USAT22402064","title":"Backslide","artist":"twenty one pilots","album":"Other album","duration":180},
                {"isrc":"USAT22401698","title":"Backslide","artist":"twenty one pilots","album":"Clancy","duration":180}
            ]}))
        },
        |url| {
            assert_eq!(url, "https://lrc.red/s/USAT22401698.lrc");
            Ok("[00:00.05]<00:00.05>Word <00:00.43>timing".into())
        },
    )
    .unwrap();
    assert!(lyrics.contains("<00:00.43>"));
    assert_eq!(urls.len(), 1);
    assert!(urls[0].contains("album=Clancy&duration=180"));
}
#[test]
fn lrc_red_rejects_wrong_recordings_and_uses_lrclib() {
    let mut urls = Vec::new();
    let lyrics = lookup_with_providers(
        "Song",
        "Artist",
        "Album",
        120_000,
        None,
        |url| {
            urls.push(url.to_owned());
            if url.contains("lrc.red") {
                Ok(json!({"hits":[
                    {"isrc":"USAT22401698","title":"Song","artist":"Other","album":"Album","duration":120},
                    {"isrc":"USAT22401699","title":"Song","artist":"Artist","album":"Album","duration":160},
                    {"isrc":"../../unsafe","title":"Song","artist":"Artist","album":"Album","duration":120}
                ]}))
            } else {
                Ok(result("Song", 120.0, Some("[00:01.00]LRCLIB")))
            }
        },
        |_| panic!("no LRC.RED file should be requested"),
    )
    .unwrap();
    assert_eq!(lyrics, "[00:01.00]LRCLIB");
    assert_eq!(urls.len(), 2);
}
#[test]
fn lrc_red_skips_unavailable_candidate_before_falling_back() {
    let mut downloads = 0;
    let lyrics = lookup_with_providers(
        "Song",
        "Artist",
        "Album",
        120_000,
        None,
        |url| {
            assert!(url.contains("lrc.red"), "LRCLIB should not be needed");
            Ok(json!({"hits":[
                {"isrc":"USAT22401698","title":"Song","artist":"Artist","album":"Album","duration":120},
                {"isrc":"USAT22401699","title":"Song","artist":"Artist","album":"Album","duration":121}
            ]}))
        },
        |url| {
            downloads += 1;
            if url.contains("USAT22401698") {
                Err("Lyrics not found".into())
            } else {
                Ok("[00:01.00]Matched".into())
            }
        },
    )
    .unwrap();
    assert_eq!(lyrics, "[00:01.00]Matched");
    assert_eq!(downloads, 2);
}
#[test]
fn lrc_red_failure_falls_back_and_cancellation_stops_before_lrclib() {
    let lyrics = lookup_with_providers(
        "Song",
        "Artist",
        "Album",
        120_000,
        None,
        |url| {
            if url.contains("lrc.red") {
                Err("unavailable".into())
            } else {
                Ok(result("Song", 120.0, Some("[00:01.00]LRCLIB")))
            }
        },
        |_| panic!("no LRC.RED file should be requested"),
    )
    .unwrap();
    assert_eq!(lyrics, "[00:01.00]LRCLIB");
    let stop = AtomicBool::new(false);
    let error = lookup_with_providers(
        "Song",
        "Artist",
        "Album",
        120_000,
        Some(&stop),
        |_| {
            stop.store(true, Ordering::Relaxed);
            Ok(json!({"hits":[]}))
        },
        |_| panic!("cancelled lookup must not download lyrics"),
    )
    .unwrap_err();
    assert!(error.contains("cancelled"));
}
#[test]
fn search_rejects_other_artists_albums_and_missing_identity() {
    let mut wrong = result("Song", 120.0, Some("wrong artist"));
    wrong["artistName"] = json!("Other artist");
    let mut wrong_album = result("Song", 120.0, Some("wrong album"));
    wrong_album["albumName"] = json!("Album Live");
    let mut replies = vec![
        Err("Lyrics not found".into()),
        Ok(json!([wrong, wrong_album, {"syncedLyrics":"no identity"}])),
    ]
    .into_iter();
    assert!(lookup("Song", "Artist", "Album", 120000, None, |_| replies
        .next()
        .unwrap())
    .is_err());
}
