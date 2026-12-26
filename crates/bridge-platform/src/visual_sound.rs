//! Where the sound of a film or a web page goes.
//!
//! The picture and the sound of a film come out of one `ffmpeg`, so its decoder lives in the video
//! session of `bridge-encoder`; a page lives in the browser engine. The mixer reads the sound of both
//! as an audio session, and [`VisualSounds`] joins the two. Opening the audio session of an
//! [`AudioKey::Video`] or an [`AudioKey::Page`] only registers its sink under the key of the picture
//! ([`VisualSoundSessions`]). Whoever makes the picture looks the sink up and writes the sound into
//! it. Dropping the audio session removes the sink. With no sink the picture still plays, and its
//! sound is dropped.
//!
//! The mix also holds the picture whose sound it reads: the audio session subscribes to the same
//! picture session as the renderer (the same [`SessionKey`]), so the film decodes and the page stays
//! on air when the renderer sleeps. It is one session: the renderer joins and leaves it without a
//! restart. The share ends as soon as the mix lets go of the key (not after the linger time), so a
//! film nobody shows still pauses.
//!
//! The registry never blocks the decoder, the engine or the mixer on each other.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use crate::audio_live::{AudioKey, AudioSink};
use crate::audio_manager::{AudioSession, AudioSessionFactory};
use crate::browser::BrowserKey;
use crate::live::{LiveError, LiveStatus};
use crate::manager::{SessionKey, SourceManager, Subscription};
use crate::video::VideoKey;

#[derive(Debug)]
struct Attached {
    sink: AudioSink,
    generation: u64,
}

#[derive(Debug, Default)]
struct Inner {
    sinks: Mutex<HashMap<SessionKey, Attached>>,
    /// The last number handed out. A sink that is registered again gets a larger one.
    generation: AtomicU64,
    /// The source manager that opens the pictures. Weak: its sessions hold this registry.
    pictures: Mutex<Weak<SourceManager>>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, HashMap<SessionKey, Attached>> {
        self.sinks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The audio sinks that films and pages play into, by the key of their picture. Clones share the registry.
#[derive(Clone, Default)]
pub struct VisualSounds {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for VisualSounds {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VisualSounds")
            .field("keys", &self.inner.lock().len())
            .finish()
    }
}

/// The sink registered for a key, and which registration it is.
#[derive(Debug, Clone)]
pub struct SoundTarget {
    /// Where the sound is written: [`AudioSink::start`] opens its ring.
    pub sink: AudioSink,
    /// Changes whenever a sink is registered for the key, so whoever wrote into the
    /// previous one knows to open the new one.
    pub generation: u64,
}

impl VisualSounds {
    /// Says which source manager opens the pictures. The mix subscribes there to the
    /// picture whose sound it reads, so it runs without a consumer of the renderer.
    pub fn set_pictures(&self, manager: &Arc<SourceManager>) {
        *self.inner.pictures.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(manager);
    }

    /// Registers `sink` for the picture `key`. A sink that was there before is replaced. The registration ends
    /// when the returned guard is dropped.
    pub fn attach(&self, key: SessionKey, sink: AudioSink) -> Attachment {
        let generation = self.inner.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.inner.lock().insert(key.clone(), Attached { sink, generation });
        Attachment {
            inner: Arc::clone(&self.inner),
            key,
            generation,
            share: Mutex::new(None),
        }
    }

    /// The sink registered for the film `key` now, if any. The scene preview's copy of a film never has
    /// one: its sound must not reach the mix.
    pub fn target(&self, key: &VideoKey) -> Option<SoundTarget> {
        if key.preview {
            return None;
        }
        self.sink_of(&SessionKey::Video(key.clone()))
    }

    /// The sink registered for the page `key` now, if any.
    pub fn page_target(&self, key: &BrowserKey) -> Option<SoundTarget> {
        self.sink_of(&SessionKey::Browser(key.clone()))
    }

    fn sink_of(&self, key: &SessionKey) -> Option<SoundTarget> {
        self.inner.lock().get(key).map(|attached| SoundTarget {
            sink: attached.sink.clone(),
            generation: attached.generation,
        })
    }

    /// Keys that have a sink.
    pub fn len(&self) -> usize {
        self.inner.lock().len()
    }

    /// Whether no key has a sink.
    pub fn is_empty(&self) -> bool {
        self.inner.lock().is_empty()
    }
}

/// A registered sink. Dropping it removes the sink, unless another one took its place.
#[derive(Debug)]
pub struct Attachment {
    inner: Arc<Inner>,
    key: SessionKey,
    generation: u64,
    /// The picture, held while the mix reads the sound.
    share: Mutex<Option<Subscription>>,
}

impl Drop for Attachment {
    fn drop(&mut self) {
        let mut sinks = self.inner.lock();
        if sinks
            .get(&self.key)
            .is_some_and(|attached| attached.generation == self.generation)
        {
            sinks.remove(&self.key);
        }
    }
}

impl AudioSession for Attachment {
    fn consumers_changed(&self, count: usize) {
        let mut share = self.share.lock().unwrap_or_else(PoisonError::into_inner);
        if count == 0 {
            *share = None;
        } else if share.is_none() {
            let manager = self
                .inner
                .pictures
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .upgrade();
            // Never blocks: the manager thread opens the session.
            *share = manager.map(|manager| manager.acquire(self.key.clone()));
        }
    }
}

/// Opens the audio sessions of films and pages, and every other key with `inner`.
pub struct VisualSoundSessions {
    sounds: VisualSounds,
    inner: Box<dyn AudioSessionFactory>,
}

impl std::fmt::Debug for VisualSoundSessions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("VisualSoundSessions").finish_non_exhaustive()
    }
}

