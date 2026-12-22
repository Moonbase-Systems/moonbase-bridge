//! Where the sound of a video decoder goes.
//!
//! A video that plays with sound is one `ffmpeg` that decodes picture and sound together, so the
//! decoder lives in the video session of `bridge-encoder`, and the mixer reads the sound as an
//! audio session. [`VideoSounds`] joins the two. Opening the audio session of an
//! [`AudioKey::Video`] only registers its sink under the [`VideoKey`] ([`VideoSoundSessions`]).
//! The decoder looks the sink up and writes the sound into it. Dropping the audio session removes
//! the sink. With no sink the decoder still plays the picture and drops the sound.
//!
//! The mix also holds the picture of its film: while the mix reads the sound, the audio session
//! subscribes to the same video session as the renderer (`SessionKey::Video` with the same
//! [`VideoKey`]), so the decoder runs when the renderer sleeps. It is one session: the renderer
//! joins and leaves it without a restart. The share ends as soon as the mix lets go of the key
//! (not after the linger time), so a film nobody shows still pauses.
//!
//! The registry never blocks the decoder or the mixer on each other.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use crate::audio_live::{AudioKey, AudioSink};
use crate::audio_manager::{AudioSession, AudioSessionFactory};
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
    sinks: Mutex<HashMap<VideoKey, Attached>>,
    /// The last number handed out. A sink that is registered again gets a larger one.
    generation: AtomicU64,
    /// The source manager that opens the pictures. Weak: its sessions hold this registry.
    pictures: Mutex<Weak<SourceManager>>,
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, HashMap<VideoKey, Attached>> {
        self.sinks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The audio sinks that video decoders write their sound into, by key. Clones share the registry.
#[derive(Clone, Default)]
pub struct VideoSounds {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for VideoSounds {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VideoSounds")
            .field("keys", &self.inner.lock().len())
            .finish()
    }
}

/// The sink registered for a key, and which registration it is.
#[derive(Debug, Clone)]
pub struct SoundTarget {
    /// Where the decoder writes: [`AudioSink::start`] opens its ring.
    pub sink: AudioSink,
    /// Changes whenever a sink is registered for the key, so a decoder that wrote into the
    /// previous one knows to open the new one.
    pub generation: u64,
}

impl VideoSounds {
    /// Says which source manager opens the pictures of videos. The mix subscribes there to the
    /// film whose sound it reads, so the decoder runs without a consumer of the renderer.
    pub fn set_pictures(&self, manager: &Arc<SourceManager>) {
        *self.inner.pictures.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(manager);
    }

    /// Registers `sink` for `key`. A sink that was there before is replaced. The registration ends
    /// when the returned guard is dropped.
    pub fn attach(&self, key: VideoKey, sink: AudioSink) -> Attachment {
        let generation = self.inner.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.inner.lock().insert(key.clone(), Attached { sink, generation });
        Attachment {
            inner: Arc::clone(&self.inner),
            key,
            generation,
            share: Mutex::new(None),
        }
    }

    /// The sink registered for `key` now, if any. The scene preview's copy of a film never has
    /// one: its sound must not reach the mix.
    pub fn target(&self, key: &VideoKey) -> Option<SoundTarget> {
        if key.preview {
            return None;
        }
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
    key: VideoKey,
    generation: u64,
    /// The picture of the film, held while the mix reads the sound.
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
            *share = manager.map(|manager| manager.acquire(SessionKey::Video(self.key.clone())));
        }
    }
}

/// Opens the audio sessions of video decoders, and every other key with `inner`.
pub struct VideoSoundSessions {
    sounds: VideoSounds,
    inner: Box<dyn AudioSessionFactory>,
}

impl std::fmt::Debug for VideoSoundSessions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("VideoSoundSessions").finish_non_exhaustive()
    }
}

impl VideoSoundSessions {
    /// Registers the sinks of [`AudioKey::Video`] sessions in `sounds`.
    pub fn new(sounds: VideoSounds, inner: Box<dyn AudioSessionFactory>) -> Self {
        Self { sounds, inner }
    }
}

impl AudioSessionFactory for VideoSoundSessions {
    fn open(&self, key: &AudioKey, sink: AudioSink) -> Result<Box<dyn AudioSession>, LiveError> {
        match key {
            AudioKey::Video(video) => {
                // The decoder starts the ring and says `Live` with its first packet.
                sink.set_status(LiveStatus::Starting);
                Ok(Box::new(self.sounds.attach(video.clone(), sink)))
            }
            other => self.inner.open(other, sink),
        }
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
        let sounds = VideoSounds::default();
        assert!(sounds.target(&key("a")).is_none());
        let (sink, live) = AudioSink::new();
        let attachment = sounds.attach(key("a"), sink);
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
        let sounds = VideoSounds::default();
        let (sink, _live) = AudioSink::new();
        let _attachment = sounds.attach(key("a"), sink);
        assert!(sounds.target(&key("a")).is_some());
        assert!(sounds.target(&key("a").for_preview()).is_none());
        let (sink, _live) = AudioSink::new();
        let preview = VideoKey {
            preview: true,
            ..key("a")
        };
        let _attachment = sounds.attach(preview.clone(), sink);
        assert!(sounds.target(&preview).is_none());
    }

    #[test]
    fn a_new_attachment_gets_a_new_number_and_the_old_sink_is_gone() {
        let sounds = VideoSounds::default();
        let (first_sink, _first) = AudioSink::new();
        let first = sounds.attach(key("a"), first_sink);
        let before = sounds.target(&key("a")).expect("a sink").generation;
        drop(first);
        let (second_sink, second_live) = AudioSink::new();
        let second = sounds.attach(key("a"), second_sink);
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
        let sounds = VideoSounds::default();
        let (old_sink, _old) = AudioSink::new();
        let old = sounds.attach(key("a"), old_sink);
        let (new_sink, _new) = AudioSink::new();
        let new = sounds.attach(key("a"), new_sink);
        let generation = sounds.target(&key("a")).expect("a sink").generation;
        drop(old);
        assert_eq!(sounds.target(&key("a")).expect("the new sink").generation, generation);
        drop(new);
        assert!(sounds.is_empty());
    }

    #[test]
    fn closing_and_reopening_an_audio_session_registers_a_new_sink() {
        let sounds = VideoSounds::default();
        let manager = AudioManager::manual(
            Box::new(VideoSoundSessions::new(sounds.clone(), Box::new(NoAudioSessions))),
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
    }

    fn rig() -> Rig {
        let counted = Arc::new(Counted::default());
        let pictures = Arc::new(SourceManager::manual(
            Box::new(CountedFactory(Arc::clone(&counted))),
            std::time::Duration::from_secs(10),
            std::time::Duration::from_secs(2),
        ));
        let sounds = VideoSounds::default();
        sounds.set_pictures(&pictures);
        let audio = AudioManager::manual(
            Box::new(VideoSoundSessions::new(sounds, Box::new(NoAudioSessions))),
            std::time::Duration::from_secs(10),
            std::time::Duration::from_secs(2),
        );
        Rig {
            pictures,
            counted,
            audio,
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
    fn a_film_with_no_pictures_to_hold_still_registers_its_sound() {
        let sounds = VideoSounds::default();
        let audio = AudioManager::manual(
            Box::new(VideoSoundSessions::new(sounds.clone(), Box::new(NoAudioSessions))),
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
        let sessions = VideoSoundSessions::new(VideoSounds::default(), Box::new(NoAudioSessions));
        let (sink, _live) = AudioSink::new();
        assert!(sessions.open(&AudioKey::System, sink).is_err());
    }
}
