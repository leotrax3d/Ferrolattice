//! Plays the 4 s synthetic clip of the mock backend (320x180, 15 fps, H.264
//! main profile with B-frames, AAC-LC) and checks frames, position, seeking
//! and the end. Works without a sound card (a wall clock takes over).

use std::{
    path::{Path, PathBuf},
    sync::mpsc,
    time::{Duration, Instant},
};

use ferrolattice_video::{Failure, Player, Update};

fn clip() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../ferrolattice-core/assets/mock-clip.mp4")
}

#[test]
fn probe_reports_the_clip() {
    let info = Player::probe(&clip()).expect("clip is supported");
    assert_eq!((info.width, info.height), (320, 180));
    assert!((3_900..=4_100).contains(&info.duration_ms), "{info:?}");
    assert!(info.has_audio);
}

#[test]
fn other_files_are_unsupported_or_unreadable() {
    let dir = std::env::temp_dir().join("ferrolattice-video-test-not-mp4");
    std::fs::write(&dir, b"this is not a video").expect("write");
    assert_eq!(Player::probe(&dir).unwrap_err(), Failure::Unsupported);
    let _ = std::fs::remove_file(&dir);
    assert_eq!(
        Player::probe(Path::new("/nonexistent/video.mp4")).unwrap_err(),
        Failure::Unreadable
    );
}

#[test]
fn plays_seeks_and_ends() {
    let (tx, rx) = mpsc::channel();
    let (player, _) = Player::start(&clip(), 1280, move |update| {
        let _ = tx.send(update);
    })
    .expect("start");
    let started = Instant::now();
    let mut frames = 0;
    let mut last_position = 0;
    loop {
        match rx.recv_timeout(Duration::from_secs(10)).expect("update") {
            Update::Frame(frame) => {
                assert_eq!((frame.width, frame.height), (320, 180));
                assert_eq!(frame.rgba.len(), 320 * 180 * 4);
                frames += 1;
            }
            Update::Position(ms) => last_position = ms,
            Update::Ended => break,
            Update::Failed => panic!("failed"),
        }
    }
    // Real-time pacing: about 4 s, not instantly and not much slower.
    let elapsed = started.elapsed();
    assert!(elapsed > Duration::from_millis(3_000), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(8), "{elapsed:?}");
    assert!(frames >= 55, "{frames} frames");
    assert!(last_position >= 3_900, "{last_position}");

    // Playing again starts over; seek to the middle shows a frame at once.
    player.pause();
    player.seek(2_000);
    let frame = loop {
        if let Update::Frame(f) = rx.recv_timeout(Duration::from_secs(5)).expect("frame") {
            break f;
        }
    };
    assert_eq!(frame.width, 320);
    player.play();
    loop {
        match rx.recv_timeout(Duration::from_secs(10)).expect("update") {
            Update::Ended => break,
            Update::Failed => panic!("failed"),
            _ => {}
        }
    }
}

#[test]
fn big_pictures_are_scaled_down() {
    let (tx, rx) = mpsc::channel();
    let (_player, _) = Player::start(&clip(), 160, move |update| {
        let _ = tx.send(update);
    })
    .expect("start");
    let frame = loop {
        if let Update::Frame(f) = rx.recv_timeout(Duration::from_secs(5)).expect("frame") {
            break f;
        }
    };
    assert!(
        frame.width <= 160 && frame.height <= 160,
        "{}x{}",
        frame.width,
        frame.height
    );
    assert_eq!(frame.rgba.len(), (frame.width * frame.height * 4) as usize);
}