impl VisualSoundSessions {
    /// Registers the sinks of [`AudioKey::Video`] and [`AudioKey::Page`] sessions in `sounds`.
    pub fn new(sounds: VisualSounds, inner: Box<dyn AudioSessionFactory>) -> Self {
        Self { sounds, inner }
    }
}

impl AudioSessionFactory for VisualSoundSessions {
    fn open(&self, key: &AudioKey, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
        let picture = match key {
            AudioKey::Video(film) => SessionKey::Video(film.clone()),
            AudioKey::Page(page) => SessionKey::Browser(page.clone()),
            other => return self.inner.open(other, sink),
        };
        // The one who plays starts the ring and says `Live` with the first packet.
        sink.set_status(LiveStatus::Starting);
        Ok(Box::new(self.sounds.attach(picture, sink)))
    }
}

#[cfg(test)]
mod tests {
    use bridge_project::Rate;

    use super::*;
    use crate::audio_live::AudioFormat;
    use crate::audio_manager::{AudioManager, NoAudioSessions};
    use crate::manager::{SessionKey, SourceManager};

    fn key(sha: &str) -> VideoKey {
        VideoKey {
            sha256: sha.to_owned(),
            start_ms: 0,
            end_ms: None,
            looping: true,
            rate_milli: 1000,
            fps: Rate::from_fps(30.0),
            restart_on_activate: false,
            autoplay: true,
            sound: true,
            preview: false,
        }
    }

    #[test]
    fn the_sink_is_there_while_the_attachment_lives() {
        let sounds = VisualSounds::default();
        assert!(sounds.target(&key("a")).is_none());
        let (sink, live) = AudioSink::new();
        let attachment = sounds.attach(SessionKey::Video(key("a")), sink);
        let target = sounds.target(&key("a")).expect("a sink");
        // The decoder writes into the sink and the mixer reads what it wrote.
        let mut writer = target.sink.start(AudioFormat::new(48_000, 2).expect("format"));
        writer.write(&[0.5; 960], Some(0));
        assert_eq!(live.take_reader().expect("reader").available_frames(), 480);
        assert!(sounds.target(&key("b")).is_none());
        drop(attachment);
        assert!(sounds.target(&key("a")).is_none());
        assert!(sounds.is_empty());
    }

