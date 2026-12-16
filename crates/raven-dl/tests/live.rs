//! Live tests against public URLs. They need network access and are skipped
//! by default; run them with `cargo test -p raven-dl --test live -- --ignored`.

use std::sync::Arc;

use raven_dl::{Extracted, MediaInfo, Options, Raven, Silent};

fn raven() -> Raven {
    Raven::new(Options::default(), Arc::new(Silent)).expect("client")
}

async fn media(url: &str) -> MediaInfo {
    match raven().extract(url).await.unwrap_or_else(|e| panic!("{url}: {e}")) {
        Extracted::Media(m) => *m,
        other => panic!("{url}: expected a single video, got {other:?}"),
    }
}

#[tokio::test]
#[ignore = "network"]
async fn youtube_video() {
    let info = media("https://www.youtube.com/watch?v=jNQXAC9IVRw").await;
    assert_eq!(info.id, "jNQXAC9IVRw");
    assert_eq!(info.title, "Me at the zoo");
    assert_eq!(info.duration, Some(19.0));
    assert!(info.formats.iter().any(|f| f.is_audio_only()), "no audio-only formats");
    assert!(info.formats.iter().any(|f| f.is_video_only()), "no video-only formats");
    let r = raven();
    let mut info = info;
    r.sort_formats(&mut info).unwrap();
    let sel = r.select_formats(&info).unwrap();
    assert!(!sel.is_empty());
}

#[tokio::test]
#[ignore = "network"]
async fn youtube_short_url() {
    let info = media("https://youtu.be/jNQXAC9IVRw").await;
    assert_eq!(info.id, "jNQXAC9IVRw");
}

#[tokio::test]
#[ignore = "network"]
async fn tiktok_video() {
    let info = media("https://www.tiktok.com/@patroxofficial/video/6742501081818877190").await;
    assert_eq!(info.id, "6742501081818877190");
    assert!(info.uploader.is_some(), "uploader handle missing");
    assert!(!info.formats.is_empty());
}

#[tokio::test]
#[ignore = "network"]
async fn instagram_post() {
    let info = media("https://instagram.com/p/aye83DjauH/").await;
    assert_eq!(info.id, "aye83DjauH");
    assert_eq!(info.channel.as_deref(), Some("naomipq"));
    assert_eq!(info.timestamp, Some(1371748545));
    assert!(!info.formats.is_empty());
}
