use super::*;
use std::time::Duration;

#[test]
fn enclosing_deadline_and_cancellation_are_shared_without_renewal() {
    let cancelled = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + Duration::from_secs(5);
    let engine = Engine::quiet(Config {
        device: DeviceConfig::default(),
        deadline: Some(deadline),
        cancelled: Arc::clone(&cancelled),
        artists: crate::engine::default_artist_settings,
    });
    let first = engine.control(120);
    let second = engine.control(1800);
    assert_eq!(first.deadline, deadline);
    assert_eq!(second.deadline, deadline);
    assert!(Arc::ptr_eq(&first.cancelled, &cancelled));
    assert!(Arc::ptr_eq(&second.cancelled, &cancelled));
    cancelled.store(true, Ordering::Relaxed);
    assert!(first.check().is_err());
    assert!(engine.check().is_err());
}

#[tokio::test]
async fn nested_engine_observers_remain_scoped_to_their_caller() {
    let outer_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let inner_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let outer_sink = Arc::clone(&outer_count);
    let inner_sink = Arc::clone(&inner_count);
    let outer = Engine::new(test_engine().config, move |_| {
        outer_sink.fetch_add(1, Ordering::Relaxed);
        Ok(())
    });
    let inner = Engine::new(test_engine().config, move |_| {
        inner_sink.fetch_add(1, Ordering::Relaxed);
        Ok(())
    });
    outer
        .scope(async {
            observe(Event::ReadingSavedSnapshot).unwrap();
            inner
                .scope(async {
                    observe(Event::ComparingSources).unwrap();
                })
                .await;
            observe(Event::ReadingSavedSnapshot).unwrap();
        })
        .await;
    observe(Event::ComparingSources).unwrap();
    assert_eq!(outer_count.load(Ordering::Relaxed), 2);
    assert_eq!(inner_count.load(Ordering::Relaxed), 1);
}

#[test]
fn artist_settings_come_from_the_config_once_a_run() {
    static READS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let engine = Engine::quiet(Config {
        device: DeviceConfig::default(),
        deadline: None,
        cancelled: Arc::new(AtomicBool::new(false)),
        artists: || {
            READS.fetch_add(1, Ordering::SeqCst);
            Ok(super::ArtistSettings {
                album_artist: super::AlbumArtistMode::Tags,
                separator: " & ".into(),
            })
        },
    });
    for _ in 0..2 {
        let settings = engine.clone().artist_settings().unwrap();
        assert_eq!(settings.album_artist, super::AlbumArtistMode::Tags);
        assert_eq!(settings.separator, " & ");
    }
    assert_eq!(READS.load(Ordering::SeqCst), 1);
    // A setting that cannot be used stops what needs it, every time.
    let refused = Engine::quiet(Config {
        device: DeviceConfig::default(),
        deadline: None,
        cancelled: Arc::new(AtomicBool::new(false)),
        artists: || anyhow::bail!("unusable"),
    });
    assert!(refused.artist_settings().is_err());
    assert!(refused.artist_settings().is_err());
    // Preloaded settings avoid reading config.json again.
    let preloaded = Engine::quiet(Config {
        device: DeviceConfig::default(),
        deadline: None,
        cancelled: Arc::new(AtomicBool::new(false)),
        artists: || anyhow::bail!("loader must not be called when settings are preloaded"),
    })
    .with_artist_settings(super::ArtistSettings {
        album_artist: super::AlbumArtistMode::Tags,
        separator: " / ".into(),
    });
    let settings = preloaded.artist_settings().unwrap();
    assert_eq!(settings.album_artist, super::AlbumArtistMode::Tags);
    assert_eq!(settings.separator, " / ");
}