    /// A film open in the scene preview adds nothing to the mix, also while Program's copy of it
    /// has a sink.
    #[test]
    fn the_preview_copy_of_a_film_never_has_a_sink() {
        let sounds = VisualSounds::default();
        let (sink, _live) = AudioSink::new();
        let _attachment = sounds.attach(SessionKey::Video(key("a")), sink);
        assert!(sounds.target(&key("a")).is_some());
        assert!(sounds.target(&key("a").for_preview()).is_none());
        let (sink, _live) = AudioSink::new();
        let preview = VideoKey {
            preview: true,
            ..key("a")
        };
        let _attachment = sounds.attach(SessionKey::Video(preview.clone()), sink);
        assert!(sounds.target(&preview).is_none());
    }

    #[test]
    fn a_new_attachment_gets_a_new_number_and_the_old_sink_is_gone() {
        let sounds = VisualSounds::default();
        let (first_sink, _first) = AudioSink::new();
        let first = sounds.attach(SessionKey::Video(key("a")), first_sink);
        let before = sounds.target(&key("a")).expect("a sink").generation;
        drop(first);
        let (second_sink, second_live) = AudioSink::new();
        let second = sounds.attach(SessionKey::Video(key("a")), second_sink);
        let after = sounds.target(&key("a")).expect("a sink");
        assert_ne!(before, after.generation);
        // It is the new sink: what the decoder writes reaches the new session.
        after
            .sink
            .start(AudioFormat::new(48_000, 1).expect("format"))
            .write(&[0.1; 480], Some(0));
        assert_eq!(second_live.take_reader().expect("reader").available_frames(), 480);
        drop(second);
        assert!(sounds.is_empty());
    }

    #[test]
    fn an_old_attachment_that_is_dropped_late_leaves_the_new_sink_alone() {
        let sounds = VisualSounds::default();
        let (old_sink, _old) = AudioSink::new();
        let old = sounds.attach(SessionKey::Video(key("a")), old_sink);
        let (new_sink, _new) = AudioSink::new();
        let new = sounds.attach(SessionKey::Video(key("a")), new_sink);
        let generation = sounds.target(&key("a")).expect("a sink").generation;
        drop(old);
        assert_eq!(sounds.target(&key("a")).expect("the new sink").generation, generation);
        drop(new);
        assert!(sounds.is_empty());
    }

    #[test]
    fn closing_and_reopening_an_audio_session_registers_a_new_sink() {
        let sounds = VisualSounds::default();
        let manager = AudioManager::manual(
            Box::new(VisualSoundSessions::new(sounds.clone(), Box::new(NoAudioSessions))),
            std::time::Duration::from_secs(10),
            std::time::Duration::from_secs(2),
        );
        let subscription = manager.acquire(AudioKey::Video(key("a")));
        manager.sweep(std::time::Instant::now());
        let first = sounds.target(&key("a")).expect("registered when the session opens");
        drop(subscription);
        // Past the linger time the session closes, and the sink goes with it.
        manager.sweep(std::time::Instant::now() + std::time::Duration::from_secs(11));
        assert!(sounds.target(&key("a")).is_none());
        let subscription = manager.acquire(AudioKey::Video(key("a")));
        manager.sweep(std::time::Instant::now());
        let second = sounds.target(&key("a")).expect("registered again");
        assert_ne!(first.generation, second.generation);
        drop(subscription);
    }

    /// A picture session that counts what the manager tells it.
    #[derive(Default)]
    struct Counted {
        opened: std::sync::atomic::AtomicUsize,
        consumers: std::sync::atomic::AtomicUsize,
        changes: std::sync::atomic::AtomicUsize,
    }

    struct CountedSession(Arc<Counted>);

    impl crate::manager::Session for CountedSession {
        fn consumers_changed(&self, count: usize) {
            self.0.consumers.store(count, Ordering::SeqCst);
            self.0.changes.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct CountedFactory(Arc<Counted>);

    impl crate::manager::SessionFactory for CountedFactory {
        fn open(
            &self,
            _: &SessionKey,
            _: crate::live::LiveSink,
        ) -> Result<Box<dyn crate::manager::Session>, LiveError> {
            self.0.opened.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(CountedSession(Arc::clone(&self.0))))
        }
    }

    struct Rig {
        pictures: Arc<SourceManager>,
        counted: Arc<Counted>,
        audio: AudioManager,
        sounds: VisualSounds,
    }

