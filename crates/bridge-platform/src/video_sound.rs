//! Where the sound of a video decoder goes.
//!
//! A video that plays with sound is one `ffmpeg` that decodes picture and sound together, so the
//! decoder lives in the video session of `bridge-encoder`, and the mixer reads the sound as an
//! audio session. [`VideoSounds`] joins the two. Opening the audio session of an
//! [`AudioKey::Video`] only registers its sink under the [`VideoKey`] ([`VideoSoundSessions`]).
//! The decoder looks the sink up and writes the sound into it. Dropping the audio session removes
//! the sink. With no sink the decoder still plays the picture and drops the sound.
//!
//! The registry never blocks the decoder or the mixer on each other.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::audio_live::{AudioKey, AudioSink};
use crate::audio_manager::{AudioSession, AudioSessionFactory};
use crate::live::{LiveError, LiveStatus};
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
    /// Registers `sink` for `key`. A sink that was there before is replaced. The registration ends
    /// when the returned guard is dropped.
    pub fn attach(&self, key: VideoKey, sink: AudioSink) -> Attachment {
        let generation = self.inner.generation.fetch_add(1, Ordering::Relaxed) + 1;
        self.inner.lock().insert(key.clone(), Attached { sink, generation });
        Attachment {
            inner: Arc::clone(&self.inner),
            key,
            generation,
        }
    }

    /// The sink registered for `key` now, if any.
    pub fn target(&self, key: &VideoKey) -> Option<SoundTarget> {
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

impl AudioSession for Attachment {}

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

    #[test]
    fn other_keys_go_to_the_factory_behind() {
        let sessions = VideoSoundSessions::new(VideoSounds::default(), Box::new(NoAudioSessions));
        let (sink, _live) = AudioSink::new();
        assert!(sessions.open(&AudioKey::System, sink).is_err());
    }
}