    fn rig() -> Rig {
        let counted = Arc::new(Counted::default());
        let pictures = Arc::new(SourceManager::manual(
            Box::new(CountedFactory(Arc::clone(&counted))),
            std::time::Duration::from_secs(10),
            std::time::Duration::from_secs(2),
        ));
        let sounds = VisualSounds::default();
        sounds.set_pictures(&pictures);
        let audio = AudioManager::manual(
            Box::new(VisualSoundSessions::new(sounds.clone(), Box::new(NoAudioSessions))),
            std::time::Duration::from_secs(10),
            std::time::Duration::from_secs(2),
        );
        Rig {
            pictures,
            counted,
            audio,
            sounds,
        }
    }

    fn consumers(rig: &Rig) -> usize {
        rig.counted.consumers.load(Ordering::SeqCst)
    }

    #[test]
    fn the_mix_holds_the_picture_of_its_film_while_it_reads_the_sound() {
        let rig = rig();
        let sound = rig.audio.acquire(AudioKey::Video(key("a")));
        rig.audio.sweep(std::time::Instant::now());
        // The mix alone: the picture session is open with one consumer, and no renderer asked.
        rig.pictures.sweep(std::time::Instant::now());
        assert_eq!(rig.counted.opened.load(Ordering::SeqCst), 1);
        assert_eq!(consumers(&rig), 1);
        // The renderer joins and leaves: the same session, and it never reaches zero.
        let renderer = rig.pictures.acquire(SessionKey::Video(key("a")));
        rig.pictures.sweep(std::time::Instant::now());
        assert_eq!(consumers(&rig), 2);
        drop(renderer);
        assert_eq!(consumers(&rig), 1);
        assert_eq!(rig.counted.opened.load(Ordering::SeqCst), 1, "a second decoder");
        // The mix lets go: the picture is paused at once, not after the linger time of the sound.
        drop(sound);
        assert_eq!(consumers(&rig), 0);
        // And it comes back to the same session.
        let again = rig.audio.acquire(AudioKey::Video(key("a")));
        rig.audio.sweep(std::time::Instant::now());
        assert_eq!(consumers(&rig), 1);
        assert_eq!(rig.counted.opened.load(Ordering::SeqCst), 1);
        drop(again);
        assert_eq!(consumers(&rig), 0);
    }

    #[test]
    fn a_page_has_its_own_sink_and_is_held_like_a_film() {
        let page = BrowserKey {
            url: crate::check_address("http://127.0.0.1:2/", 1).expect("address"),
            width: 4,
            height: 2,
            refresh_on_activate: false,
            interval_ms: None,
            bypass_cache: false,
        };
        let rig = rig();
        let sound = rig.audio.acquire(AudioKey::Page(page.clone()));
        rig.audio.sweep(std::time::Instant::now());
        rig.pictures.sweep(std::time::Instant::now());
        assert_eq!(consumers(&rig), 1, "the mix alone keeps the page on air");
        assert!(rig.sounds.page_target(&page).is_some());
        assert!(rig.sounds.target(&key("a")).is_none());
        let other = BrowserKey { width: 5, ..page };
        assert!(rig.sounds.page_target(&other).is_none());
        drop(sound);
        assert_eq!(consumers(&rig), 0);
    }

    #[test]
    fn a_film_with_no_pictures_to_hold_still_registers_its_sound() {
        let sounds = VisualSounds::default();
        let audio = AudioManager::manual(
            Box::new(VisualSoundSessions::new(sounds.clone(), Box::new(NoAudioSessions))),
            std::time::Duration::from_secs(10),
            std::time::Duration::from_secs(2),
        );
        let sound = audio.acquire(AudioKey::Video(key("a")));
        audio.sweep(std::time::Instant::now());
        assert!(sounds.target(&key("a")).is_some());
        drop(sound);
    }

    #[test]
    fn other_keys_go_to_the_factory_behind() {
        let sessions = VisualSoundSessions::new(VisualSounds::default(), Box::new(NoAudioSessions));
        let (sink, _live) = AudioSink::new();
        assert!(sessions.open(&AudioKey::System, sink).is_err());
    }
}
